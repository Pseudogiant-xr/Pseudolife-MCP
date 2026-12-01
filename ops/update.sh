#!/usr/bin/env bash
# Prompt, rerun and refusal behaviour follow docs/dev/install-ux.md; read it
# before changing what this script asks or prints.
# Safely update ONLY the Pseudolife-MCP daemon to the current checkout code.
# Bash port of ops/update.ps1 for Linux/macOS hosts.
#
#   ops/update.sh                  # backup -> tag rollback -> daemon-only rebuild -> health
#   ops/update.sh --native         # accepted, changes nothing (always native)
#   ops/update.sh --tag pre-x      # name the rollback image tag suffix
#   ops/update.sh --no-backup      # skip the pg_dump (NOT recommended)
#   ops/update.sh --keep-rollbacks 5  # rollback tags to retain (default 2)
#   ops/update.sh --keep-cache-hours 24  # build cache to retain, hours (default 168)
#   ops/update.sh --no-cache-prune    # skip build-cache retention entirely
#   ops/update.sh --force-rollback-tag # tag the rollback even when the version
#                                      # tag is not the running daemon's image
#   ops/update.sh --all                # after the daemon: shim, plugin cache,
#                                      # Codex hooks
#   ops/update.sh --allow-dirty        # deploy a tree with uncommitted or
#                                      # untracked files (stamped dirty=true),
#                                      # or one git cannot describe (unknown)
#   ops/update.sh --no-test-login      # do not create the test suite's own
#                                      # Postgres login (made when it is
#                                      # missing and the bundled Postgres
#                                      # runs here: a contributor's host)
#   ops/update.sh --clients-only       # not here: --all moves the clients with the daemon; pseudolife-mcp update --clients-only for a release
#
# HEALTH_RETRIES / HEALTH_DELAY_MS (environment) size the health wait.
#
# The deploy itself is the installed native client's
# `pseudolife-mcp update --checkout <this checkout>` (checkout mode); this
# script only maps its flags. The Python updater is retired (maintainer
# ruling, 1 December 2026): without a native client that runs checkout
# deploys the script refuses, naming ops/install.sh, and changes nothing. It
# rebuilds + recreates ONLY the daemon container (`--no-deps`), so Postgres
# and the extractor are never touched; the bank lives in EXTERNAL volumes
# and nothing here ever runs `down -v`. Run after `git pull`; local edits
# must be committed first (or deployed with --allow-dirty).
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
step() {
    if [ -t 1 ] && [ -z "${NO_COLOR:-}" ] && [ "${TERM:-}" != "dumb" ]; then
        printf '\033[1;36m==>\033[0m %s\n' "$*"
    else
        echo "==> $*"
    fi
}

args=(--checkout "$repo" --health-retries "${HEALTH_RETRIES:-30}" --health-delay-ms "${HEALTH_DELAY_MS:-1500}")

while [ $# -gt 0 ]; do
    case "$1" in
        --native)         shift ;;  # the only updater; kept so older commands still run
        --tag)            args+=(--rollback-tag "$2"); shift 2 ;;
        --engine)         args+=(--engine "$2"); shift 2 ;;
        --shadow)         args+=(--shadow); shift ;;
        --no-backup)      args+=(--no-backup); shift ;;
        --keep-rollbacks) args+=(--keep-rollbacks "$2"); shift 2 ;;
        --keep-cache-hours) args+=(--keep-cache-hours "$2"); shift 2 ;;
        --no-cache-prune)   args+=(--no-cache-prune); shift ;;
        --force-rollback-tag) args+=(--force-rollback-tag); shift ;;
        --all)            args+=(--all); shift ;;
        --allow-dirty)    args+=(--allow-dirty); shift ;;
        --no-test-login)  args+=(--no-test-login); shift ;;
        --clients-only)   # a release-mode option of `pseudolife-mcp update`
            echo "--clients-only is a release-mode option; a checkout deploy builds what the tree holds (--all moves this checkout's clients with the daemon; pseudolife-mcp update --clients-only installs the newest release's clients alone)" >&2
            exit 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

# The installed native client runs the deploy. An installed runtime alone
# does not prove it implements checkout deploys, so it must answer the
# capability line first.
native_cli="${PSEUDOLIFE_NATIVE_CLI:-${PSEUDOLIFE_SHIM_LAUNCHER:-}}"
if [ -z "$native_cli" ]; then
    # Where the installer on this OS puts the stable launcher (Git Bash on
    # Windows: the Windows one).
    case "$(uname -s 2>/dev/null)" in
        MINGW*|MSYS*|CYGWIN*)
            native_cli="$(cygpath -u "${LOCALAPPDATA:-$HOME/AppData/Local}" 2>/dev/null || printf '%s' "${LOCALAPPDATA:-$HOME/AppData/Local}")/pseudolife-mcp/bin/pseudolife-mcp.exe" ;;
        *) native_cli="${XDG_DATA_HOME:-$HOME/.local/share}/pseudolife-mcp/bin/pseudolife-mcp" ;;
    esac
fi
if [ ! -f "$native_cli" ] || [ ! -x "$native_cli" ]; then
    echo "The native pseudolife-mcp client, which runs checkout deploys, is not installed at $native_cli: run ops/install.sh, or set PSEUDOLIFE_NATIVE_CLI to it. Nothing was changed." >&2
    exit 1
fi
native_help='pseudolife-mcp native-update-v1'
if ! help_output="$("$native_cli" update --native-capability 2>/dev/null)" ||
    [ "${help_output%$'\r'}" != "$native_help" ]; then
    echo "The native pseudolife-mcp client at $native_cli does not run checkout deploys (it does not answer update --native-capability with $native_help): rerun ops/install.sh to update it, or set PSEUDOLIFE_NATIVE_CLI to one that does. Nothing was changed." >&2
    exit 1
fi

env_file="$repo/ops/.env"
# Check wrapper arguments and runtime availability before rewriting ops/.env.
# Keep the installer normalization block identical.
# >>> env line endings >>>
# An ops/.env copied from a Windows host carries CRLF line endings, and a
# value read from it here then ends in a CR: `docker volume create` refused
# "pseudolife-mcp-bank-pg18\r" as an invalid name (Debian 13, 2026-09-29).
# Compose tolerates CRLF; the shell reads do not. The file is rewritten in
# place with LF endings, keeping its mode (owner-only once a token is
# minted) and a copy of the original beside it; a file already on LF is not
# touched. ops/install.sh and ops/update.sh carry this same block, and
# tests/test_installer_env_file.py keeps the two identical.
normalize_env_line_endings() {  # $1 = env file; says so when it rewrote it
    [ -f "$1" ] || return 0
    grep -q "$(printf '\r')" "$1" || return 0
    env_backup="$1.crlf-$(date +%Y%m%d-%H%M%S)"
    cp -p "$1" "$env_backup"
    tr -d '\r' < "$env_backup" > "$1"
    step "Rewrote $(basename "$1") with LF line endings (it had CRLF, which put a stray CR into every value read from it); the original is kept as $(basename "$env_backup")"
}
normalize_env_line_endings "$env_file"
# <<< env line endings <<<
exec "$native_cli" update "${args[@]}"
