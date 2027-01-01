#!/usr/bin/env bash
# Prompt, rerun and refusal behaviour follow docs/dev/install-ux.md; read it
# before changing what this script asks or prints.
# >>> usage >>>
# The native client's installer: ops/install.sh runs it, with the same
# flags. The native client is the only client the installers install: the
# Python client is retired, and ops/install.sh refuses
# PSEUDOLIFE_SHIM_ENGINE=python and a recorded Python choice.
#
# One-shot idempotent installer for the Pseudolife-MCP stack.
# Everything downstream of Docker: provider selection -> preflight ->
# extractor choice -> compose up -> client hooks -> standing instructions ->
# MCP registration -> health. Re-running is safe; re-running with a different
# --extractor is the supported way to switch modes.
# Exit status: 0 everything is set up; 5 it is set up, and the list at the end
# says what still needs you; 2 refused, nothing was changed; 1 it failed after
# something may have changed: run it again after the fix that it names.
#
#   ops/install.sh                                  # interactive
#   ops/install.sh --extractor sidecar --client codex
#   ops/install.sh --extractor claude-only --client claude,gemini
#   ops/install.sh --extractor claude-fallback --instructions append
#   ops/install.sh --extractor openai-fallback --client codex
#   ops/install.sh --extractor endpoint --extractor-url http://127.0.0.1:1234/v1 \
#       --model qwen3.6-27b --client claude
#   ops/install.sh --daemon-url http://100.64.0.2:8765 \
#       --pairing-code ABCD-EFGH-JKMN --client claude
#   ops/install.sh --daemon-url http://100.64.0.2:8765 \
#       --token-file ~/.pseudolife-mcp/claude-code.token --read-token --client claude
#
# Providers (--client, comma- or space-separated list):
#   claude    Claude Code    - MCP + SessionStart briefing + per-turn discipline
#   claude-desktop  Claude Desktop - MCP via claude_desktop_config.json (no hooks)
#   codex     OpenAI Codex   - MCP + hooks selected with --codex-hooks
#   antigravity Google Antigravity - stdio MCP in ~/.gemini/config/mcp_config.json
#   gemini    Gemini CLI     - MCP + standing instructions (no hook system)
#   generic   any MCP agent  - prints paste-ready config + standing block
#   both = claude,codex      all = claude,codex,gemini
#
# Other flags:
#   --yes                         no prompts; take documented defaults (not broad consent)
#   PSEUDOLIFE_UNATTENDED=1        the same explicit signal for agents under a pty
#                                  (also enabled when stdin is not a terminal;
#                                  a first install then needs --yes or
#                                  --extractor, and prints the questions
#                                  for the user without one)
#   Omitted --client detects installed CLIs; omitted --extractor uses sidecar.
#   --codex-hooks auto|manual|plugin|skip  hook owner (default: auto)
#   --codex-hook-trust ask|yes|no     approve PseudoLife hooks and the memory_message
#                                    tool, and let later updates approve the hooks
#                                    again for each release they install (default: ask)
#   --claude-plugin auto|skip        install the Claude Code plugin (hooks +
#                                    commands) when claude is a client (default: auto)
#   --claude-legacy-hooks ask|remove|keep  with the plugin installed, remove the
#                                    hooks an earlier install wrote to
#                                    ~/.claude/settings.json (default: ask -
#                                    prompts; unattended runs keep them)
#   --firewall-rule ask|yes|no       CLI shim modes on Linux, when ufw drops the
#                                    daemon container's traffic to the shim: add
#                                    the one ufw rule that lets only the
#                                    daemon's network reach the shim's port
#                                    (default: ask; the prompt defaults to no;
#                                    unattended runs skip it and print the
#                                    command)
#   --instructions append|skip|auto  standing memory block (default: auto -
#                                    prompts only where no briefing hook exists).
#                                    Claude Code's file is left alone while its
#                                    plugin is switched on for all projects
#   --claude-md append|skip          compatibility alias for --instructions,
#                                    with the same rule for Claude Code's file
#   --agents-file <path>             standing-file target for generic agents
#   --no-art                         plain output (no banner, no color)
#   --no-token                       refused: it asked for an install without a
#                                    bearer token, and the daemon needs one
#   --no-token=0                     clear a --no-token an earlier run
#                                    recorded, so this run mints a token
#   --engine rust                    the Docker daemon: the release's published
#                                    Rust image, the default (the Python daemon
#                                    is retired; a host still on it moves to
#                                    Rust through pseudolife-mcp update)
#   --tunnel                         refused: the tunnel was retired
#                                    (docs/guide/tunnels.md)
#   --test-login                     also give the test suite its own Postgres
#                                    login, which cannot open the bank
#                                    (`pseudolife-mcp test-login create`): for
#                                    contributors who run the suite against
#                                    this server; off by default
#   --model <name>                   the dreamer model: one the CLI shim modes
#                                    list (docs/guide/dreaming.md), or any
#                                    name an endpoint mode's server serves
#   --extractor-url <url>            endpoint modes: the server's
#                                    OpenAI-compatible base URL (where /models
#                                    and /chat/completions live, usually /v1)
#   --shim-port / --transport        as before
#
# Client-only install (this machine runs no daemon; one runs elsewhere,
# typically reached over a tailnet): no Docker, volumes, ops/.env, token
# minting or local daemon. Shim, registrations, plugin, hooks and standing
# instructions are set up as usual, aimed at the remote daemon. An
# interactive run that names no daemon asks first where the bank lives:
# answering "another machine" is this mode, with the URL and token asked for.
#   --daemon-url <url>               the daemon's URL (default: the
#                                    PSEUDOLIFE_MCP_DAEMON_URL environment
#                                    variable). A host other than 127.0.0.1,
#                                    localhost or ::1 implies --client-only
#   --token-file <path>              client-only: an owner-only file (chmod
#                                    600) holding the daemon's bearer token
#                                    (default: PSEUDOLIFE_MCP_TOKEN_FILE);
#                                    the installer never mints one here.
#                                    The fallback: prefer --pairing-code
#   --client-only                    wire clients to --daemon-url only; with
#                                    a loopback URL, for an SSH tunnel
#   --read-token                     client-only: create the --token-file (it
#                                    must not exist yet) from the token typed,
#                                    unechoed, or piped on stdin (the
#                                    fallback: prefer --pairing-code)
#   --pairing-code <code>            client-only, recommended: a pairing code
#                                    from pseudolife-mcp invite <name> on the
#                                    daemon's host, instead of a token, so
#                                    this machine gets its own principal. If
#                                    two machines use one token, rotating it
#                                    breaks both and neither can be revoked
#                                    alone. The installed
#                                    shim's pair creates the --token-file
#                                    (default ~/.pseudolife-mcp/<client>.token;
#                                    it must not exist yet). An interactive
#                                    run also takes a code pasted where it
#                                    asks for the token, which keeps it off
#                                    the command line (and shell history)
#   --client-update-schedule ask|yes|no|HH:MM
#                                    client-only, Linux: keep this machine's
#                                    clients on the daemon's release with a
#                                    daily systemd --user timer
#                                    (pseudolife-mcp update --schedule): ask
#                                    (default) prompts once, default no, and
#                                    unattended runs skip it and print the
#                                    command; yes sets it up at 04:30, HH:MM
#                                    at that time; no skips it. A job already
#                                    in place is left alone
# One token file is one principal: every client a run wires shares it. For
# per-client attribution on the board, run the installer once per client,
# each run with that client's own token file.
#
# Extractor modes (the modes and models: docs/guide/dreaming.md,
# "Extractor modes and dreamer models"):
#   claude-only      Claude CLI shim only — the sidecar and its 5.3 GB model are
#                    never downloaded; dreams pause while the shim is down
#   claude-fallback  Claude CLI shim primary, sidecar as automatic fallback
#                    (needs a logged-in Max-plan CLI)
#   openai-only      Codex CLI (ChatGPT-plan) shim only — no sidecar
#   openai-fallback  Codex CLI shim primary, sidecar as automatic fallback
#   endpoint         any OpenAI-compatible server you name (--extractor-url,
#                    --model) — no sidecar
#   endpoint-fallback  that server primary, sidecar as automatic fallback
#   sidecar          bundled local CPU extractor only (stock default; no
#                    plan or server needed)
# The earlier spellings sonnet-only, sonnet-fallback, codex-only and
# codex-fallback still work, as deprecated aliases of the claude-* and
# openai-* modes.
# <<< usage <<<
set -euo pipefail

EXTRACTOR=""
EXTRACTOR_URL=""
MODEL=""
MODEL_SET=""
CLIENT=""
CLIENT_EXPLICIT=""
EXPLICIT_ARGS=""
CODEX_HOOKS=auto
CODEX_HOOK_TRUST=ask
CLAUDE_PLUGIN=auto
CLAUDE_LEGACY_HOOKS=ask
FIREWALL_RULE=ask
CLAUDE_MD=""
INSTRUCTIONS=""
AGENTS_FILE=""
# 0 = auto: 8082 for the Claude shim modes, 8086 for the Codex ones.
SHIM_PORT=0
TRANSPORT=shim
NO_ART=""
YES=""
NO_TOKEN=""
NO_TOKEN_CLEARED=""
TUNNEL=""
TEST_LOGIN=""
DAEMON_URL=""
TOKEN_FILE=""
CLIENT_ONLY=""
READ_TOKEN=""
PAIRING_CODE=""
CLIENT_UPDATE_SCHEDULE=ask
ENGINE=""

usage() {
    sed -n '/^# >>> usage >>>$/,/^# <<< usage <<<$/p' "$0" \
        | sed '1d;$d' | sed 's/^# \{0,1\}//'
    exit "${1:-2}"
}

while [ $# -gt 0 ]; do
    EXPLICIT_ARGS="$EXPLICIT_ARGS $1"
    if [ $# = 1 ]; then
        case "$1" in --extractor|--extractor-url|--model|--client|--codex-hooks|--codex-hook-trust|--claude-plugin|--claude-legacy-hooks|--firewall-rule|--claude-md|--instructions|--agents-file|--shim-port|--transport|--daemon-url|--token-file|--engine|--pairing-code|--client-update-schedule)
            echo "$1 needs a value. Nothing was changed." >&2; exit 2 ;;
        esac
    fi
    case "$1" in
        --extractor) EXTRACTOR="$2"; shift 2 ;;
        --extractor-url) EXTRACTOR_URL="$2"; shift 2 ;;
        --model) MODEL="$2"; MODEL_SET=1; shift 2 ;;
        --client) CLIENT="$2"; CLIENT_EXPLICIT="$CLIENT"; shift 2 ;;
        --codex-hooks) CODEX_HOOKS="$2"; shift 2 ;;
        --codex-hook-trust) CODEX_HOOK_TRUST="$2"; shift 2 ;;
        --claude-plugin) CLAUDE_PLUGIN="$2"; shift 2 ;;
        --claude-legacy-hooks) CLAUDE_LEGACY_HOOKS="$2"; shift 2 ;;
        --firewall-rule) FIREWALL_RULE="$2"; shift 2 ;;
        --claude-md) CLAUDE_MD="$2"; shift 2 ;;
        --instructions) INSTRUCTIONS="$2"; shift 2 ;;
        --agents-file) AGENTS_FILE="$2"; shift 2 ;;
        --shim-port) SHIM_PORT="$2"; shift 2 ;;
        --transport) TRANSPORT="$2"; shift 2 ;;
        --yes) YES=1; shift ;;
        --no-art) NO_ART=1; shift ;;
        --no-token) NO_TOKEN=1; shift ;;
        # The bash spelling of PowerShell's -NoToken:$false: an earlier run's
        # recorded --no-token is replayed until a run clears it.
        --no-token=0) NO_TOKEN_CLEARED=1; shift ;;
        --no-token=*) echo "--no-token takes no value; --no-token=0 clears a --no-token an earlier run recorded. Nothing was changed." >&2; exit 2 ;;
        --tunnel) TUNNEL=1; shift ;;
        --test-login) TEST_LOGIN=1; shift ;;
        --daemon-url) DAEMON_URL="$2"; shift 2 ;;
        --token-file) TOKEN_FILE="$2"; shift 2 ;;
        --client-only) CLIENT_ONLY=1; shift ;;
        --engine) ENGINE="$2"; shift 2 ;;
        --read-token) READ_TOKEN=1; shift ;;
        --pairing-code) PAIRING_CODE="$2"; shift 2 ;;
        --client-update-schedule) CLIENT_UPDATE_SCHEDULE="$2"; shift 2 ;;
        -h|--help)   usage 0 ;;
        *) echo "unknown argument: $1" >&2; usage ;;
    esac
done
if [ -n "$NO_TOKEN" ] && [ -n "$NO_TOKEN_CLEARED" ]; then
    echo "--no-token and --no-token=0 contradict each other. The daemon needs a bearer token: pass only --no-token=0, which clears a recorded --no-token. Nothing was changed." >&2
    exit 2
fi
if [ -n "$TUNNEL" ]; then
    echo 'The tunnel was retired, so --tunnel does nothing. Nothing was changed. Rerun without --tunnel.' >&2
    exit 2
fi
# >>> unattended mode >>>
# A pty cannot tell a person from an agent. Agents explicitly opt out of
# questions with --yes or PSEUDOLIFE_UNATTENDED=1; redirected stdin also does,
# but it chooses nothing: a first install then stops at "the user's answers".
INSTALLER_UNATTENDED=""
INSTALLER_UNASKED=""
if [ -n "$YES" ] || [ "${PSEUDOLIFE_UNATTENDED:-}" = 1 ] || [ ! -t 0 ]; then
    INSTALLER_UNATTENDED=1
    if [ -z "$YES$EXTRACTOR$CLIENT_ONLY" ] && [ "${PSEUDOLIFE_UNATTENDED:-}" != 1 ]; then
        INSTALLER_UNASKED=1
    else
        echo "Unattended install: no prompts; documented defaults apply (explicit flags override)."
    fi
fi
# <<< unattended mode <<<
echo "Native client install."
# >>> extractor modes >>>
# The dream extractor modes, named for the extractor family, and the models
# the CLI shim modes offer, the default first. The blocks marked "extractor
# catalogue" in this file are written from ops/extractor_catalogue.toml by
# ops/gen_extractor_catalogue.py: edit the catalogue, not them. The mode list
# in the usage text, which --help prints, is kept by hand. The model lists
# are the menu, not a gate: a CLI shim mode passes an id it does not list to
# the shim unchanged, so a model release is usable the day it ships.
# >>> extractor catalogue: lists >>>
EXTRACTOR_MODES="sidecar claude-only claude-fallback openai-only openai-fallback endpoint endpoint-fallback"
CLAUDE_MODELS="claude-opus-5-6 claude-opus-5-5 claude-opus-5 claude-sonnet-5-5 claude-sonnet-5 claude-haiku-5-5 claude-haiku-4-5 claude-fable-5-1 claude-fable-5 claude-sonnet-5-6 claude-fable-5-2"
OPENAI_MODELS="gpt-6.1-terra gpt-5.6-luna gpt-6-sol gpt-6-luna gpt-6.1-sol gpt-6.2-sol gpt-6.3-astra"
# <<< extractor catalogue: lists <<<
# The model-era names (2026-07-14 to 2026-09-28) stay accepted.
extractor_alias=""
case "$EXTRACTOR" in
    # >>> extractor catalogue: aliases >>>
    sonnet-only) extractor_alias=claude-only ;;
    sonnet-fallback) extractor_alias=claude-fallback ;;
    codex-only) extractor_alias=openai-only ;;
    codex-fallback) extractor_alias=openai-fallback ;;
    # <<< extractor catalogue: aliases <<<
esac
if [ -n "$extractor_alias" ]; then
    echo "note: --extractor $EXTRACTOR is a deprecated spelling of --extractor $extractor_alias, which this run uses." >&2
    EXTRACTOR="$extractor_alias"
fi
EXTRACTOR_URL="${EXTRACTOR_URL%/}"
extractor_disables_sidecar() {  # status 0 for the single-extractor modes
    case "$EXTRACTOR" in claude-only|openai-only|endpoint) return 0 ;; *) return 1 ;; esac
}
model_is_blank() {  # status 0 for a --model given empty or all whitespace
    { [ -n "${MODEL_SET:-}" ] || [ -n "$MODEL" ]; } &&
        [ -z "$(printf '%s' "$MODEL" | tr -d '[:space:]')" ]
}
# What may reach ops/.env (compose expands $ and reads " #" as a comment),
# a systemd ExecStart line and a Windows task's command line unquoted: model
# ids and endpoint URLs are held to these characters. Brackets are allowed
# in a URL only, for an IPv6 host.
SAFE_ID_PATTERN='^[A-Za-z0-9._:/@+-]+$'
SAFE_URL_PATTERN='^[][A-Za-z0-9._:/@+-]+$'
retired_model() {  # $1 = the successor, $2 = the provider's retirement date
    # The sidecar serves only its bundled model: a recorded id says nothing there.
    [ "$EXTRACTOR" = sidecar ] ||
        echo "note: OpenAI's retirement date for $MODEL in Codex is $2, so this install uses $1 in its place." >&2
    MODEL="$1"
}
check_extractor_args() {  # the mode, its model and its URL, together
    if model_is_blank; then
        echo "--model needs a model id (it was empty)" >&2
        exit 2
    fi
    if [ -n "$MODEL" ] && ! printf '%s' "$MODEL" | grep -Eq "$SAFE_ID_PATTERN"; then
        echo "--model '$MODEL' holds characters the installer cannot write safely; use letters, digits and . _ : / @ + -" >&2
        exit 2
    fi
    case " $EXTRACTOR_MODES " in *" $EXTRACTOR "*) ;; *)
        echo "invalid --extractor '$EXTRACTOR' ($(printf '%s' "$EXTRACTOR_MODES" | tr ' ' '|'))" >&2
        exit 2 ;;
    esac
    case "$EXTRACTOR" in
        endpoint|endpoint-fallback)
            # Any server's own model names: none is listed here.
            if [ -z "$EXTRACTOR_URL" ] || [ -z "$MODEL" ]; then
                echo "--extractor $EXTRACTOR needs --extractor-url <the server's OpenAI-compatible base URL, e.g. http://127.0.0.1:1234/v1> and --model <a model name that server serves>" >&2
                exit 2
            fi
            # Checked before any other message, which never echoes the URL.
            url_authority="${EXTRACTOR_URL#*://}"
            case "${url_authority%%/*}" in *@*)
                echo "--extractor-url must not carry credentials (user:password@host); a key the server wants goes in PSEUDOLIFE_DREAM_API_KEY in ops/.env" >&2
                exit 2 ;;
            esac
            case "$EXTRACTOR_URL" in http://?*|https://?*) ;; *)
                echo "invalid --extractor-url: expected the server's http(s) base URL, e.g. http://127.0.0.1:1234/v1" >&2
                exit 2 ;;
            esac
            if ! printf '%s' "$EXTRACTOR_URL" | grep -Eq "$SAFE_URL_PATTERN"; then
                echo "invalid --extractor-url: it holds characters the installer cannot write safely; use letters, digits and . _ : / @ + - (and [ ] around an IPv6 host)" >&2
                exit 2
            fi ;;
        *)
            if [ -n "$EXTRACTOR_URL" ]; then
                echo "--extractor-url applies only to --extractor endpoint or endpoint-fallback" >&2
                exit 2
            fi
            # One family rule, the same in install.ps1, before any note: a
            # shim only honours its own family's ids per request.
            if [ -n "$MODEL" ]; then
                case "$EXTRACTOR:$MODEL" in
                    sidecar:*|claude-only:claude-?*|claude-fallback:claude-?*) ;;
                    openai-only:gpt-?*|openai-only:codex-?*) ;;
                    openai-fallback:gpt-?*|openai-fallback:codex-?*) ;;
                    *)
                        echo "--model '$MODEL' does not match extractor mode $EXTRACTOR: a claude-* mode takes a claude-* id, an openai-* mode a gpt-* or codex-* id" >&2
                        exit 2 ;;
                esac
            fi
            case "$EXTRACTOR:$MODEL" in
                # >>> extractor catalogue: retired models >>>
                openai-*:gpt-5.6-terra|sidecar:gpt-5.6-terra) retired_model gpt-6.1-terra "23 December 2026" ;;
                openai-*:gpt-5.6-sol|sidecar:gpt-5.6-sol) retired_model gpt-6.2-sol "23 December 2026" ;;
                # <<< extractor catalogue: retired models <<<
            esac
            case " $CLAUDE_MODELS $OPENAI_MODELS " in *" $MODEL "*) ;; *)
                if [ -n "$MODEL" ] && [ "$EXTRACTOR" = sidecar ]; then
                    echo "--model '$MODEL' is not one this installer knows, and --extractor sidecar serves only its bundled model; --model picks a CLI shim or endpoint mode's model" >&2
                    exit 2
                elif [ -n "$MODEL" ]; then
                    echo "model $MODEL is not in this installer's known list; passing it to the shim unchanged (add it to the lists when it is a real release)" >&2
                fi ;;
            esac ;;
    esac
}
if model_is_blank; then
    echo "--model needs a model id (it was empty)" >&2
    exit 2
fi
[ -z "$EXTRACTOR" ] || check_extractor_args
# <<< extractor modes <<<
case "$CLAUDE_MD" in ""|append|skip) ;; *)
    echo "invalid --claude-md '$CLAUDE_MD' (append|skip)" >&2; exit 2 ;;
esac
case "$INSTRUCTIONS" in ""|append|skip|auto) ;; *)
    echo "invalid --instructions '$INSTRUCTIONS' (append|skip|auto)" >&2; exit 2 ;;
esac
case "$TRANSPORT" in shim|http) ;; *)
    echo "invalid --transport '$TRANSPORT' (shim|http)" >&2; exit 2 ;;
esac
case "$CODEX_HOOKS" in auto|manual|plugin|skip) ;; *)
    echo "invalid --codex-hooks '$CODEX_HOOKS' (auto|manual|plugin|skip)" >&2; exit 2 ;;
esac
case "$CODEX_HOOK_TRUST" in ask|yes|no) ;; *)
    echo "invalid --codex-hook-trust '$CODEX_HOOK_TRUST' (ask|yes|no)" >&2; exit 2 ;;
esac
case "$CLAUDE_PLUGIN" in auto|skip) ;; *)
    echo "invalid --claude-plugin '$CLAUDE_PLUGIN' (auto|skip)" >&2; exit 2 ;;
esac
case "$CLAUDE_LEGACY_HOOKS" in ask|remove|keep) ;; *)
    echo "invalid --claude-legacy-hooks '$CLAUDE_LEGACY_HOOKS' (ask|remove|keep)" >&2; exit 2 ;;
esac
case "$FIREWALL_RULE" in ask|yes|no) ;; *)
    echo "invalid --firewall-rule '$FIREWALL_RULE' (ask|yes|no)" >&2; exit 2 ;;
esac
# >>> client update schedule flag >>>
CLIENT_UPDATE_SCHEDULE="$(printf '%s' "$CLIENT_UPDATE_SCHEDULE" | tr '[:upper:]' '[:lower:]')"
case "$CLIENT_UPDATE_SCHEDULE" in
    ask|yes|no) ;;
    *)
        if ! [[ $CLIENT_UPDATE_SCHEDULE =~ ^([01]?[0-9]|2[0-3]):[0-5][0-9]$ ]]; then
            echo "invalid --client-update-schedule '$CLIENT_UPDATE_SCHEDULE' (ask|yes|no, or a time of day as HH:MM)" >&2
            exit 2
        fi ;;
esac
# <<< client update schedule flag <<<

repo="$(cd "$(dirname "$0")/.." && pwd)"

compose_file="$repo/ops/docker-compose.yml"
env_file="$repo/ops/.env"
override_file="$repo/ops/docker-compose.override.yml"
OVERRIDE_MARKER="# pseudolife-mcp install: managed override (sidecar disabled) — do not edit; installer rewrites/removes this file"
# Pre-codex installs wrote the mode-specific text; keep recognizing it so a
# mode switch still removes/rewrites their override file.
LEGACY_OVERRIDE_MARKER="# pseudolife-mcp install: managed override (sonnet-only) — do not edit; installer rewrites/removes this file"
# ... and the text between the codex modes (2026-08-31) and the endpoint modes.
LEGACY_SHIM_OVERRIDE_MARKER="# pseudolife-mcp install: managed override (shim-only extractor) — do not edit; installer rewrites/removes this file"
ENV_BEGIN="# >>> pseudolife-mcp install (managed block — installer rewrites between markers) >>>"
ENV_END="# <<< pseudolife-mcp install <<<"

# >>> native client >>>
# The client side (the stdio MCP shim every agent registers, and the
# pseudolife-mcp CLI) is the native binary published with this checkout's
# release, so no Python is looked for or installed (docs/dev/native-runtimes.md,
# docs/dev/release-assets.md). It is fetched, verified against the release's
# SHA256SUMS and run once from a private staging directory before anything on
# this host changes; ensure_shim then installs that exact archive with the
# native runtime installer, which keeps every older runtime a running session
# uses. PSEUDOLIFE_NATIVE_ARCHIVE_URL replaces the release download URL with
# another URL or a local directory holding the archive and SHA256SUMS, and
# PSEUDOLIFE_NATIVE_TARGET names the release target to install.
# The installer steps this script runs (`pseudolife-mcp installer <step>`)
# belong to the staged release, so it must carry them: it answers
# `installer --capability` with exactly `pseudolife-mcp installer-protocol
# <N>`, and N must be at least this level
# (rust/shim/src/cli/installer/mod.rs, INSTALLER_PROTOCOL). Anything else,
# such as an older release's usage error, means the release predates this
# installer and is refused before anything changes.
# How long the staged client may take to answer `version` and
# `installer --capability` (seconds) before the run refuses instead of
# hanging; PSEUDOLIFE_NATIVE_PROBE_SECONDS overrides it.
# The setting is read as a decimal whole number (a leading zero is not octal);
# anything else is named and the probe keeps 30.
NATIVE_PROBE_SECONDS=30
native_probe_setting="${PSEUDOLIFE_NATIVE_PROBE_SECONDS:-}"
if [ -n "$native_probe_setting" ]; then
    native_probe_digits="${native_probe_setting#"${native_probe_setting%%[!0]*}"}"
    case "$native_probe_setting" in *[!0-9]*) native_probe_digits="" ;; esac
    case "$native_probe_digits" in
        [1-9]|[1-9][0-9]|[1-9][0-9][0-9]|[1-9][0-9][0-9][0-9]|[1-9][0-9][0-9][0-9][0-9]) NATIVE_PROBE_SECONDS="$native_probe_digits" ;;
        *) echo "PSEUDOLIFE_NATIVE_PROBE_SECONDS='$native_probe_setting' is not a whole number of seconds from 1 to 99999; the probe waits 30 s." >&2 ;;
    esac
fi
NATIVE_INSTALLER_PROTOCOL=12
NATIVE_VERSION=""
NATIVE_TARGET=""
NATIVE_ARCHIVE=""
NATIVE_SUMS=""
NATIVE_STAGED=""
# Set at this run's first change to the host (a write or a container); from
# then on an exit is told as a run that stopped part way, never "nothing
# changed" (native_exit). NATIVE_INSTALLED_AT names the native client once
# it is installed.
# NATIVE_MAY_HAVE_CHANGED is set before a step that can change the host and
# still fail without a word about it: such a failure is no refusal either.
NATIVE_HOST_CHANGING=""
NATIVE_MAY_HAVE_CHANGED=""
NATIVE_INSTALLED_AT=""
NATIVE_PART_WAY_SAID=""
native_target() {  # echoes this host's release target triple, or nothing
    # PSEUDOLIFE_NATIVE_TARGET picks one of the five release targets instead
    # (an emulated one, or a test's).
    case "${PSEUDOLIFE_NATIVE_TARGET:-}" in
        x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu|x86_64-apple-darwin|aarch64-apple-darwin|x86_64-pc-windows-msvc)
            echo "$PSEUDOLIFE_NATIVE_TARGET"; return 0 ;;
        "") ;;
        *) return 0 ;;
    esac
    case "$(uname -s 2>/dev/null)" in
        Linux)
            case "$(uname -m 2>/dev/null)" in
                x86_64|amd64) echo x86_64-unknown-linux-gnu ;;
                aarch64|arm64) echo aarch64-unknown-linux-gnu ;;
            esac ;;
        Darwin)
            case "$(uname -m 2>/dev/null)" in
                x86_64) echo x86_64-apple-darwin ;;
                arm64|aarch64) echo aarch64-apple-darwin ;;
            esac ;;
        MINGW*|MSYS*|CYGWIN*)
            case "$(uname -m 2>/dev/null)" in
                x86_64|amd64) echo x86_64-pc-windows-msvc ;;
            esac ;;
    esac
}
native_sha256() {  # $1 = file; echoes its lowercase SHA-256
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d' ' -f1
    else
        return 1
    fi
}
# native_download's status, kept apart from curl's own exit codes (curl's 22
# and 23 mean other things): 0 fetched; 2 no such file there (an HTTP 404 or
# an absent local file); 3 another HTTP status (NATIVE_HTTP_STATUS); 4 the
# file could not be written (curl exit 23); 5 no curl; 6 another curl failure
# (NATIVE_CURL_EXIT: network, proxy or TLS); 7 a local file that could not be
# copied (PSEUDOLIFE_NATIVE_ARCHIVE_URL naming a folder).
native_download() {  # $1 = asset name, $2 = destination file
    case "$native_base" in
        http://*|https://*)
            command -v curl >/dev/null 2>&1 || return 5
            # A stalled transfer gives up instead of hanging an unattended run.
            NATIVE_CURL_EXIT=0
            NATIVE_HTTP_STATUS="$(curl -sSL --retry 2 --connect-timeout 20 --max-time 900 --speed-limit 1024 --speed-time 60 \
                -w '%{http_code}' -o "$2.part" "$native_base/$1")" || NATIVE_CURL_EXIT=$?
            if [ "$NATIVE_CURL_EXIT" = 0 ]; then
                case "$NATIVE_HTTP_STATUS" in
                    2??) mv -f "$2.part" "$2" || { rm -f "$2.part"; return 4; }; return 0 ;;
                    404) rm -f "$2.part"; return 2 ;;
                    *) rm -f "$2.part"; return 3 ;;
                esac
            fi
            rm -f "$2.part"
            [ "$NATIVE_CURL_EXIT" != 23 ] || return 4
            return 6 ;;
        *)
            [ -f "$native_base/$1" ] || return 2
            cp "$native_base/$1" "$2" || return 7 ;;
    esac
}
native_fetch_refuse() {  # $1 = what was fetched (SHA256SUMS or the archive name), $2 = native_download's status
    case "$2" in
        2)
            if [ "$1" = SHA256SUMS ] && [ -z "${PSEUDOLIFE_NATIVE_ARCHIVE_URL:-}" ]; then
                native_refuse "release v$NATIVE_VERSION has no SHA256SUMS at $native_base (it is not published yet, or predates the native client)" "Check out the newest published release and rerun its installer: $NATIVE_NEWEST_RELEASE (if that checks out v$NATIVE_VERSION itself, its release is still being published: rerun in a few minutes, or check out the tag before it)."
            elif [ "$1" = SHA256SUMS ]; then
                native_refuse "release v$NATIVE_VERSION has no SHA256SUMS at $native_base (releases before the native client carry none)" "Update this checkout to a newer release (git pull, or git checkout of a newer tag) and rerun."
            fi
            native_refuse "release v$NATIVE_VERSION has no $1 at $native_base, although its SHA256SUMS lists it" "Rerun later; if it persists, report it at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues." ;;
        3) native_refuse "$1 could not be fetched from $native_base (HTTP $NATIVE_HTTP_STATUS)" "Retry in a few minutes; if it persists, check a proxy or firewall in between (or PSEUDOLIFE_NATIVE_ARCHIVE_URL)." ;;
        4) native_refuse "$1 could not be written to $native_dir (curl exit 23, a write error)" "Free space there or make the folder writable, and rerun." ;;
        7) native_refuse "$1 could not be copied from $native_base to $native_dir" "Check that the file there is readable and that $native_dir is writable, then rerun." ;;
        5) native_refuse "curl, which downloads the native client, is not installed" "Install curl (apt install curl, dnf install curl, or your system's package) and rerun, or point PSEUDOLIFE_NATIVE_ARCHIVE_URL at a local folder holding the release's files." ;;
        *) native_refuse "$1 could not be fetched from $native_base (curl exit ${NATIVE_CURL_EXIT:-?}: network, proxy or TLS)" "Check the connection (or PSEUDOLIFE_NATIVE_ARCHIVE_URL) and retry." ;;
    esac
}
native_bounded() {  # $1 = both|out|windows, then the command; status 124 on timeout
    native_bound_which="$1"; shift
    native_bound_out="$(mktemp "${TMPDIR:-/tmp}/pseudolife-native-out.XXXXXX")" || return 125
    if [ "$native_bound_which" = out ]; then "$@" >"$native_bound_out" 2>/dev/null & else "$@" >"$native_bound_out" 2>&1 & fi
    native_bound_pid=$!
    native_bound_ticks=$((NATIVE_PROBE_SECONDS * 10))
    while kill -0 "$native_bound_pid" 2>/dev/null; do
        if [ "$native_bound_ticks" -le 0 ]; then
            if [ "$native_bound_which" = windows ]; then
                # The direct bridge child is still in this Bash job. Stop its
                # Windows process tree if it got as far as launching the client.
                native_bound_winpid="$(cat "/proc/$native_bound_pid/winpid" 2>/dev/null)" || native_bound_winpid=""
                if [ -n "$native_bound_winpid" ] && native_taskkill="$(native_windows_program taskkill.exe)"; then
                    "$native_taskkill" //PID "$native_bound_winpid" //T //F >/dev/null 2>&1 || true
                fi
            fi
            kill "$native_bound_pid" 2>/dev/null || true
            wait "$native_bound_pid" 2>/dev/null || true
            rm -f "$native_bound_out"
            return 124
        fi
        sleep 0.1
        native_bound_ticks=$((native_bound_ticks - 1))
    done
    native_bound_status=0
    wait "$native_bound_pid" || native_bound_status=$?
    cat "$native_bound_out"
    rm -f "$native_bound_out"
    return "$native_bound_status"
}
native_windows_root() {  # the Windows folder, as Windows names it
    printf '%s\n' "${SYSTEMROOT:-${SystemRoot:-C:\Windows}}"
}
native_windows_program() {  # $1 = a program's path under System32: echoes it as found on PATH, else there
    # Git Bash can run with a PATH that lacks the Windows folders (a cut-down
    # environment or a service), so a bare name is not enough to find them.
    local native_program_path
    native_program_path="$(command -v "${1##*/}" 2>/dev/null)" && { printf '%s\n' "$native_program_path"; return 0; }
    native_program_path="$(cygpath -u "$(native_windows_root)" 2>/dev/null)/System32/$1" || return 1
    [ -f "$native_program_path" ] || return 1
    printf '%s\n' "$native_program_path"
}
NATIVE_WINDOWS_POWERSHELL=WindowsPowerShell/v1.0/powershell.exe
native_windows_powershell() {  # runs Windows PowerShell with "$@"; 127 when it is not found
    local native_ps
    native_ps="$(native_windows_program "$NATIVE_WINDOWS_POWERSHELL")" || return 127
    # Started from PowerShell 7, Git Bash passes on a PSModulePath that names
    # PowerShell 7's modules first. Windows PowerShell 5.1 then loads those:
    # its Expand-Archive fails and still exits 0. Unset, it uses its own.
    ( unset PSModulePath; "$native_ps" -NoProfile -NonInteractive "$@" )
}
native_windows_version() {
    # Bash reduces a process status to eight bits. Have Windows PowerShell
    # report the full signed exit code on its first output line.
    local probe_ps probe_exe
    probe_ps="$(native_windows_program "$NATIVE_WINDOWS_POWERSHELL")" || return 1
    probe_exe="$(cygpath -w "$1")" || return 1
    # Keep the requested timeout for the client, with two seconds for the
    # bridge to start or clean up. The outer timeout still stops a hung bridge.
    local probe_seconds="$NATIVE_PROBE_SECONDS"
    local NATIVE_PROBE_SECONDS=$((probe_seconds + 2))
    PSEUDOLIFE_NATIVE_PROBE_EXE="$probe_exe" PSEUDOLIFE_NATIVE_PROBE_TIMEOUT="$probe_seconds" \
        native_bounded windows "$probe_ps" -NoProfile -NonInteractive -Command '
        $ErrorActionPreference = "Stop"
        $env:PSModulePath = $PSHOME + "\Modules"
        $info = [Diagnostics.ProcessStartInfo]::new($env:PSEUDOLIFE_NATIVE_PROBE_EXE, "version")
        $info.UseShellExecute = $false
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        $child = [Diagnostics.Process]::Start($info)
        try {
            $timeout = [int]$env:PSEUDOLIFE_NATIVE_PROBE_TIMEOUT * 1000
            $elapsed = [Diagnostics.Stopwatch]::StartNew()
            $out = $child.StandardOutput.ReadToEndAsync()
            $err = $child.StandardError.ReadToEndAsync()
            if (-not $child.WaitForExit($timeout) -or -not [Threading.Tasks.Task]::WaitAll(
                    [Threading.Tasks.Task[]]@($out, $err), [Math]::Max(0, $timeout - [int]$elapsed.ElapsedMilliseconds))) {
                try { $child.Kill(); $null = $child.WaitForExit(10000) } catch { }
                [Console]::WriteLine("timeout")
            } else {
                [Console]::WriteLine($child.ExitCode)
                [Console]::Write($out.Result)
                [Console]::Write($err.Result)
            }
        } finally { $child.Dispose() }
    '
}
native_stage_folder() {  # a new private folder in $native_stage_parent
    native_new_folder="$(mktemp -d "$native_stage_parent/pseudolife-native.XXXXXX" 2>/dev/null)" &&
        chmod 700 "$native_new_folder" && printf '%s\n' "$native_new_folder"
}
native_runs_from() {  # $1 = folder; status 1 when a program in it may not run
    printf '#!/bin/sh\nexit 0\n' >"$1/runs" 2>/dev/null || return 0
    native_probe_status=0
    { chmod 700 "$1/runs" && "$1/runs"; } >/dev/null 2>&1 || native_probe_status=1
    rm -f "$1/runs"
    return "$native_probe_status"
}
native_linux_run_fix() {  # the fix for a staged client that did not start, by its cause
    case "$native_says_status:$native_says" in
        # The loader names a missing symbol version; status 127 is a file that
        # is there and whose loader is not (a system without glibc).
        *GLIBC_*|127:*)
            echo "The Linux client needs glibc 2.35 or newer (Ubuntu 22.04, Debian 12); run this installer on such a system."
            return 0 ;;
        126:*)
            # Refused to run: the folder's doing when nothing runs from it.
            if ! native_runs_from "$native_stage_dir"; then
                echo "No program may run from $native_stage_parent (its file system is mounted noexec, or a security policy forbids it). Allow programs to run there (for a mount: sudo mount -o remount,exec <mount point>), then rerun."
                return 0
            fi ;;
    esac
    echo "Rerun; if it persists, report it at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues."
}
native_unstage() {  # removes this run's staging directory
    if [ -n "${native_stage_dir:-}" ] && [ -d "$native_stage_dir" ]; then rm -rf "$native_stage_dir"; fi
    native_stage_dir=""
}
native_exit() {  # the EXIT trap: the staged copy goes, and an exit after the first host change says so
    native_exit_status=$?
    native_unstage
    # A failure before the first change is a refusal, whatever stopped it, and
    # a refusal after one is a failure.
    native_changed="$NATIVE_HOST_CHANGING${NATIVE_MAY_HAVE_CHANGED:-}"
    case "$native_exit_status${native_changed:+:changed}" in 1) exit 2 ;; 2:changed) native_exit_status=1 ;; esac
    if [ "$native_exit_status" != 0 ] && [ -n "$NATIVE_HOST_CHANGING" ] && [ -z "$NATIVE_PART_WAY_SAID${NATIVE_RUN_DONE:-}" ]; then
        native_part="The install stopped part way: what the lines marked ==> above report stays as it is"
        [ -z "$NATIVE_INSTALLED_AT" ] || native_part="$native_part, the native client among it (installed at $NATIVE_INSTALLED_AT)"
        echo "$native_part. Rerun the installer to finish, once the cause this run reports is fixed." >&2
    fi
    exit "$native_exit_status"
}
native_refuse() {  # $1 = cause, $2 = fix
    if [ -n "$NATIVE_HOST_CHANGING" ]; then
        NATIVE_PART_WAY_SAID=1
        echo "The install stopped part way: $1. $2 Then rerun the installer to finish; the steps it already completed are kept." >&2
        exit 1
    fi
    # A download already made is kept for a rerun, and the refusal says where.
    native_left=" Nothing was changed."
    if [ -n "${native_dir:-}" ] && [ -d "$native_dir" ] && [ -n "$(ls -A "$native_dir" 2>/dev/null)" ]; then
        # Name what is there: the download, or only the release's SHA256SUMS
        # when the archive was never fetched or was removed.
        native_kept="the download"
        if [ -n "${native_name:-}" ] && [ ! -f "$native_dir/$native_name" ] && [ -f "$native_dir/SHA256SUMS" ]; then
            native_kept="SHA256SUMS"
        fi
        native_left=" Nothing else was changed: $native_kept in $native_dir is kept for a rerun (delete it to free the space)."
    fi
    echo "The native pseudolife-mcp client cannot be installed: $1. $2$native_left" >&2
    exit 2
}
# The one command that checks out the newest release tag, printed as the fix
# when this checkout's release cannot serve this installer (issue #1994).
NATIVE_NEWEST_RELEASE="git fetch --tags origin && git checkout \"\$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)\""
# A tunnel registered to start by itself through this machine's Python
# client (issue #1632) stops the install, before the host changes or, when
# runtime install itself refuses later, part way.
NATIVE_TUNNEL_CAUSE="a tunnel is registered to start by itself through this machine's Python client, and the native client retired the tunnel command, so that registration would only fail"
native_stage() {  # fetch, verify, extract and run the release binary; refuses on any failure
    # The staged copy is only for this run; the verified download is kept.
    trap native_exit EXIT
    # The release version is the native client crate's: `version` in the
    # [package] table of rust/shim/Cargo.toml (rust/ci/release_version.py),
    # a one-line basic or literal string; a leading byte-order mark is ignored.
    NATIVE_VERSION="$(awk -v bom="$(printf '\357\273\277')" '
        NR == 1 { sub("^" bom, "") }
        { sub(/\r$/, "") }
        /^[[:space:]]*\[/ { t = $0; sub(/#.*/, "", t); gsub(/[[:space:]]/, "", t); next }
        t == "[package]" && /^[[:space:]]*version[[:space:]]*=[[:space:]]*("[^"]+"|\047[^\047]+\047)/ {
            v = $0; sub(/^[^=]*=[[:space:]]*/, "", v); q = substr(v, 1, 1); v = substr(v, 2)
            sub(q ".*", "", v); print v; exit
        }' "$repo/rust/shim/Cargo.toml" 2>/dev/null)" || NATIVE_VERSION=""
    [ -n "$NATIVE_VERSION" ] || native_refuse "this checkout's rust/shim/Cargo.toml names no version" "Check out a release tag (git checkout v<version>) and rerun."
    NATIVE_TARGET="$(native_target)"
    if [ -z "$NATIVE_TARGET" ] && [ -n "${PSEUDOLIFE_NATIVE_TARGET:-}" ]; then
        native_refuse "PSEUDOLIFE_NATIVE_TARGET names $PSEUDOLIFE_NATIVE_TARGET, which no release publishes" "Set it to one of x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu, x86_64-apple-darwin, aarch64-apple-darwin, x86_64-pc-windows-msvc, or unset it."
    fi
    [ -n "$NATIVE_TARGET" ] || native_refuse "no native client is published for this platform ($(uname -s 2>/dev/null) $(uname -m 2>/dev/null)); releases carry Linux x86_64 and aarch64, macOS Intel and Apple silicon, and Windows x86_64" "Run this installer on one of those (a machine there can use a daemon elsewhere with --client-only)."
    case "$NATIVE_TARGET" in
        *windows*) native_name="pseudolife-mcp-$NATIVE_VERSION-$NATIVE_TARGET.zip"; native_binary=pseudolife-mcp.exe ;;
        *) native_name="pseudolife-mcp-$NATIVE_VERSION-$NATIVE_TARGET.tar.gz"; native_binary=pseudolife-mcp ;;
    esac
    native_base="${PSEUDOLIFE_NATIVE_ARCHIVE_URL:-https://github.com/Pseudogiant-xr/Pseudolife-MCP/releases/download/v$NATIVE_VERSION}"
    native_base="${native_base%/}"
    case "$native_base" in
        http://*|https://*)
            native_authority="${native_base#*://}"; native_authority="${native_authority%%/*}"
            case "$native_authority" in
                *@*) native_refuse "PSEUDOLIFE_NATIVE_ARCHIVE_URL carries a user name or password, which would be printed with any download error" "Serve the archives without credentials in the URL." ;;
            esac ;;
    esac
    native_dir="$HOME/.pseudolife-mcp/downloads/$NATIVE_VERSION"
    # Owner-only, but only for the directories this run creates.
    for native_new in "$HOME/.pseudolife-mcp" "$HOME/.pseudolife-mcp/downloads" "$native_dir"; do
        [ -d "$native_new" ] || { mkdir -p "$native_new" && chmod 700 "$native_new"; } 2>/dev/null || true
    done
    # A folder that could not be made is the cause, not the download after it.
    if [ ! -d "$native_dir" ] || [ ! -w "$native_dir" ]; then
        native_refuse "the download folder $native_dir could not be made or written" "Check that $HOME/.pseudolife-mcp is a folder you can write (free space, permissions, or a file in its place) and rerun."
    fi
    NATIVE_SUMS="$native_dir/SHA256SUMS"
    NATIVE_ARCHIVE="$native_dir/$native_name"
    native_sums_status=0
    native_download SHA256SUMS "$NATIVE_SUMS" || native_sums_status=$?
    [ "$native_sums_status" = 0 ] || native_fetch_refuse SHA256SUMS "$native_sums_status"
    # Either standard form of a checksum line: two spaces, or space-asterisk
    # (binary mode, as sha256sum writes under Git Bash); nothing looser.
    # The name is compared as a string, not a regex: a version may hold `+`
    # (a PEP 440 local version), which a pattern would read as a quantifier.
    # The pattern keeps its leading "(": bash 3.2 (macOS's /bin/bash) ends a
    # $( ) at the first ")" that balances, so a bare pattern would cut it short.
    native_expected="$(grep -E '^[0-9a-f]{64} [ *]' "$NATIVE_SUMS" | while IFS= read -r native_line || [ -n "$native_line" ]; do
        native_digest="${native_line%% *}"
        case "${native_line#"$native_digest"}" in
            ("  $native_name"|" *$native_name") printf '%s\n' "$native_digest" ;;
        esac
    done)" || native_expected=""
    # A line ending in the name after a blank or an asterisk names the
    # archive in no standard form: that release does carry this platform.
    # A CRLF file reads as the grep above reads it (Git Bash's grep drops CRs).
    native_named=""
    while IFS= read -r native_line || [ -n "$native_line" ]; do
        case "${native_line%$'\r'}" in
            (*" $native_name"|*$'\t'"$native_name"|*"*$native_name") native_named=1 ;;
        esac
    done <"$NATIVE_SUMS"
    case "$(printf '%s\n' "$native_expected" | grep -c . || true)" in
        1) ;;
        0) if [ -n "$native_named" ]; then
               native_refuse "SHA256SUMS of release v$NATIVE_VERSION lists $native_name 0 times, not once (a line names it in no standard checksum form)" "Rerun later; if it persists, report it at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues."
           fi
           native_refuse "release v$NATIVE_VERSION publishes no native client for $NATIVE_TARGET (its SHA256SUMS lists no $native_name)" "Run this installer on a platform the release carries." ;;
        *) native_refuse "SHA256SUMS of release v$NATIVE_VERSION lists $native_name $(printf '%s\n' "$native_expected" | grep -c . || true) times, not once" "Rerun later; if it persists, report it at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues." ;;
    esac
    if [ ! -f "$NATIVE_ARCHIVE" ] || [ "$(native_sha256 "$NATIVE_ARCHIVE" 2>/dev/null)" != "$native_expected" ]; then
        native_archive_status=0
        native_download "$native_name" "$NATIVE_ARCHIVE" || native_archive_status=$?
        [ "$native_archive_status" = 0 ] || native_fetch_refuse "$native_name" "$native_archive_status"
    fi
    native_actual="$(native_sha256 "$NATIVE_ARCHIVE")" ||
        native_refuse "neither sha256sum nor shasum is installed to verify the download" "Install coreutils (sha256sum) and rerun."
    if [ "$native_actual" != "$native_expected" ]; then
        rm -f "$NATIVE_ARCHIVE"
        native_refuse "$native_name does not match the release's SHA256SUMS (the downloaded archive was removed)" "Rerun to download it again."
    fi
    # The staged client is run, and a hardened system lets no program run from
    # its temporary folder (noexec). It is unpacked beside the download then,
    # under the home folder. Windows has no such mount.
    native_stage_parent="${TMPDIR:-/tmp}"
    native_stage_dir="$(native_stage_folder)" || native_stage_dir=""
    case "$native_name" in
        *.zip) ;;
        *)
            if [ -z "$native_stage_dir" ] || ! native_runs_from "$native_stage_dir"; then
                native_unstage
                native_stage_parent="$native_dir"
                native_stage_dir="$(native_stage_folder)" || native_stage_dir=""
            fi ;;
    esac
    [ -n "$native_stage_dir" ] ||
        native_refuse "no private staging directory could be made" "Free space in $native_stage_parent and rerun."
    # Git for Windows stopped shipping unzip in 2.56.1(2); Windows PowerShell
    # unpacks the archive there instead.
    native_unpacker=""
    native_unpack_status=0
    case "$native_name" in
        *.zip)
            if command -v unzip >/dev/null 2>&1; then
                native_unpacker=unzip
                unzip -q -o "$NATIVE_ARCHIVE" "$native_binary" -d "$native_stage_dir" || native_unpack_status=$?
            elif native_windows_program "$NATIVE_WINDOWS_POWERSHELL" >/dev/null; then
                native_unpacker="Windows PowerShell's Expand-Archive"
                # Its own modules only, and its Archive module by path: no
                # other module of that name takes over. Windows PowerShell
                # always adds Program Files' modules to an inherited path, and
                # finding a command there first can mean reading every module
                # installed (tens of seconds on a hosted runner); only the
                # session can narrow it. The paths travel in the environment,
                # so no character in them (an apostrophe) can break the command.
                PSEUDOLIFE_UNPACK_ARCHIVE="$(cygpath -w "$NATIVE_ARCHIVE")" PSEUDOLIFE_UNPACK_DIR="$(cygpath -w "$native_stage_dir")" \
                    native_windows_powershell -Command "\$ErrorActionPreference = 'Stop'; \$env:PSModulePath = \$PSHOME + '\\Modules'; Import-Module (Join-Path \$PSHOME 'Modules\\Microsoft.PowerShell.Archive'); Expand-Archive -LiteralPath \$env:PSEUDOLIFE_UNPACK_ARCHIVE -DestinationPath \$env:PSEUDOLIFE_UNPACK_DIR -Force" ||
                    native_unpack_status=$?
            else
                native_refuse "no program here unpacks $native_name: unzip is not on PATH, and Windows PowerShell is neither on PATH nor at $(native_windows_root)\\System32\\WindowsPowerShell\\v1.0\\powershell.exe" "Rerun with SYSTEMROOT naming the Windows folder that holds System32\\WindowsPowerShell, or install from PowerShell 7 with ops\\install.ps1, which unpacks the archive itself."
            fi ;;
        *)
            native_unpacker=tar
            tar -xzf "$NATIVE_ARCHIVE" -C "$native_stage_dir" "$native_binary" || native_unpack_status=$? ;;
    esac
    [ "$native_unpack_status" = 0 ] ||
        native_refuse "$native_name could not be unpacked into a staging folder in $native_stage_parent ($native_unpacker exited $native_unpack_status; its message is above)" "Fix what that message names (often free space there, or an antivirus blocking the folder) and rerun."
    NATIVE_STAGED="$native_stage_dir/$native_binary"
    [ -f "$NATIVE_STAGED" ] ||
        native_refuse "$native_name unpacked without $native_binary ($native_unpacker reported success but left no such file)" "Rerun; if it persists, report it at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues."
    chmod 755 "$NATIVE_STAGED" 2>/dev/null || true
    native_says=""
    native_says_status=""
    if [ "$NATIVE_TARGET" = x86_64-pc-windows-msvc ] && command -v cygpath >/dev/null 2>&1; then
        native_bridge_status=0
        native_result="$(native_windows_version "$NATIVE_STAGED" 2>&1)" || native_bridge_status=$?
        case "$native_bridge_status" in
            0)
                native_status_line="${native_result%%$'\n'*}"
                native_says_status="${native_status_line%$'\r'}"
                if [ "$native_says_status" != timeout ]; then
                    case "${native_says_status#-}" in ""|*[!0-9]*) native_says_status="" ;; esac
                fi
                [ "$native_status_line" = "$native_result" ] || native_says="${native_result#*$'\n'}" ;;
            124) native_says_status=timeout ;;
        esac
    fi
    if [ -z "$native_says_status" ]; then
        # A restricted PowerShell can refuse the bridge while allowing the
        # client itself. In that case Bash can still probe it directly.
        native_says_status=0
        native_says="$(native_bounded both "$NATIVE_STAGED" version)" || native_says_status=$?
        [ "$native_says_status" != 124 ] || native_says_status=timeout
    fi
    [ "$native_says_status" != timeout ] ||
        native_refuse "the downloaded client did not answer version within $NATIVE_PROBE_SECONDS s" "Rerun; if it persists, report it at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues."
    if [ "$native_says_status" != 0 ]; then
        if [ "$NATIVE_TARGET" = x86_64-pc-windows-msvc ] && [ "$native_says_status" = -1073741515 ]; then
            native_refuse "Windows could not start the downloaded client because a system library is missing (exit code -1073741515, 0xC0000135)" "Install the Microsoft Visual C++ Redistributable for x64 before rerunning with this archive. To install without the Redistributable, check out a release tag that bundles the Windows C runtime and rerun that tag's installer with its matching archive."
        fi
        case "$NATIVE_TARGET" in
            *linux*) native_run_fix="$(native_linux_run_fix)" ;;
            *apple*) native_run_fix="The macOS client needs macOS 11 or newer." ;;
            *) native_run_fix="Check that nothing (an antivirus or an execution policy) blocks it, and rerun." ;;
        esac
        native_detail="${native_says%%$'\n'*}"
        native_detail="${native_detail%$'\r'}"
        if [ -n "$native_says_status" ]; then
            native_detail="exit code $native_says_status${native_detail:+, $native_detail}"
        fi
        native_refuse "the downloaded client does not run on this host${native_detail:+ ($native_detail)}" "$native_run_fix"
    fi
    native_protocol_status=0
    native_protocol="$(native_bounded out "$NATIVE_STAGED" installer --capability)" || native_protocol_status=$?
    [ "$native_protocol_status" != 124 ] ||
        native_refuse "the downloaded client did not answer installer --capability within $NATIVE_PROBE_SECONDS s" "Rerun; if it persists, report it at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues."
    [ "$native_protocol_status" = 0 ] || native_protocol=""
    native_protocol="${native_protocol%$'\r'}"
    native_level=""
    case "$native_protocol" in
        "pseudolife-mcp installer-protocol "*) native_level="${native_protocol#pseudolife-mcp installer-protocol }" ;;
    esac
    # Exactly one line, and a level of 1 to 9 digits with no leading zero, so
    # `[ -lt ]` below never sees a number it cannot compare.
    case "$native_level" in ""|*[!0-9]*|0?*|??????????*) native_level=-1 ;; esac
    if [ "$native_level" -lt "$NATIVE_INSTALLER_PROTOCOL" ]; then
        native_refuse "the native client $NATIVE_VERSION predates this installer: it does not answer installer --capability with pseudolife-mcp installer-protocol $NATIVE_INSTALLER_PROTOCOL or newer, so it lacks installer steps this checkout runs (a checkout of master can be ahead of the newest release)" "Check out the newest release and rerun its installer: $NATIVE_NEWEST_RELEASE"
    fi
    # A tunnel registered to start by itself through this machine's Python
    # client (issue #1632) is refused here, before the host changes, naming
    # its removal; the Python client is not installed for it. A release without the check answers a usage error, and
    # one that does not answer in time is not waited for; runtime install
    # itself refuses the same move later.
    native_check_status=0
    native_check_says="$(native_bounded both "$NATIVE_STAGED" runtime install --check)" || native_check_status=$?
    # A release up to 0.27.0 still tells the user to stay on the Python
    # client by rerunning with PSEUDOLIFE_SHIM_ENGINE=python, which this
    # installer no longer offers; that sentence goes, its removal commands
    # stay. Text from a newer release has neither, and passes unchanged.
    native_check_says="$(printf '%s\n' "$native_check_says" | sed -e 's/; to stay on it, rerun the installer [^.]*\././' \
        -e 's/ (or keep the Python client: rerun the installer [^)]*)//')"
    if [ "$native_check_status" = 3 ]; then
        printf '%s\n' "$native_check_says" >&2
        native_refuse "$NATIVE_TUNNEL_CAUSE" "Remove the autostart with the command the line above names, then rerun the installer. That ends the tunnel for good, since the native client does not run tunnels; docs/guide/tunnels.md has the rest of the cleanup."
    elif [ "$native_check_status" = 124 ]; then
        echo "  the tunnel-service check did not answer in $NATIVE_PROBE_SECONDS s; runtime install checks again later" >&2
    elif [ "$native_check_status" = 0 ] && [ -n "$native_check_says" ]; then
        printf '%s\n' "$native_check_says" >&2
    fi
}
# ensure_shim's install: the verified archive into a new side-by-side runtime
# behind the stable launcher. Status 0 with SHIM_PATH set, else 1.
native_install() {
    [ -n "${NATIVE_STAGED:-}" ] || native_stage
    native_launcher_before="$(native_installed_launcher)"
    native_sum_before=""
    [ -z "$native_launcher_before" ] || native_sum_before="$(native_sha256 "$native_launcher_before" 2>/dev/null || true)"
    native_changing_before="${NATIVE_HOST_CHANGING:-}"
    NATIVE_HOST_CHANGING=1
    native_install_status=0
    # Its own messages are relayed after it ends, without a release up to
    # 0.27.0's advice to stay on the Python client (as for its --check above).
    native_install_err="$(mktemp "${TMPDIR:-/tmp}/pseudolife-native-err.XXXXXX" 2>/dev/null)" || native_install_err=""
    if [ -n "$native_install_err" ]; then
        native_install_out="$("$NATIVE_STAGED" runtime install --archive "$NATIVE_ARCHIVE" --sha256sums "$NATIVE_SUMS" --version "$NATIVE_VERSION" 2>"$native_install_err")" || native_install_status=$?
        [ ! -s "$native_install_err" ] || sed -e 's/; to stay on it, rerun the installer [^.]*\././' \
            -e 's/ (or keep the Python client: rerun the installer [^)]*)//' "$native_install_err" >&2
        rm -f "$native_install_err"
    else
        native_install_out="$("$NATIVE_STAGED" runtime install --archive "$NATIVE_ARCHIVE" --sha256sums "$NATIVE_SUMS" --version "$NATIVE_VERSION")" || native_install_status=$?
    fi
    if [ "$native_install_status" = 3 ]; then
        # runtime install refused before it changed anything (a tunnel
        # registered to start by itself runs this machine's Python client; its
        # line is above): the install stops, part way when an earlier step
        # changed the host.
        NATIVE_HOST_CHANGING="$native_changing_before"
        if [ -n "$NATIVE_HOST_CHANGING" ]; then
            native_refuse "$NATIVE_TUNNEL_CAUSE, so the native client was not installed" "Remove the autostart with the command the line above names (that ends the tunnel for good, since the native client does not run tunnels)."
        fi
        native_refuse "$NATIVE_TUNNEL_CAUSE" "Remove the autostart with the command the line above names, then rerun the installer. That ends the tunnel for good, since the native client does not run tunnels; docs/guide/tunnels.md has the rest of the cleanup."
    fi
    [ "$native_install_status" = 0 ] || return 1
    native_launcher="$(printf '%s\n' "$native_install_out" | tail -1)"
    native_launcher="${native_launcher%$'\r'}"
    if command -v cygpath >/dev/null 2>&1; then
        case "$native_launcher" in [A-Za-z]:\\*) native_launcher="$(cygpath -u "$native_launcher")" ;; esac
    fi
    [ -n "$native_launcher" ] && [ -f "$native_launcher" ] || return 1
    SHIM_PATH="$native_launcher"
    NATIVE_INSTALLED_AT="$SHIM_PATH"
    # An explicit native choice ends a recorded Python one (ops/install.sh,
    # client engine): a defaulted run never gets here with that record.
    # The same home ops/install.sh reads it in (USERPROFILE under Git Bash).
    native_engine_home="$HOME"
    if [ -n "${USERPROFILE:-}" ] && command -v cygpath >/dev/null 2>&1; then
        native_engine_home="$(cygpath -u "$USERPROFILE" 2>/dev/null || printf '%s' "$HOME")"
    fi
    native_engine_record="$native_engine_home/.pseudolife-mcp/client-engine"
    if [ -f "$native_engine_record" ]; then
        if rm -f "$native_engine_record"; then
            echo "  The recorded Python client choice ($native_engine_record) is removed: later installer runs and updates keep the native client."
        else
            echo "WARNING: the recorded Python client choice $native_engine_record could not be removed, so a later installer run without PSEUDOLIFE_SHIM_ENGINE=native is refused; delete that file." >&2
        fi
    fi
    if [ -n "$native_sum_before" ] && [ "$native_sum_before" = "$(native_sha256 "$SHIM_PATH" 2>/dev/null)" ]; then
        step "Native client $NATIVE_VERSION already installed at $SHIM_PATH; nothing changed"
    else
        step "Native client $NATIVE_VERSION installed at $SHIM_PATH (running sessions keep the client they started with)"
    fi
    # Said unless the link is simply in place: an entry left alone, one moved
    # aside, a failure, or a link whose directory is not on PATH.
    native_expose_report="$("$SHIM_PATH" installer expose --json 2>/dev/null)" || true
    native_expose_state="$(printf '%s' "$native_expose_report" | native_helper json-field state)" || native_expose_state=""
    native_expose_hint="$(printf '%s' "$native_expose_report" | native_helper json-field hint)" || native_expose_hint=""
    case "$native_expose_state" in
        ""|linked|current) [ -z "$native_expose_hint" ] || echo "  pseudolife-mcp on PATH: $native_expose_hint" ;;
        *) echo "  pseudolife-mcp on PATH: $(printf '%s' "$native_expose_report" | native_helper json-field detail)${native_expose_hint:+; $native_expose_hint}" ;;
    esac
    native_user_path
    return 0
}
native_user_path() {  # Git Bash on Windows: the launcher's directory first on the user PATH, as install.ps1 does
    case "$(uname -s 2>/dev/null)" in MINGW*|MSYS*|CYGWIN*) ;; *) return 0 ;; esac
    # A test's or a custom layout never touches PATH.
    [ -z "${PSEUDOLIFE_SHIM_LAUNCHER:-}" ] || return 0
    native_path_dir="$(cygpath -w "$(dirname "$SHIM_PATH")" 2>/dev/null)" || return 0
    native_path_state="$(native_windows_powershell -ExecutionPolicy Bypass -File "$(cygpath -w "$repo/ops/add-user-path.ps1")" -Dir "$native_path_dir" 2>/dev/null | tr -d '\r')" || native_path_state=failed
    case "$native_path_state" in
        current) ;;
        changed) echo "  shim: $native_path_dir is now first on your user PATH; new terminals run pseudolife-mcp from there" ;;
        *) echo "  shim: the user PATH could not be updated; run $SHIM_PATH by its full path" ;;
    esac
    # This run's later steps find the launcher by name too. The window that it
    # was started from does not, so the end of the run names the whole path.
    native_path_found="$(command -v pseudolife-mcp 2>/dev/null || true)"
    if [ -z "$native_path_found" ] || ! [ "$native_path_found" -ef "$SHIM_PATH" ]; then
        NATIVE_PATH_NOTE=" (in this window, run it as \"$SHIM_PATH\")"
    fi
    PATH="$(dirname "$SHIM_PATH"):$PATH"
    export PATH
}
native_installed_launcher() {  # echoes the stable launcher when it is the native client
    native_candidate="${PSEUDOLIFE_SHIM_LAUNCHER:-${XDG_DATA_HOME:-$HOME/.local/share}/pseudolife-mcp/bin/pseudolife-mcp}"
    case "$(uname -s 2>/dev/null)" in
        MINGW*|MSYS*|CYGWIN*)
            if [ -z "${PSEUDOLIFE_SHIM_LAUNCHER:-}" ] && [ -n "${LOCALAPPDATA:-}" ]; then
                native_candidate="$(cygpath -u "$LOCALAPPDATA")/pseudolife-mcp/bin/pseudolife-mcp.exe"
            fi ;;
    esac
    [ -f "$native_candidate" ] || return 0
    native_capability="$("$native_candidate" update --native-capability 2>/dev/null)" || return 0
    [ "${native_capability%$'\r'}" = "pseudolife-mcp native-update-v1" ] || return 0
    printf '%s\n' "$native_candidate"
}
native_helper() {  # runs one installer step of this run's verified native client
    # Always the staged copy: a launcher already on this host may be an older
    # release without these steps, and the staged copy is the exact release
    # ensure_shim installs. It stays until this run exits. Before a first
    # install's stage 2 nothing is staged: status 127, and a caller with a
    # rule of its own (the loopback test) uses that.
    [ -n "${NATIVE_STAGED:-}" ] || return 127
    "$NATIVE_STAGED" installer "$@"
}
# <<< native client <<<
# >>> antigravity here >>>
# Google Antigravity makes ~/.gemini/config when it is opened. The copy that
# T3 Code brings keeps its settings in T3 Code's own folder, where the file is
# there once it has started. At each start T3 Code takes the file in
# ~/.gemini/config over, unless its own has other contents (issue #2752). One
# that names Pseudolife already works: it counts only for a user who asks for
# Antigravity ($1 = asked).
antigravity_here() {
    local copy
    [ ! -d "$HOME/.gemini/config" ] || return 0
    for copy in "$HOME/.t3/userdata/providers/antigravity"/*/config/mcp_config.json; do
        [ -f "$copy" ] || continue
        if [ "${1:-}" = asked ] || ! grep -qs '"pseudolife-memory"' "$copy"; then return 0; fi
    done
    return 1
}
# What the installer cannot settle inside T3 Code; $1 = the registration's result.
antigravity_t3_notes() {
    local copy found=""
    for copy in "$HOME/.t3/userdata/providers/antigravity"/*/config/mcp_config.json; do
        [ -f "$copy" ] || continue
        found=1
        if [ -s "$copy" ] && ! grep -qs '"pseudolife-memory"' "$copy"; then
            echo "T3 Code has settings of its own for Google Antigravity, without a Pseudolife entry: $copy. If a new session with a Google model in T3 Code has no memory tools, copy the entry pseudolife-memory under mcpServers from $HOME/.gemini/config/mcp_config.json into that file."
        fi
    done
    if [ -n "$found" ] && [ "$1" = registered ]; then
        echo "T3 Code writes no thread titles or commit messages with a Google model that has tools like this memory. If it did so until now, choose another model for them in its settings."
    fi
}
# <<< antigravity here <<<
# >>> a bank on this computer >>>
names_this_computer() {  # $1 = a daemon URL
    printf '%s' "${1#*://}" |
        grep -Eiq '^(([^]/:@[]*\.)?localhost|127(\.[0-9]{1,3}){3}|\[(0{0,4}:){2,7}0{0,3}1\]|\[::ffff:127(\.[0-9]{1,3}){3}\])([:/]|$)'
}
# Whether this run is about a bank on this computer, as far as the flags and
# the environment say. Claude Code hands on the address that an earlier run
# wrote into its settings, so that variable alone makes nothing a new install.
bank_is_here() {
    [ -z "${CLIENT_ONLY:-}" ] || return 1
    [ -n "${DAEMON_URL:-}${PSEUDOLIFE_MCP_DAEMON_URL:-}" ] || return 0
    names_this_computer "${DAEMON_URL:-$PSEUDOLIFE_MCP_DAEMON_URL}"
}
# <<< a bank on this computer <<<
# >>> the user's answers >>>
# No terminal to ask on, and no choice made: the defaults would decide about
# many GB of disk and about where the user's notes go. Asked before anything is
# downloaded. A rerun has its answers in the managed block of ops/.env, and so
# has an install from before they were recorded there. An address of another
# computer makes a client-only install; one of this computer does not.
questions_for_the_user() {
    local found="" agent
    for agent in claude codex gemini; do
        if command -v "$agent" >/dev/null 2>&1; then found="${found:+$found,}$agent"; fi
    done
    if antigravity_here && [ "${TRANSPORT:-shim}" = shim ]; then found="${found:+$found,}antigravity"; fi
    echo "Nothing was changed: there is no terminal to ask on, and neither --yes nor --extractor was given."
    echo "If you are a coding agent, put these questions to the user, then run the installer with the answers."
    echo ""
    echo "  1. Where does the memory bank live?"
    echo "     On this computer: no flag. It needs Docker; on Linux, members of the docker group can become root."
    echo "     On another computer that already runs it: --client-only --daemon-url <url> --pairing-code <code>, and questions 3 and 4 only."
    echo "  2. Which model reads the notes and turns them into facts?"
    # >>> extractor catalogue: mode question >>>
    echo "     --extractor sidecar: a local model on this computer. The notes stay here. Needs 13 GB of free disk, and 10 GB of memory for Docker."
    echo "     --extractor claude-only: Claude, through this computer's Claude Code login (Max plan). The notes go to Anthropic. Needs 9 GB of free disk, and 4 GB of memory for Docker. No dreams while Claude does not answer."
    echo "     --extractor claude-fallback: Claude as above, and the local model when Claude does not answer. Disk and memory as for sidecar."
    echo "     --extractor openai-only: a GPT model, through this computer's Codex login (ChatGPT plan). The notes go to OpenAI. Needs 9 GB of free disk, and 4 GB of memory for Docker. No dreams while OpenAI does not answer."
    echo "     --extractor openai-fallback: a GPT model as above, and the local model when OpenAI does not answer. Disk and memory as for sidecar."
    echo "     --extractor endpoint --extractor-url <url> --model <name>: a model server you name (LM Studio, Ollama, vLLM, a hosted one). The notes go to that server. Needs 9 GB of free disk, and 4 GB of memory for Docker."
    echo "     --extractor endpoint-fallback --extractor-url <url> --model <name>: that server, and the local model when it does not answer. Disk and memory as for sidecar."
    # <<< extractor catalogue: mode question <<<
    echo "  3. Which apps share the memory? --client <list>: claude, codex, gemini, claude-desktop, antigravity (found here: ${found:-none}), or generic: any other app, for which the installer prints a configuration to paste."
    echo "  4. Only with codex: may Pseudolife's hooks run outside Codex's sandbox, and may Codex handle mail from other agents without asking?"
    echo "     Yes: --codex-hook-trust yes. Later updates then approve the hooks of each release too."
    echo "     No: --codex-hooks skip --instructions append. Codex then gets written instructions in ~/.codex/AGENTS.md, and so do Claude Code without its plugin (~/.claude/CLAUDE.md) and Gemini CLI (~/.gemini/GEMINI.md) if you chose them."
    echo ""
    echo "For example: ops/install.sh --yes --client ${found:-generic} --extractor sidecar"
    echo "If the user leaves all of it to the defaults: ops/install.sh --yes (the local model, every app found here, no Codex hooks)."
}
if [ -n "$INSTALLER_UNASKED" ]; then
    if bank_is_here && ! { [ -f "$env_file" ] && grep -qF -- "$ENV_BEGIN" "$env_file"; }; then
        questions_for_the_user
        exit 2
    fi
    echo "Unattended install: no prompts; the recorded choices and documented defaults apply (explicit flags override)."
fi
# <<< the user's answers <<<

# >>> native client stage >>>
# Fetched and verified before anything here changes: a refusal leaves the
# host as it was. A rerun reads its recorded choices through it, so it is
# staged here; a first install stages it at stage 2, after its flags are
# checked, so a mistyped flag is refused without a download.
if [ -f "$env_file" ] && bank_is_here; then
    native_stage
fi
# <<< native client stage <<<

# >>> recorded choices >>>
installer_state() { native_helper state "$@"; }
INSTALLER_RERUN=""
RECORDED_BANK_LOCATION=""
RECORDED_INSTRUCTIONS_GEMINI=""
RECORDED_INSTRUCTIONS_GENERIC=""
restored_extractor=""
restored_extractor_requested=""
restored_client=""
if [ -f "$env_file" ] && bank_is_here; then
    recorded_choices="$(installer_state choices --env-file "$env_file")" || exit 2
    while IFS='=' read -r choice_key choice_value; do
        case "$choice_key" in
            EXTRACTOR)
                if [ -z "$EXTRACTOR" ]; then EXTRACTOR="$choice_value"; restored_extractor=1; fi ;;
            MODEL) [ -z "$restored_extractor" ] || [ -n "$MODEL" ] || MODEL="$choice_value" ;;
            EXTRACTOR_URL) [ -z "$restored_extractor" ] || [ -n "$EXTRACTOR_URL" ] || EXTRACTOR_URL="$choice_value" ;;
            SHIM_PORT) case " $EXPLICIT_ARGS " in *" --shim-port "*) ;; *) [ -z "$restored_extractor" ] || [ "$SHIM_PORT" != 0 ] || SHIM_PORT="$choice_value" ;; esac ;;
            CLIENT)
                if [ -z "$CLIENT" ]; then CLIENT="$choice_value"; restored_client=1; fi ;;
            BANK_LOCATION) RECORDED_BANK_LOCATION="$choice_value"; INSTALLER_RERUN=1 ;;
            INSTRUCTIONS_GEMINI) RECORDED_INSTRUCTIONS_GEMINI="$choice_value" ;;
            INSTRUCTIONS_GENERIC) RECORDED_INSTRUCTIONS_GENERIC="$choice_value" ;;
            GENERIC_TARGET_JSON)
                case " $EXPLICIT_ARGS " in *" --agents-file "*) ;; *)
                    AGENTS_FILE="$(printf '%s' "$choice_value" | native_helper json-string)"
                    if command -v cygpath >/dev/null 2>&1; then AGENTS_FILE="$(cygpath -u "$AGENTS_FILE")"; fi ;;
                esac ;;
            INSTRUCTIONS) case " $EXPLICIT_ARGS " in *" --instructions "*|*" --claude-md "*) ;; *) INSTRUCTIONS="$choice_value" ;; esac ;;
            CODEX_HOOKS) case " $EXPLICIT_ARGS " in *" --codex-hooks "*) ;; *) CODEX_HOOKS="$choice_value" ;; esac ;;
            CLAUDE_PLUGIN) case " $EXPLICIT_ARGS " in *" --claude-plugin "*) ;; *) CLAUDE_PLUGIN="$choice_value" ;; esac ;;
            CLAUDE_LEGACY_HOOKS) case " $EXPLICIT_ARGS " in *" --claude-legacy-hooks "*) ;; *) CLAUDE_LEGACY_HOOKS="$choice_value" ;; esac ;;
            TRANSPORT) case " $EXPLICIT_ARGS " in *" --transport "*) ;; *) TRANSPORT="$choice_value" ;; esac ;;
            NO_TOKEN) case " $EXPLICIT_ARGS " in *" --no-token "*|*" --no-token=0 "*) ;; *) [ "$choice_value" != 1 ] || NO_TOKEN=1 ;; esac ;;
        esac
    done <<< "$recorded_choices"
    if [ -n "$restored_client$restored_extractor" ]; then
        # A marker inside the managed block must match the restored choice.
        saved_requests="$(awk -v b="$ENV_BEGIN" -v e="$ENV_END" '
            { sub(/\r$/, "") }
            $0 == b { inside=1; next }
            $0 == e { inside=0; next }
            inside && /^PSEUDOLIFE_INSTALL_CLIENT_REQUESTED=/ {
                client=substr($0, index($0, "=") + 1)
            }
            inside && /^PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED=/ {
                extractor=substr($0, index($0, "=") + 1)
            }
            END { print client; print extractor }
        ' "$env_file")"
        request_newline=$'\n'
        saved_client_request="${saved_requests%%"$request_newline"*}"
        saved_extractor_request=""
        if [[ "$saved_requests" == *"$request_newline"* ]]; then
            saved_extractor_request="${saved_requests#*"$request_newline"}"
        fi
        if [ -n "$restored_client" ] && [ -n "$CLIENT" ] && [ "$saved_client_request" = "$CLIENT" ]; then
            CLIENT_EXPLICIT=1
        fi
        if [ -n "$restored_extractor" ] && [ -n "$EXTRACTOR" ] && [ "$saved_extractor_request" = "$EXTRACTOR" ]; then
            restored_extractor_requested=1
        fi
    fi
    [ -z "$restored_extractor" ] || check_extractor_args
fi
# <<< recorded choices <<<

# ── presentation helpers ───────────────────────────────────────────────────
# Art and color are interactive sugar only: a real TTY, NO_COLOR unset,
# TERM not dumb, and no --no-art. Escapes are generated (\033), never raw
# ESC bytes — the tracked-tree control-byte guard bans those.
art_ok() {
    [ -z "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] && [ -t 1 ] && [ -z "${NO_COLOR:-}" ] && [ "${TERM:-}" != "dumb" ] \
        && [ -z "$NO_ART" ]
}
step() {
    if art_ok; then printf '\033[1;36m==>\033[0m %s\n' "$*"
    else echo "==> $*"; fi
}

# >>> banner >>>
show_banner() {
    art_ok || return 0
    printf '\033[36m'
    cat <<'PL_BANNER'
                        :=-:--:=====             -=:
                   ==: #%##@%-*@@@*#%:                :==
                :*@*:=-#%+**%+*:+#+*%+                   @*:
             :+#*@%#%%=*+++%#%%#+--*%*.                     #+:
            +@%%+#%**#%%#*#@@+***%*+%*                       %@+
         -*@#%*%%@*#*=%@+=**@@*+#@@:%%=                []       @*-
        =%*+#*%#*+@@=+@*:-*@%*+**@%#**@                 |        *%=
        @%-*%##*%:%%--#@#@#%#-*=*%*#%%*          []     |        -%@
      :*#@*#%%@@%=+%*@##%*#===***-+#@*   .--o     |     |    []    #*:
     :%+*****%++*%-#%%%##%#=+=+%*#==@%:           |     |     |     +%:
    =#*%%***+***+*%%%++=-#%@==--@%:-#%@           |     |     |    []*#=
   =%@+%*#%%#@%*#@@%*%%: +%%:-*%%%=+#%@   o--.    |     |     |     | @%=
  .@%###=+#%%@@.+*+*@@%: *@%#+= :+%#%@*           |     |     |     |  %@.
  ##%=%@%%%==%*%+=::=*@#%+=-+#%@@+:+%%%        .---------------.       %##
 .%%*###%@@*==+***%%*..*@@=--.*#%++:#*@ o------|  .---------.  |-----o  %%.
 **%#=:+#@@##*#@*:-#@= *=% :#*.%##:-%@%        |  | # # # # |  |        %**
 %+@%-#%%===**#%*--%@+:*%- .@@=.%#==%%= o------|  | # # # # |  |-----o  @+%
 @%%%#*#%%*#::=#%#*+#%**+=*%@%*@%#-:%@@        |  '---------'  |        %%@
 *%%%*+=:#@%#--%@@%##******=::*@@+:=%@+ o------|  o   o   o  o |-----o  %%*
:@@##==**@@*%*%%#.=%*%%%%*##*######%*@.        '---------------'         @@:
%#%+##%%%%=%=*#%%..:*@%@%%*+*%%%%#%%*%            |     |     |     |    %#%
-%###%***+%#=:#%@#*+*#***%###%*+-:=+%%            |     |     |     |    #%-
 %%%*%=**:*%@@#*=********=**-=%*%+:.%%-           |     |     |     |   %%%
 =%@#%#**#*#@@%#*%%#**###%@%=.=@@%=:%%%   o--[]--.|     |     |    []   @%=
  +%###%#*@%%*+#*#*++*#**#%@##*%%###%@%           |     |     |        #%+
    *%*#*#:#**#****+*@%%%@+:*@%***=*#%.          [] .---|     |      *%*
    =%*=+%%##=**#%+==***@%#-:%%%+=:*%#                  |    []      *%=
     %#***:-**+#%%*%%@%:==-=#@@%#++=@@+                []           *#%
     :*%+*##=@@###+++#%*+#+%@**=%#@-*%@                             %*:
       :#%%%#**#-*#%*+*%**=%%***%#*.+@@                           %#:
         :=###*==+#*#%+**%#*%+=+*+::%@%                         #=:
            +@%==***==****=:+****=:*@*:                      %@+
             .=*%@%*+-==*+*++===++=*%=                      *=.
                   =*@@%%%@@@#+#**%@*                 @*=
                       =====+***+==.              ===

                         P S E U D O L I F E   M C P
PL_BANNER
    printf '\033[0m\n'
}
# <<< banner <<<

# >>> capability-matrix >>>
show_matrix() {
    cat <<'PL_MATRIX'
  Agent           MCP          Briefing        Per-turn  Standing file
  --------------  -----------  --------------  --------  ---------------------
  Claude Code     shim / HTTP  hook or plugin  yes       ~/.claude/CLAUDE.md
  Claude Desktop  shim         none            no        none
  OpenAI Codex    shim / HTTP  hook (see *)    yes       ~/.codex/AGENTS.md
  Antigravity     shim         none            no        none
  Gemini CLI      shim / HTTP  none            no        ~/.gemini/GEMINI.md
  Other agent     stdio/HTTP   none            no        AGENTS.md (your path)

  Every agent also gets, with no files touched: the memory tools, and the
  MCP server `instructions` field - the memory loop delivered by the
  protocol itself.

  * Current Codex runtimes enable hooks by default, including Windows.
    Review and trust new or changed hooks in /hooks before they run.
    Support depends on the runtime and policy, not the selected model.
    Use a standing AGENTS.md block if hooks are disabled or unavailable.
PL_MATRIX
}
# <<< capability-matrix <<<

# >>> generic-snippets >>>
show_generic_snippets() {
    cat <<'PL_SNIPPETS'
  Add pseudolife-memory to your agent's MCP config. Two ready-to-paste
  shapes (pick ONE):

  stdio shim (recommended - per-session identity; needs the native
  pseudolife-mcp client, on PATH or by its full path in "command"):
    { "mcpServers": { "pseudolife-memory": {
        "command": "pseudolife-mcp",
        "env": { "PSEUDOLIFE_WRITER_ID": "mcp-client",
                 "PSEUDOLIFE_MCP_NO_SPAWN": "1" } } } }

  HTTP (no local install; concurrent sessions share one identity):
    { "mcpServers": { "pseudolife-memory": {
        "type": "http", "url": "http://127.0.0.1:8765/mcp" } } }

  Common config homes: Cursor ~/.cursor/mcp.json - Windsurf
  ~/.codeium/windsurf/mcp_config.json - Zed settings.json
  (context_servers) - Copilot CLI / others: see the tool's MCP docs.
PL_SNIPPETS
}
# <<< generic-snippets <<<

# >>> client-only notes >>>
show_client_only_notes() {
    cat <<'PL_CLIENT_ONLY'
  This machine is a client only: the daemon, its bank and its dream
  extractor run on the other host, and nothing here starts, stops or
  upgrades them.
  - Its token revoked or replaced there: a machine paired with invite
    pairs again (pseudolife-mcp invite <name> --replace on the daemon
    host, then connect <url> --read-code here, run as the update command
    below is), which also re-points Codex. Only a client using a token
    from the daemon's environment writes the new token into its
    token file here (the shims and the Claude Code hooks read it on
    every call), and into Codex's own copy in ~/.codex/pseudolife/token.
  - A daemon upgrade there: the daily client update job (offered
    below, on Linux and Windows) moves the shim to the daemon's
    release; without it, run the update command below with
    --clients-only here, so the shim matches the daemon.
  - Open the Console signed in: pseudolife-mcp console (run as the update
    command below is). From this machine it needs the Console's HTTPS
    address (maintainer setup on the daemon host); until then, run it there.
PL_CLIENT_ONLY
}
# <<< client-only notes <<<

# >>> shared bank notes >>>
show_shared_bank_notes() {
    cat <<'PL_SHARED_BANK'
  Other machines will use this bank: two commands here, then the
  installer on each of them.
  1. Put the daemon on the tailnet. It checks first that the daemon
     requires a bearer token, and shows its plan before it changes
     anything:
       pseudolife-mcp expose tailscale
  2. For each machine that will join, make a one-time pairing code:
       pseudolife-mcp invite <machine>
  On that machine, run the installer, answer 2, give it the daemon's URL
  that expose printed, and paste the code where it asks for the token
  (or run pseudolife-mcp pair <url> <code> there). The steps by hand,
  and the other ways to expose the daemon: docs/guide/remote-bank.md.
PL_SHARED_BANK
}
# Step 1 changes this machine's tailnet serve, so it is only offered, at a
# terminal, with no as the default; expose then shows its own plan and asks
# again before it changes anything. A failure is reported, not fatal: the
# install itself is complete.
offer_shared_bank_expose() {
    if [ -n "${INSTALLER_RERUN:-}" ]; then
        echo "Shared-bank exposure unchanged; run pseudolife-mcp expose tailscale to change it."
        return 0
    fi
    bank_can_ask || return 0
    bank_read "Run pseudolife-mcp expose tailscale now? It changes this machine's tailnet serve [y/N]: " ||
        BANK_REPLY=""
    case "$(bank_trimmed "$BANK_REPLY")" in
        y|Y|yes|Yes|YES) ;;
        *) echo "  Not run: run pseudolife-mcp expose tailscale when you are ready."; return 0 ;;
    esac
    ensure_shim
    if [ -z "$SHIM_OK" ] || [ -z "$SHIM_PATH" ]; then
        echo "WARNING: the pseudolife-mcp shim is unavailable (see above), so expose did not run: run pseudolife-mcp expose tailscale once it is installed." >&2
        OPTIONAL_STEPS_OPEN="${OPTIONAL_STEPS_OPEN:-}Other computers cannot reach this bank yet. Run pseudolife-mcp expose tailscale once the client is installed."$'\n'
        return 0
    fi
    expose_rc=0
    "$SHIM_PATH" expose tailscale || expose_rc=$?
    if [ "$expose_rc" -ne 0 ]; then
        echo "WARNING: pseudolife-mcp expose tailscale exited $expose_rc (see its message above). The install itself is complete: run it again once that is fixed." >&2
        OPTIONAL_STEPS_OPEN="${OPTIONAL_STEPS_OPEN:-}Other computers cannot reach this bank yet. Fix what pseudolife-mcp expose tailscale reported above and run it again."$'\n'
    fi
}
# <<< shared bank notes <<<

# >>> maintainer setup offer >>>
# The maintainer's passkeys (signed Console messages and roles) on a daemon
# host: `pseudolife-mcp maintainer setup` does every host step and asks
# before each change; only the passkey itself needs the maintainer. A
# tokenless daemon refuses passkeys, so a tokenless install is not asked.
offer_maintainer_setup() {
    case "${TOKEN_STATE:-}" in minted|present) ;; *) return 0 ;; esac
    ensure_shim
    # A re-run on a host where they are set up asks nothing.
    if [ -n "$SHIM_OK" ] && [ -n "$SHIM_PATH" ] &&
            "$SHIM_PATH" maintainer setup --check >/dev/null 2>&1; then
        echo "Maintainer passkeys: in place."
        return 0
    fi
    if [ -n "${INSTALLER_RERUN:-}" ] || ! bank_can_ask; then
        echo "Maintainer passkeys (sign Console messages and roles): run pseudolife-mcp maintainer setup in a terminal when you want them."
        return 0
    fi
    # One question for the feature and its host changes, default no (it can
    # put the daemon on the tailnet); --yes carries the answer, and setup
    # still asks the passkey check itself.
    bank_read "Set up maintainer passkeys (sign Console messages and roles with Windows Hello, Touch ID, a phone or a security key)? When Tailscale runs, this serves the daemon over HTTPS with tailscale serve (devices on your tailnet can reach it at https://<this machine>:8443), sets its config and restarts it. [y/N]: " ||
        BANK_REPLY=""
    case "$(bank_trimmed "$BANK_REPLY")" in
        y|Y|yes|Yes|YES) ;;
        *) echo "  Not now: run pseudolife-mcp maintainer setup when you want them."; return 0 ;;
    esac
    if [ -z "$SHIM_OK" ] || [ -z "$SHIM_PATH" ]; then
        echo "WARNING: the pseudolife-mcp shim is unavailable (see above), so the passkey setup did not run: run pseudolife-mcp maintainer setup once it is installed." >&2
        OPTIONAL_STEPS_OPEN="${OPTIONAL_STEPS_OPEN:-}The passkeys are not set up. Run pseudolife-mcp maintainer setup in a terminal once the client is installed."$'\n'
        return 0
    fi
    setup_rc=0
    if [ -n "${board_file:-}" ]; then
        PSEUDOLIFE_MCP_TOKEN_FILE="$board_file" "$SHIM_PATH" maintainer setup --yes || setup_rc=$?
    else
        "$SHIM_PATH" maintainer setup --yes || setup_rc=$?
    fi
    if [ "$setup_rc" -ne 0 ]; then
        echo "WARNING: pseudolife-mcp maintainer setup exited $setup_rc (see its message above). The install itself is complete: run it again once that is fixed." >&2
        OPTIONAL_STEPS_OPEN="${OPTIONAL_STEPS_OPEN:-}The passkeys are not set up. Fix what pseudolife-mcp maintainer setup reported above and run it again in a terminal."$'\n'
    fi
}
# <<< maintainer setup offer <<<

# >>> console sign-in >>>
# A daemon host with a bearer token ends the install with the Console open in
# the browser, signed in: `pseudolife-mcp console` asks the daemon for a
# one-time sign-in link with this machine's token and opens it, and the
# browser asks the person to confirm once. Opening a browser changes nothing
# persistent, so nothing is asked; without a terminal one line names the
# command. It runs after the passkey offer, so a link made after that setup
# names the Console's HTTPS address. --unless-signed-in makes it one line and
# no new tab when a browser is signed in already (a passkey setup above, or
# an earlier install). A tokenless daemon needs no sign-in.
open_console_signin() {
    case "${TOKEN_STATE:-}" in minted|present) ;; *) return 0 ;; esac
    ensure_shim
    if ! bank_can_ask; then
        echo "Open the Console signed in: pseudolife-mcp console"
        return 0
    fi
    if [ -z "$SHIM_OK" ] || [ -z "$SHIM_PATH" ]; then
        echo "WARNING: the pseudolife-mcp shim is unavailable (see above), so the Console was not opened: run pseudolife-mcp console once it is installed." >&2
        CONSOLE_SIGNIN_WARNING=1
        return 0
    fi
    console_rc=0
    if [ -n "${board_file:-}" ]; then
        PSEUDOLIFE_MCP_TOKEN_FILE="$board_file" "$SHIM_PATH" console --unless-signed-in || console_rc=$?
    else
        "$SHIM_PATH" console --unless-signed-in || console_rc=$?
    fi
    if [ "$console_rc" -ne 0 ]; then
        echo "WARNING: pseudolife-mcp console exited $console_rc (see its message above). The install itself is complete: run pseudolife-mcp console to open the Console signed in." >&2
        CONSOLE_SIGNIN_WARNING=1
    fi
}
# <<< console sign-in <<<

# Expand aliases, validate, dedupe, and emit the canonical provider order.
normalize_clients() {
    raw="$(printf '%s' "$1" | tr ',' ' ')"
    expanded=""
    for tok in $raw; do
        case "$tok" in
            both) expanded="$expanded claude codex" ;;
            all) expanded="$expanded claude codex gemini" ;;
            claude|claude-desktop|codex|gemini|antigravity|generic) expanded="$expanded $tok" ;;
            *) echo "invalid --client '$tok' (claude|claude-desktop|codex|gemini|antigravity|generic|both|all)" >&2
               exit 2 ;;
        esac
    done
    canon=""
    for tok in claude claude-desktop codex gemini antigravity generic; do
        case " $expanded " in *" $tok "*) canon="$canon $tok" ;; esac
    done
    printf '%s' "${canon# }"
}

show_banner

# >>> bank location >>>
# The installer's first question, for an interactive run that does not name
# the daemon already (--daemon-url, --client-only, or PSEUDOLIFE_MCP_DAEMON_URL
# in the environment): where the memory bank lives. "Another machine" is the
# client-only install, with the daemon's URL asked for here and its token
# after the agents are chosen; "shared" is a local install that ends with the
# steps to expose it. --token-file, --read-token or --pairing-code already
# mean another machine, so with any of them only the URL is asked. The mode block below then
# resolves and checks the answer exactly as it does the flags. Without a
# terminal nothing is asked; end of input at one is no answer (exit 2).
BANK_LOCATION="${RECORDED_BANK_LOCATION:-local}"
show_bank_location_question() {
    cat <<'PL_BANK_LOCATION'

Where does the memory bank live?
  1) On this machine (default)
  2) On another machine that already runs it
  3) On this machine, and other machines will connect to it
PL_BANK_LOCATION
}
bank_can_ask() {  # status 0 when there is a terminal to ask on
    [ -z "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] && [ -t 0 ]
}
native_before_asking() {  # the first question waits for the staged, verified and probed release
    [ -n "${NATIVE_STAGED:-}" ] || native_stage
}
bank_read() {  # $1 = the prompt; sets BANK_REPLY; fails at end of input
    native_before_asking
    printf '%s' "$1"
    BANK_REPLY=""
    IFS= read -r BANK_REPLY || [ -n "$BANK_REPLY" ] || return 1
}
bank_trimmed() {  # $1 = a reply; echoes it without surrounding whitespace or one pair of quotes
    bank_value="$(printf '%s' "$1" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')"
    # A path pasted from a file manager, or a URL copied with its quotes.
    case "$bank_value" in
        \"*\") bank_value="${bank_value#\"}"; bank_value="${bank_value%\"}" ;;
        \'*\') bank_value="${bank_value#\'}"; bank_value="${bank_value%\'}" ;;
    esac
    printf '%s' "$bank_value"
}
choose_bank_location() {
    if [ -n "${RECORDED_BANK_LOCATION:-}" ]; then
        step "Bank location unchanged: $BANK_LOCATION"
        return 0
    fi
    if [ -n "$DAEMON_URL" ] || [ -n "$CLIENT_ONLY" ] || [ -n "${PSEUDOLIFE_MCP_DAEMON_URL:-}" ]; then
        return 0
    fi
    if ! bank_can_ask; then
        echo "Unattended default: bank on this machine (local Docker)."
        return 0
    fi
    if [ -z "$TOKEN_FILE" ] && [ -z "$READ_TOKEN" ] && [ -z "${PAIRING_CODE:-}" ]; then
        native_before_asking
        show_bank_location_question
        while :; do
            if ! bank_read "Choose 1-3 (Enter = 1): "; then
                echo "no answer was given: re-run and answer, or pass --daemon-url <url> to use a daemon on another machine" >&2
                exit 2
            fi
            case "$(bank_trimmed "$BANK_REPLY")" in
                ""|1) return 0 ;;
                2) break ;;
                3)
                    if [ -n "$NO_TOKEN" ]; then
                        echo "--no-token installs a bank without a bearer token, and an unauthenticated bank must never be exposed to other machines (docs/guide/remote-bank.md). Drop --no-token (--no-token=0 clears one an earlier run recorded), or answer 1" >&2
                        exit 2
                    fi
                    BANK_LOCATION=shared; return 0 ;;
                *) echo "  please answer 1, 2 or 3" ;;
            esac
        done
    fi
    BANK_LOCATION=remote
    CLIENT_ONLY=1
    while [ -z "$DAEMON_URL" ]; do
        if ! bank_read "The daemon's URL (for example http://100.64.0.2:8765): "; then
            echo "no daemon URL was given: re-run and answer, or pass --daemon-url <url>" >&2
            exit 2
        fi
        DAEMON_URL="$(bank_trimmed "$BANK_REPLY")"
    done
}
bank_token_name() {  # the new token file's name: one per principal
    # Named for the one client this run wires, as docs/guide/remote-bank.md
    # recommends, else shared.
    case "$CLIENTS" in
        claude) printf '%s' claude-code ;;
        claude-desktop|codex|gemini|antigravity) printf '%s' "$CLIENTS" ;;
        generic) printf '%s' mcp-client ;;
        *) printf '%s' shared ;;
    esac
}
choose_bank_token() {  # the other machine's token file: an existing one, or a new one from a pasted token or a pairing code
    [ "$BANK_LOCATION" = remote ] || return 0
    [ -z "$TOKEN_FILE" ] || return 0
    # A token or pairing code to come always goes to a new file.
    bank_new_file=""
    if [ -n "$READ_TOKEN" ] || [ -n "${PAIRING_CODE:-}" ]; then bank_new_file=1; fi
    if [ -z "$bank_new_file" ] && [ -n "${PSEUDOLIFE_MCP_TOKEN_FILE:-}" ]; then
        step "Token file: $PSEUDOLIFE_MCP_TOKEN_FILE (PSEUDOLIFE_MCP_TOKEN_FILE in the environment)."
        return 0
    fi
    bank_token_name="$(bank_token_name)"
    if [ -z "$bank_new_file" ]; then
        echo ""
        echo "The daemon's bearer token, or a pairing code from pseudolife-mcp invite:"
        echo "  1) Paste it now: it makes a new owner-only token file (default)"
        echo "  2) The token is already in a token file on this machine"
        while :; do
            if ! bank_read "Choose 1-2 (Enter = 1): "; then
                echo "no answer was given: re-run and answer, or pass --token-file <path>" >&2
                exit 2
            fi
            case "$(bank_trimmed "$BANK_REPLY")" in
                ""|1) READ_TOKEN=1; bank_new_file=1; break ;;
                2) break ;;
                *) echo "  please answer 1 or 2" ;;
            esac
        done
    fi
    while [ -z "$TOKEN_FILE" ]; do
        if [ -n "$bank_new_file" ]; then
            bank_prompt="The token file to write (Enter = ~/.pseudolife-mcp/$bank_token_name.token): "
        else
            bank_prompt="The token file: "
        fi
        if ! bank_read "$bank_prompt"; then
            echo "no token file was given: re-run and answer, or pass --token-file <path>" >&2
            exit 2
        fi
        TOKEN_FILE="$(bank_trimmed "$BANK_REPLY")"
        if [ -z "$TOKEN_FILE" ] && [ -n "$bank_new_file" ]; then
            TOKEN_FILE="~/.pseudolife-mcp/$bank_token_name.token"
        fi
        case "$TOKEN_FILE" in
            "~") TOKEN_FILE="$HOME" ;;
            "~/"*) TOKEN_FILE="$HOME/${TOKEN_FILE#"~/"}" ;;
        esac
        # A pasted token or a pairing code only ever goes to a new file.
        if [ -n "$bank_new_file" ] && { [ -e "$TOKEN_FILE" ] || [ -L "$TOKEN_FILE" ]; }; then
            echo "  $TOKEN_FILE exists already: name another file, or re-run and answer 2 to use it"
            TOKEN_FILE=""
        fi
    done
}
# <<< bank location <<<
choose_bank_location

# >>> client-only mode >>>
# A client-only install wires this machine's clients to a daemon that runs
# elsewhere (typically over a tailnet). The URL comes from --daemon-url,
# else from PSEUDOLIFE_MCP_DAEMON_URL in the environment; a host other than
# loopback implies --client-only, since no local daemon answers there.
daemon_url_host() {  # $1 = URL; echoes its host, lowercased, without brackets
    url_authority="${1#*://}"
    url_authority="${url_authority%%/*}"
    url_authority="${url_authority##*@}"
    case "$url_authority" in
        \[*) url_host="${url_authority#\[}"; url_host="${url_host%%]*}" ;;
        *) url_host="${url_authority%%:*}" ;;
    esac
    printf '%s' "$url_host" | tr '[:upper:]' '[:lower:]'
}
is_loopback_url() {  # $1 = URL; status 0 when it names this machine
    # The client's own answer, so the installer and the client never
    # disagree on a form such as 127.0.0.01 or ::ffff:127.0.0.1. Exit 10/11
    # are its answers; anything else falls back to the host rule below.
    loopback_host="$(daemon_url_host "$1")"
    # Before the client is staged (a first install's flags), only a host the
    # rule below could read differently from it stages it: an unusual IP
    # form or a name around localhost. An ordinary name or address is
    # decided here, so a mistyped flag is still refused without a download.
    # Called only from `if` tests in this shell, so a stage here is kept.
    if [ -z "${NATIVE_STAGED:-}" ]; then
        case "$loopback_host" in
            localhost|::1) return 0 ;;
            *localhost*|*:*) native_stage ;;
            *[a-z]*) return 1 ;;
            *) printf '%s' "$loopback_host" |
                grep -Eq '^(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])(\.(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])){3}$' ||
                native_stage ;;
        esac
    fi
    loopback_rc=0
    native_helper is-loopback "$1" 2>/dev/null || loopback_rc=$?
    case "$loopback_rc" in 10) return 0 ;; 11) return 1 ;; esac
    case "$loopback_host" in localhost|::1) return 0 ;; esac
    # 127.0.0.0/8 as Python's ipaddress reads it: no leading zeros, <= 255.
    printf '%s' "$loopback_host" |
        grep -Eq '^127(\.(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])){3}$'
}
CLIENT_ONLY_VIA=""
daemon_url_from_env=""
if [ -z "$DAEMON_URL" ] && [ -n "${PSEUDOLIFE_MCP_DAEMON_URL:-}" ]; then
    DAEMON_URL="$PSEUDOLIFE_MCP_DAEMON_URL"
    daemon_url_from_env=1
fi
DAEMON_URL="${DAEMON_URL%/}"
if [ -n "$DAEMON_URL" ]; then
    # An origin only, as the shim requires (daemon_url._validated_daemon_url):
    # http(s), a host and an optional numeric port; no credentials, path,
    # query, fragment or whitespace. The URL is not echoed: it may hold a
    # password.
    url_authority="${DAEMON_URL#*://}"
    url_port=""
    case "$url_authority" in
        \[*\]:*) url_port="${url_authority##*]:}" ;;
        \[*) ;;
        *:*) url_port="${url_authority#*:}" ;;
    esac
    url_ok=1
    case "$DAEMON_URL" in http://?*|https://?*) ;; *) url_ok="" ;; esac
    case "$url_authority" in *[/?#@[:space:]]*) url_ok="" ;; esac
    case "$url_port" in *[!0-9]*) url_ok="" ;; esac
    [ -n "$(daemon_url_host "$DAEMON_URL")" ] || url_ok=""
    if [ -z "$url_ok" ]; then
        echo "invalid daemon URL: use an http(s) origin without credentials, a path, query, or fragment (http://<host>:<port> or https://<host>)" >&2
        exit 2
    fi
    if [ -z "$CLIENT_ONLY" ] && ! is_loopback_url "$DAEMON_URL"; then
        CLIENT_ONLY=1
        [ -z "$daemon_url_from_env" ] || CLIENT_ONLY_VIA=" (implied by PSEUDOLIFE_MCP_DAEMON_URL in the environment; unset it for a local install)"
    fi
fi
if [ -n "$CLIENT_ONLY" ]; then
    if [ -z "$DAEMON_URL" ]; then
        echo "--client-only needs the daemon's URL: pass --daemon-url http://<host>:8765, or set PSEUDOLIFE_MCP_DAEMON_URL" >&2
        exit 2
    fi
    local_flags=""
    [ -z "$EXTRACTOR" ] || local_flags="$local_flags --extractor"
    [ -z "${EXTRACTOR_URL:-}" ] || local_flags="$local_flags --extractor-url"
    [ -z "$MODEL" ] || local_flags="$local_flags --model"
    [ "$SHIM_PORT" = 0 ] || local_flags="$local_flags --shim-port"
    [ -z "$NO_TOKEN" ] || local_flags="$local_flags --no-token"
    [ -z "${NO_TOKEN_CLEARED:-}" ] || local_flags="$local_flags --no-token=0"
    [ -z "${TEST_LOGIN:-}" ] || local_flags="$local_flags --test-login"
    [ "$TRANSPORT" = shim ] || local_flags="$local_flags --transport http"
    if [ -n "$local_flags" ]; then
        echo "client-only install: the daemon runs elsewhere, so these flags do not apply:$local_flags (a local daemon's settings, or an HTTP registration, which cannot carry the token file)$CLIENT_ONLY_VIA" >&2
        exit 2
    fi
    if [ -n "${PAIRING_CODE:-}" ] && [ -n "$READ_TOKEN" ]; then
        echo "client-only install: --pairing-code and --read-token both say where the token comes from: pass one of them" >&2
        exit 2
    fi
elif [ -n "$TOKEN_FILE" ] || [ -n "$READ_TOKEN" ] || [ -n "${PAIRING_CODE:-}" ]; then
    echo "client-only install: --token-file, --read-token and --pairing-code name a remote daemon's credential, and a local install keeps its token in ops/.env. Add --client-only --daemon-url <url>, or drop them" >&2
    exit 2
fi
# The client update job follows a daemon on another machine; a daemon host
# keeps its own job (pseudolife-mcp update --schedule there).
case "${CLIENT_UPDATE_SCHEDULE:-ask}" in ask|no) ;; *)
    if [ -z "$CLIENT_ONLY" ]; then
        echo "--client-update-schedule ${CLIENT_UPDATE_SCHEDULE} asks for the client update job, which only a client-only install (the daemon runs elsewhere) gets; on the daemon's host, pseudolife-mcp update --schedule HH:MM installs the daemon's own job. Drop it, or add --client-only --daemon-url <url>" >&2
        exit 2
    fi ;;
esac
# <<< client-only mode <<<

# >>> engine flag >>>
# After every client-only inference (--daemon-url, the environment, the
# bank question), so an implied client-only install refuses it too.
case "$ENGINE" in
    ""|rust) ;;
    python) echo "--engine python is retired: the Python daemon gets no more fixes, so this installer runs only the Rust daemon; pseudolife-mcp update moves a host still on Python to it. Drop --engine python. Nothing was changed." >&2; exit 2 ;;
    *) echo "--engine must be rust; nothing was changed." >&2; exit 2 ;;
esac
if [ -n "$ENGINE" ] && [ -n "$CLIENT_ONLY" ]; then
    echo "--engine selects this host's Docker daemon, and a client-only install runs none; drop --engine, or run the installer on the daemon's host. Nothing was changed." >&2
    exit 2
fi
# Rust needs a bearer: --no-token mints none, and neither does --transport
# http unless ops/.env already sets one.
RUST_BEARER=1
if [ -n "$NO_TOKEN" ] || { [ "$TRANSPORT" = http ] && [ -z "${PSEUDOLIFE_MCP_TOKEN:-}${PSEUDOLIFE_MCP_TOKENS:-}" ] \
        && ! { [ -f "$env_file" ] && grep -Eq '^PSEUDOLIFE_MCP_TOKENS?=[^[:space:]]' "$env_file"; }; }; then
    RUST_BEARER=""
fi
if [ "$ENGINE" = rust ] && [ -z "$RUST_BEARER" ]; then
    echo "--engine rust needs the daemon's bearer token: pseudolife-mcp update verifies the Rust daemon with an authenticated read, and this install would mint none (--no-token, or --transport http with no token in ops/.env, given now or recorded in ops/.env by an earlier run). Drop that option, or rerun with --no-token=0 --transport shim, which clears both if an earlier run recorded them. Nothing was changed." >&2
    exit 2
fi
# <<< engine flag <<<
# >>> daemon architecture >>>
# A client-only install needs no server images. Ask the verified client
# for this release before changing the host. Older clients do not know
# this helper action (exit 2) and their releases have only amd64 images.
if [ -z "$CLIENT_ONLY" ]; then
    arch_host="$(uname -s 2>/dev/null) $(uname -m 2>/dev/null)"
    case "$arch_host" in
        "Linux aarch64"|"Linux arm64"|"Darwin arm64")
            [ -n "${NATIVE_STAGED:-}" ] || native_stage
            arch_status=0
            arch_images="$(native_helper engine arm-images --repo "$repo" 2>&1)" || arch_status=$?
            if [ "$arch_status" = 2 ] || [ "$arch_images" = unsupported ]; then
                arch_left="Nothing was changed."
                [ -z "${NATIVE_STAGED:-}" ] || arch_left="Nothing else was changed: the download in $native_dir is kept for a rerun (delete it to free the space)."
                echo "This installer cannot run the daemon on this host: the published daemon and PostgreSQL images are built for Linux x86_64 (amd64) only, and this host is $arch_host. Install the daemon on an x86_64 Linux host, then connect this machine to it with ops/install.sh --client-only --daemon-url http://<daemon-host>:8765 --pairing-code <code> (the code from pseudolife-mcp invite <name> on the daemon's host). $arch_left" >&2
                exit 1
            fi
            if [ "$arch_status" != 0 ] || [ "$arch_images" != ready ]; then
                echo "Cannot verify this release's ARM images. $arch_images" >&2
                exit 1
            fi ;;
    esac
fi
# <<< daemon architecture <<<
# ── 1. provider selection (before preflight, so it checks what you picked) ─
if [ -z "$CLIENT" ]; then
    if { [ -n "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] || [ ! -t 0 ]; }; then
        CLIENT=""
        for detected_client in claude codex gemini; do
            if command -v "$detected_client" >/dev/null 2>&1; then
                CLIENT="${CLIENT:+$CLIENT,}$detected_client"
            fi
        done
        if antigravity_here && [ "$TRANSPORT" = shim ]; then
            CLIENT="${CLIENT:+$CLIENT,}antigravity"
        fi
        CLIENT="${CLIENT:-generic}"
        echo "Unattended default: clients=$CLIENT (installed CLIs; generic when none are found)."
    else
        native_before_asking
        echo ""
        echo "Which coding agents should this install wire up?"
        echo ""
        echo "  1) Claude Code    full parity: MCP + SessionStart briefing + per-turn discipline"
        echo "  2) OpenAI Codex   MCP + session and per-turn hooks (trust review)"
        echo "  3) Gemini CLI     MCP + standing instructions (Gemini CLI has no hook system)"
        echo "  4) Other MCP agent  Cursor / Windsurf / Zed / Copilot CLI / anything else:"
        echo "                      prints ready-to-paste config, offers the standing block"
        echo "  5) Claude Desktop   MCP entry written to claude_desktop_config.json (no hook system)"
        if antigravity_here asked; then antigravity_note=""; else antigravity_note="; not set up here yet: open Antigravity once first"; fi
        echo "  6) Google Antigravity   MCP entry (no hook system$antigravity_note)"
        echo ""
        while [ -z "$CLIENT" ]; do
            printf 'Select one or more - e.g. "1 2" or "1,3" (Enter = 1): '
            read -r selection
            [ -z "$selection" ] && selection=1
            picked=""
            bad=""
            for tok in $(printf '%s' "$selection" | tr ',' ' '); do
                case "$tok" in
                    1) picked="$picked claude" ;;
                    2) picked="$picked codex" ;;
                    3) picked="$picked gemini" ;;
                    4) picked="$picked generic" ;;
                    6) picked="$picked antigravity" ;;
                    5) picked="$picked claude-desktop" ;;
                    *) bad=1 ;;
                esac
            done
            if [ -n "$bad" ] || [ -z "$picked" ]; then
                echo "  please answer with numbers 1-6 (e.g. \"1 3\")"
            else
                CLIENT="$(printf '%s' "$picked" | tr ' ' ',')"
                CLIENT_EXPLICIT=1
            fi
        done
    fi
fi
# Revisit automatic detection on an upgrade, never an explicit client list.
if [ -n "${restored_client:-}" ] && [ -z "$CLIENT_EXPLICIT" ] && antigravity_here && [ "$TRANSPORT" = shim ]; then
    CLIENT="$CLIENT,antigravity"
fi
CLIENTS="$(normalize_clients "$CLIENT")"
CLIENT_LIST="$(printf '%s' "$CLIENTS" | tr ' ' ',')"
REQUESTED_CLIENTS=""
[ -z "${CLIENT_EXPLICIT:-}" ] || REQUESTED_CLIENTS="$CLIENTS"
step "Providers: $CLIENTS"
if [ -z "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] && [ -t 0 ] && [ -t 1 ]; then
    echo ""
    echo "What each agent gets:"
    echo ""
    show_matrix
    echo ""
fi
choose_bank_token

# ── 2. preflight ───────────────────────────────────────────────────────────
# >>> native client late stage >>>
[ -n "${NATIVE_STAGED:-}" ] || native_stage
# <<< native client late stage <<<

# >>> client-only preflight >>>
# Nothing Docker-shaped to check: a client-only install depends on the
# token file and on the remote daemon answering. The token is never read
# into output. With a pairing code (--pairing-code, or one pasted where the
# token is asked for) the token file does not exist yet: the installed
# shim's pair creates it after the shim is installed (the client-only pair
# block), so here it must not exist, and only the daemon is checked.
is_pairing_code() {  # the value on stdin; status 0 when it is a pairing code
    # The client's own rule, asked with the value on stdin, never in an
    # argument list. Exit 10/11 are its answers;
    # anything else falls back to the same rule written here: 12 Crockford
    # base32 characters once case, dashes and surrounding whitespace are
    # ignored, O read as 0, and I and L as 1.
    code_value=""
    IFS= read -r code_value || true
    code_rc=0
    printf '%s\n' "$code_value" | native_helper pairing-code-valid 2>/dev/null || code_rc=$?
    case "$code_rc" in 10) code_value=""; return 0 ;; 11) code_value=""; return 1 ;; esac
    code_value="$(printf '%s' "$code_value" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' -e 's/-//g' |
        tr 'abcdefghijklmnopqrstuvwxyz' 'ABCDEFGHIJKLMNOPQRSTUVWXYZ' | tr 'OIL' '011')"
    case "$code_value" in
        ????????????) case "$code_value" in *[!0123456789ABCDEFGHJKMNPQRSTVWXYZ]*) code_value=""; return 1 ;; esac ;;
        *) code_value=""; return 1 ;;
    esac
    code_value=""
    return 0
}
check_client_token_file() {  # the shim's own check of TOKEN_FILE; exits when it cannot use it
    # On every OS: an owner-only regular file (mode bits on POSIX, the ACL
    # on Windows), no link, one well-formed token.
    token_report=$(native_helper credentials check-token-file --path "$TOKEN_FILE") || true
    case "$token_report" in *'"ready"'*) ;; *)
        token_problem=$(printf '%s' "$token_report" | sed -n 's/.*"recovery": "\([^"]*\)".*/\1/p')
        echo "client-only install: the shim cannot use the token file (${token_problem:-no result}): $TOKEN_FILE. It reads only an owner-only regular file: chmod 600 it on Linux or macOS, or delete it and re-run with --read-token to create it again" >&2
        exit 1 ;;
    esac
}
client_only_preflight() {
    step "Client-only install${CLIENT_ONLY_VIA:-}: this machine's clients will use the daemon at $DAEMON_URL (no Docker, volumes or local daemon here)."
    if [ -z "$TOKEN_FILE" ] && [ -n "${PAIRING_CODE:-}" ]; then
        # The file the paste path offers: nothing asked where the token goes.
        TOKEN_FILE="$HOME/.pseudolife-mcp/$(bank_token_name).token"
    fi
    [ -n "$TOKEN_FILE" ] || TOKEN_FILE="${PSEUDOLIFE_MCP_TOKEN_FILE:-}"
    if [ -z "$TOKEN_FILE" ]; then
        echo "client-only install: pass --pairing-code <code> (from pseudolife-mcp invite <name> on the daemon's host) to pair this machine, or, as the fallback, --token-file <path> (or set PSEUDOLIFE_MCP_TOKEN_FILE) naming the file that holds the remote daemon's bearer token, with --read-token to create it. The installer never mints one for a remote daemon${CLIENT_ONLY_VIA:-}" >&2
        exit 2
    fi
    if [ -n "${PAIRING_CODE:-}" ]; then
        # pair never replaces a file: refused here, before any code is spent.
        if [ -e "$TOKEN_FILE" ] || [ -L "$TOKEN_FILE" ]; then
            echo "client-only install: pairing creates the token file, and it already exists: $TOKEN_FILE. Pass --token-file with a new path, or remove it first" >&2
            exit 1
        fi
    elif [ -n "${READ_TOKEN:-}" ]; then
        if [ -e "$TOKEN_FILE" ] || [ -L "$TOKEN_FILE" ]; then
            echo "client-only install: --read-token creates the token file, and it already exists: $TOKEN_FILE. Drop --read-token to use it, or remove it first" >&2
            exit 1
        fi
        if [ -n "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] && [ -t 0 ]; then
            echo "Unattended --read-token needs redirected stdin; pipe the credential, or use --token-file with an existing file. Nothing changed." >&2
            exit 2
        fi
        # Read unechoed, and handed to the helper on stdin through a shell
        # builtin: the token never reaches an argument list or the output.
        { [ -n "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] || [ ! -t 0 ]; } || printf "Paste the daemon's bearer token, or a pairing code from pseudolife-mcp invite (not shown), then Enter: " >&2
        token_value=""
        IFS= read -rs token_value || true
        { [ -n "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] || [ ! -t 0 ]; } || echo "" >&2
        if printf '%s\n' "$token_value" | is_pairing_code; then
            PAIRING_CODE="$token_value"
            token_value=""
            step "That is a pairing code: the token file $TOKEN_FILE is created by pairing, once the shim is installed."
        else
            NATIVE_HOST_CHANGING=1
            token_report=$(printf '%s\n' "$token_value" |
                native_helper credentials write-token-file --path "$TOKEN_FILE" --daemon-url "$DAEMON_URL") || true
            token_value=""
            case "$token_report" in
                *'"written"'*) step "Wrote the token file $TOKEN_FILE (owner-only; the token is not shown)." ;;
                *)
                    token_problem=$(printf '%s' "$token_report" | sed -n 's/.*"recovery": "\([^"]*\)".*/\1/p')
                    echo "client-only install: could not write the token file (${token_problem:-no result}): $TOKEN_FILE" >&2
                    exit 1 ;;
            esac
        fi
    fi
    if [ -n "${PAIRING_CODE:-}" ]; then
        # Its directory, owner-only when it is new, so the path can be made
        # absolute now and pair can create the file in it.
        if ! (umask 077 && mkdir -p "$(dirname "$TOKEN_FILE")"); then
            echo "client-only install: could not create the token file's directory: $(dirname "$TOKEN_FILE")" >&2
            exit 1
        fi
    else
        # The client validator can report a link even if the target is empty or missing.
        if [ ! -L "$TOKEN_FILE" ] && { [ ! -f "$TOKEN_FILE" ] || [ ! -s "$TOKEN_FILE" ]; }; then
            echo "client-only install: the token file is missing or empty: $TOKEN_FILE. Pair this machine instead: remove it if it is empty, then re-run with --pairing-code <code> from pseudolife-mcp invite <name> on the daemon's host (with --replace for a name that was paired before; that signs out everything else that uses the name, so give an app its own); or, as the fallback, create it with --read-token or write the daemon's token into it owner-only, then re-run" >&2
            exit 1
        fi
        check_client_token_file
    fi
    TOKEN_FILE="$(cd "$(dirname "$TOKEN_FILE")" && pwd)/$(basename "$TOKEN_FILE")"
    if ! command -v curl >/dev/null 2>&1; then
        echo "curl is needed to check the daemon at $DAEMON_URL; install it, then re-run." >&2
        exit 1
    fi
    daemon_health=""
    # A proxy in the environment cannot reach this computer's own loopback.
    curl_direct=""
    if is_loopback_url "$DAEMON_URL"; then curl_direct="*"; fi
    if ! daemon_health="$(curl ${curl_direct:+--noproxy "$curl_direct"} -fsS --max-time 5 "$DAEMON_URL/health" 2>/dev/null)" ||
            ! printf '%s' "$daemon_health" | grep -q '"status"[[:space:]]*:[[:space:]]*"ok"'; then
        echo "client-only install: no healthy daemon answered at $DAEMON_URL/health.${CLIENT_ONLY_VIA:-}" >&2
        echo "  The daemon must be exposed to this machine, for example through the tailnet: check the host and port, that the daemon listens beyond loopback on its host, and that this machine reaches it (curl $DAEMON_URL/health)." >&2
        exit 1
    fi
    if ! is_loopback_url "$DAEMON_URL"; then
        if printf '%s' "$daemon_health" | grep -q '"auth"[[:space:]]*:[[:space:]]*false'; then
            echo "client-only install: the daemon runs without a bearer token (auth: false) at $DAEMON_URL. An unauthenticated bank must never be reached over a network: set PSEUDOLIFE_MCP_TOKEN for the daemon on its host, restart it, and re-run" >&2
            exit 1
        fi
        case "$DAEMON_URL" in http://*)
            echo "WARNING: $DAEMON_URL is plain HTTP: the link itself is unencrypted, so it must be a private network such as a tailnet, or a TLS reverse proxy must front the daemon." >&2 ;;
        esac
    fi
    step "Daemon answered at $DAEMON_URL/health."
    # A raw token against another machine's daemon may be one another machine
    # also holds (docs/guide/remote-bank.md): the update line names pairing at
    # the end of the run, with the installed shim's path. Not for a pairing
    # code, nor on loopback (the daemon's own host, or an SSH tunnel).
    PAIRING_HINT_URL=""
    if [ -z "${PAIRING_CODE:-}" ] && ! is_loopback_url "$DAEMON_URL"; then
        PAIRING_HINT_URL="$DAEMON_URL"
    fi
}
# <<< client-only preflight <<<
step "Preflight..."
if [ -n "$CLIENT_ONLY" ]; then
    client_only_preflight
else
    # Missing client tools are handled at registration, after the host
    # prerequisites. Keep the standalone preflight's CLI checks intact.
    preflight_clients=""
    for selected_client in $CLIENTS; do
        case "$selected_client" in claude|codex|gemini)
            command -v "$selected_client" >/dev/null 2>&1 || continue ;;
        esac
        preflight_clients="${preflight_clients:+$preflight_clients,}$selected_client"
    done
    PSEUDOLIFE_NATIVE_CLI="${NATIVE_STAGED:-}" "$repo/ops/preflight-native.sh" --client "${preflight_clients:-generic}" || {
        echo "Preflight failed — fix the line(s) above and re-run." >&2; exit 1; }
fi

# >>> retired daemon >>>
# The installer no longer starts or moves the retired Python daemon
# (maintainer rulings, 1 December 2026): a host it serves, running or
# stopped, and a bank no daemon runs, are refused here, after preflight and
# before anything on the host changes. pseudolife-mcp update moves a
# running Python daemon to the Rust daemon.
# A bank volume this installer created (stage 4c labels it), with no
# deployment recorded in ops/.env (the record is a successful install's last
# step), belongs to this installer's own install that never finished: a
# rerun finishes it. A recorded one belongs to a finished install, and is
# refused.
installer_made_volume() {  # $1 = volume; status 0 for this installer's unfinished first install
    made_labels="$(docker volume inspect --format '{{json .Labels}}' "$1" 2>/dev/null)" || return 1
    case "$made_labels" in *'"org.pseudolife.created-by":"installer"'*) ;; *) return 1 ;; esac
    ! grep -q '^PSEUDOLIFE_INSTALL_IMAGES_HASH=.' "$env_file" 2>/dev/null
}
retired_left() {  # how a refusal here ends: the verified download stage 2 made is kept, as native_refuse says
    if [ -n "${native_dir:-}" ] && [ -d "$native_dir" ] && [ -n "$(ls -A "$native_dir" 2>/dev/null)" ]; then
        printf 'Nothing else was changed: the download in %s is kept for a rerun (delete it to free the space).' "$native_dir"
    else
        printf 'Nothing was changed.'
    fi
}
retired_python_refusal() {  # a running Python daemon (approved text, 1 December 2026, with the maintainer's 0.26.0 and kept-download additions)
    echo "This host's daemon is the retired Python daemon. Move it to the Rust daemon first with PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update (it backs up the bank, moves it and checks it; on Windows \$env:PSEUDOLIFE_SHIM_ENGINE = 'native' first; a native client older than 0.26.0 runs pseudolife-mcp update --clients-only first), then rerun the installer. $(retired_left)" >&2
}
retired_bank_refusal() {  # $1 = the bank volume
    echo "This host holds a bank (volume $1) but no daemon runs it, and the installer cannot check or move a bank that no daemon runs. Start the daemon that last ran this bank with its own compose file; if it is the retired Python daemon, move it to the Rust daemon with PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update (on Windows \$env:PSEUDOLIFE_SHIM_ENGINE = 'native' first; a native client older than 0.26.0 runs pseudolife-mcp update --clients-only first), then rerun the installer. $(retired_left)" >&2
}
retired_bank_check() {  # a bank volume no daemon runs: refused, unless it is this installer's own unfinished first install
    retired_volumes="$(native_helper volume-names --repo "$repo" --env-file "$env_file")" || exit 1
    retired_bank="$(printf '%s\n' "$retired_volumes" | sed -n '1p')"
    [ -n "$retired_bank" ] || return 0
    if ! retired_listed="$(docker volume ls --format '{{.Name}}')"; then
        echo "Could not list Docker volumes; check docker info and rerun." >&2
        exit 1
    fi
    # A here-string, not a pipe: grep -q leaving early must not fail the list under pipefail.
    if grep -Fxq -- "$retired_bank" <<< "$retired_listed" && ! installer_made_volume "$retired_bank"; then
        retired_bank_refusal "$retired_bank"
        exit 1
    fi
}
retired_has_container() {  # status 0 when the daemon container exists, 1 when docker says there is none
    retired_inspect="$(docker container inspect --format '{{.Name}}' pseudolife-mcp-daemon 2>&1)" && return 0
    # Not any "no such": of a missing socket Docker says "no such file".
    case "$retired_inspect" in *"o such container"*|*"o such object"*) return 1 ;; esac
    echo "Cannot inspect the existing daemon container; check docker info and rerun. Nothing was started." >&2
    exit 1
}
RETIRED_STALE_PYTHON=""
if [ -z "$CLIENT_ONLY" ]; then
    retired_engine="$(native_helper engine detect --repo "$repo")" || exit 1
    case "$retired_engine" in
        python)
            if ! retired_has_container; then
                # Only a Python record is left (docker compose down, or the
                # container removed): no daemon to move. A bank no daemon runs
                # is refused as below; without one this installs as a fresh
                # host does, and the install's engine accept writes the Rust
                # record that supersedes the stale one.
                retired_bank_check
                RETIRED_STALE_PYTHON=1
            else
                # No answer: stopped. A healthy answer (HTTP 2xx and a top-level
                # status ok, which pseudolife-mcp update needs before it moves the
                # daemon): the approved refusal. Any other answer, a 503 included
                # (so no -f): it runs but update cannot move it until it is healthy.
                # -q first: a user's .curlrc (include, say) must not change what
                # the probe reads.
                if ! retired_health="$(curl -q --noproxy '*' -sS --max-time 3 -w '\n%{http_code}' http://127.0.0.1:8765/health 2>/dev/null)"; then
                    echo "This host's daemon is the retired Python daemon and it is not running. Start it with its own compose file (or docker start pseudolife-mcp-daemon), move it to the Rust daemon with PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update (on Windows \$env:PSEUDOLIFE_SHIM_ENGINE = 'native' first; a native client older than 0.26.0 runs pseudolife-mcp update --clients-only first), then rerun the installer. $(retired_left)" >&2
                    exit 1
                fi
                retired_code="${retired_health##*$'\n'}"
                retired_status="$(native_helper json-field status <<< "${retired_health%$'\n'*}" 2>/dev/null)" || retired_status=""
                if [[ ! $retired_code =~ ^2[0-9][0-9]$ ]] || [ "$retired_status" != ok ]; then
                    echo "This host's daemon is the retired Python daemon and it answers /health but does not report itself healthy, so pseudolife-mcp update cannot move it yet. Restore its health (docker logs pseudolife-mcp-daemon shows why), move it to the Rust daemon with PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update (on Windows \$env:PSEUDOLIFE_SHIM_ENGINE = 'native' first; a native client older than 0.26.0 runs pseudolife-mcp update --clients-only first), then rerun the installer. $(retired_left)" >&2
                    exit 1
                fi
                retired_python_refusal
                exit 1
            fi ;;
        none) retired_bank_check ;;
    esac
fi
# <<< retired daemon <<<

# ── 3. extractor choice (explicit, no default) ─────────────────────────────
# A client-only install has none: the remote daemon runs its own extractor.
extractor_requested="${restored_extractor_requested:-}"
if [ -n "$EXTRACTOR" ] && [ -z "${restored_extractor:-}" ]; then extractor_requested=1; fi
if [ -z "$EXTRACTOR" ] && [ -z "$CLIENT_ONLY" ]; then
    if { [ -n "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] || [ ! -t 0 ]; }; then
        if [ -f "${env_file:-}" ] && awk -v b="$ENV_BEGIN" -v e="$ENV_END" '
            { sub(/\r$/, "") }
            $0 == b { inside=1; next } $0 == e { inside=0; next }
            inside && /^PSEUDOLIFE_DREAM_BASE_URL=.+/ { found=1 }
            END { exit !found }' "$env_file"; then
            echo "The original extractor family is not recorded; rerun with --extractor endpoint --extractor-url <url> --model extractor, --extractor claude-only, or --extractor openai-only (use the corresponding -fallback mode if configured), and nothing has been changed." >&2
            exit 2
        fi
        EXTRACTOR=sidecar
        echo "Unattended default: extractor=sidecar (local CPU; no CLI login required)."
    else
        echo ""
        echo "Which dream extractor should consolidate memories?"
        # >>> extractor catalogue: mode menu >>>
        echo "  1) claude-only       — lightest: Claude CLI shim only; no sidecar (6.5 GB lighter; needs logged-in Max-plan CLI; dreams pause when the shim is down)"
        echo "  2) claude-fallback   — Claude CLI shim primary, sidecar auto-fallback (Max-plan CLI plus a 5.6 GB download)"
        echo "  3) sidecar           — bundled local CPU model (no Claude plan needed, works for everyone; 6.5 GB)"
        echo "  4) openai-fallback   — Codex CLI (ChatGPT-plan) shim primary, sidecar auto-fallback (not yet measured on the extraction ladder — see docs/guide/dreaming.md)"
        echo "  5) openai-only       — Codex CLI shim only; no sidecar (not yet measured on the extraction ladder; dreams pause when the shim is down)"
        echo "  6) endpoint          — any OpenAI-compatible server you name (LM Studio, Ollama, vLLM, a hosted API); no sidecar"
        echo "  7) endpoint-fallback — that server primary, sidecar auto-fallback (6.5 GB)"
        while [ -z "$EXTRACTOR" ]; do
            printf "Choose 1-7 (Enter = 3, sidecar): "
            read -r choice
            case "$choice" in
                1) EXTRACTOR=claude-only ;;
                2) EXTRACTOR=claude-fallback ;;
                ""|3) EXTRACTOR=sidecar ;;
                4) EXTRACTOR=openai-fallback ;;
                5) EXTRACTOR=openai-only ;;
                6) EXTRACTOR=endpoint ;;
                7) EXTRACTOR=endpoint-fallback ;;
                *) echo "  please answer 1-7" ;;
            esac
        # <<< extractor catalogue: mode menu <<<
            if [ -n "$EXTRACTOR" ] && [ -n "$choice" ]; then extractor_requested=1; fi
        done
        case "$EXTRACTOR" in endpoint|endpoint-fallback)
            while [ -z "$EXTRACTOR_URL" ]; do
                printf "The server's OpenAI-compatible base URL (e.g. http://127.0.0.1:1234/v1): "
                read -r EXTRACTOR_URL
                EXTRACTOR_URL="${EXTRACTOR_URL%/}"
            done
            while [ -z "$MODEL" ]; do
                printf "The model name that server serves: "
                read -r MODEL
            done ;;
        esac
    fi
    check_extractor_args
fi
[ -n "$CLIENT_ONLY" ] || step "Extractor mode: $EXTRACTOR"
claude_shim_mode=""; codex_shim_mode=""
case "$EXTRACTOR" in claude-only|claude-fallback) claude_shim_mode=1 ;; esac
case "$EXTRACTOR" in openai-only|openai-fallback) codex_shim_mode=1 ;; esac
if [ "$SHIM_PORT" = 0 ]; then
    if [ -n "$codex_shim_mode" ]; then SHIM_PORT=8086; else SHIM_PORT=8082; fi
fi
# A model from the wrong family would silently serve the shim's launch
# default: check_extractor_args (the extractor modes block) refuses it.
# Fail fast on a missing shim CLI: preflight only knows --client, so e.g.
# --extractor openai-fallback --client claude would otherwise sail through
# and die at the autostart stage with the stack already up.
if [ -n "$claude_shim_mode" ] && ! command -v claude >/dev/null 2>&1; then
    echo "claude CLI not found (needed by extractor mode $EXTRACTOR) —" >&2
    echo "  npm install -g @anthropic-ai/claude-code, then log in" >&2
    exit 1
fi
if [ -n "$codex_shim_mode" ] && ! command -v codex >/dev/null 2>&1; then
    echo "codex CLI not found (needed by extractor mode $EXTRACTOR) —" >&2
    echo "  install Codex and run \`codex login\`: https://developers.openai.com/codex/cli/" >&2
    exit 1
fi
# >>> extractor service check >>>
# The CLI modes run a small service on this computer, which the install
# registers with systemd --user at its end. Without that the install ended
# with an extractor that does not run, after several GB of downloads. So it is
# asked for first. A first install of a mode with nothing beside the service
# is refused; where the bundled model takes over, and on a rerun (also after
# docker compose down), the run goes on, because the service can be started by
# hand there.
extractor_service_check() {
    local why="" login left="Nothing was changed."
    if ! command -v systemctl >/dev/null 2>&1; then why="this computer has no systemctl"
    elif ! systemctl --user show-environment >/dev/null 2>&1; then why="systemctl --user does not answer in this login"; fi
    [ -n "$why" ] || return 0
    login="On a computer with systemd, log in as this user directly (not with su or sudo), or run sudo loginctl enable-linger $(id -un) and then export XDG_RUNTIME_DIR=/run/user/$(id -u); in WSL, turn systemd on in /etc/wsl.conf and restart WSL with wsl --shutdown first."
    case "$EXTRACTOR" in
        *-only)
            if [ -z "${INSTALLER_RERUN:-}${restored_extractor:-}" ] && ! docker container inspect pseudolife-mcp-daemon >/dev/null 2>&1; then
                [ -z "${NATIVE_STAGED:-}" ] || left="Nothing else was changed: the download in $native_dir is kept for a rerun (delete it to free the space)."
                echo "Extractor mode $EXTRACTOR runs a small service of this user's, and $why, so dreams could not run after this install. $login Then rerun, or rerun with a mode that does not depend on it: --extractor sidecar, --extractor endpoint --extractor-url <url> --model <name>, or --extractor ${EXTRACTOR%-only}-fallback, which needs several GB more on the disk and where the bundled model dreams until you start the service by hand with the command that run prints. $left" >&2
                exit 2
            fi ;;
    esac
    echo "WARNING: extractor mode $EXTRACTOR runs a small service of this user's, and $why, so it cannot be registered here. Where you start it by hand, go on doing so. Otherwise: $login" >&2
}
# The service reads Claude Code's login from this user's own folder. A token or
# CLAUDE_CONFIG_DIR of this shell does not reach it; the settings file does.
claude_login_check() {
    [ ! -s "$HOME/.claude/.credentials.json" ] || return 0
    ! grep -qsE '"(apiKeyHelper|ANTHROPIC_API_KEY|ANTHROPIC_AUTH_TOKEN|CLAUDE_CODE_OAUTH_TOKEN|CLAUDE_CODE_USE_[A-Z]+)"' "$HOME/.claude/settings.json" || return 0
    echo "WARNING: Claude Code does not look signed in for the extractor's service, and extractor mode $EXTRACTOR asks it for every dream. Run claude once and sign in, and if this run has ended by then, rerun the installer. Notes are kept meanwhile. A login that is only in this shell's environment, or under CLAUDE_CONFIG_DIR, does not reach the service." >&2
}
if [ "$(uname -s 2>/dev/null)" = Linux ]; then
    if [ -n "$claude_shim_mode$codex_shim_mode" ]; then extractor_service_check; fi
    if [ -n "$claude_shim_mode" ]; then claude_login_check; fi
fi
# <<< extractor service check <<<
# >>> endpoint preflight >>>
# An endpoint mode's server must answer before the stack is configured to
# depend on it. Any HTTP answer from <url>/models counts: a server may list
# no models, and a key it wants (PSEUDOLIFE_DREAM_API_KEY) is never taken on
# the command line, so a 401 is a warning, not a refusal.
endpoint_preflight() {
    command -v curl >/dev/null 2>&1 || {
        echo "curl is needed to check the extractor endpoint; install it, then re-run." >&2
        exit 1; }
    # A server on this computer is asked as the daemon asks it: without the
    # proxy that the environment names, which cannot reach it.
    curl_direct=""
    if is_loopback_url "$EXTRACTOR_URL" || [ "$(daemon_url_host "$EXTRACTOR_URL")" = host.docker.internal ]; then
        curl_direct="*"
    fi
    endpoint_code="$(curl ${curl_direct:+--noproxy "$curl_direct"} -sS -o /dev/null -w '%{http_code}' --max-time 10 "$EXTRACTOR_URL/models" 2>/dev/null)" || true
    case "$endpoint_code" in
        2??) step "Extractor endpoint answered at $EXTRACTOR_URL/models." ;;
        401|403)
            ENDPOINT_WANTS_KEY=1
            echo "WARNING: $EXTRACTOR_URL/models answered HTTP $endpoint_code: the server wants a key. Set PSEUDOLIFE_DREAM_API_KEY in ops/.env (outside the installer's managed block) before the first dream." >&2 ;;
        [1-5]??)
            echo "WARNING: $EXTRACTOR_URL/models answered HTTP $endpoint_code. The server is reachable; if dreams fail, check that the URL is its OpenAI-compatible base (usually ending in /v1)." >&2 ;;
        *)
            echo "The extractor endpoint did not answer at $EXTRACTOR_URL/models. Start the server, or correct the URL (its OpenAI-compatible base, usually ending in /v1), then re-run." >&2
            exit 1 ;;
    esac
}
# <<< endpoint preflight <<<
case "$EXTRACTOR" in endpoint|endpoint-fallback) endpoint_preflight ;; esac
# >>> memory check >>>
# Docker's memory, read before anything is pulled or started (#1860). The
# reference points were measured on fresh Linux x64 guests (2 CPUs, no swap,
# release v0.24.0, the Rust daemon image), each watched for ten minutes after
# the installer exited 0, in November 2026: with the bundled sidecar
# extractor a 4 GiB guest crash-looped (the kernel killed the daemon and
# llama-server 26 times each) and a 10 GiB guest held; with no sidecar the
# daemon alone held on 4 GiB. Sizes in between were not measured, so they
# get a note, not a refusal. Only the case #1860 reproduced is refused: the
# default sidecar this run picked by itself. A sidecar mode chosen by flag,
# menu answer or an earlier run gets a warning, because a host with swap or
# a lighter sidecar model (docs/guide/dreaming.md) was not measured, and a
# repair rerun must not be blocked. The reading is rounded to the nearest
# GiB, on the assumption (not measured: the Linux dev box, a container,
# reports its exact limit) that a VM guest reports a little under its
# nominal size. An unreadable reading checks nothing.
MEMORY_SIDECAR_FAILED_GIB=4
MEMORY_SIDECAR_HELD_GIB=10
MEMORY_DAEMON_HELD_GIB=4
docker_memory_gib() {  # Docker's total memory, rounded to GiB; nothing when unreadable
    local bytes
    bytes="$(docker info --format '{{.MemTotal}}' 2>/dev/null | tr -d '[:space:]')" || bytes=""
    case "$bytes" in ""|*[!0-9]*) return 0 ;; esac
    [ "${#bytes}" -le 18 ] || return 0
    [ "$bytes" -gt 0 ] || return 0
    echo $(( (bytes + 536870912) / 1073741824 ))
}
if [ -z "${CLIENT_ONLY:-}" ]; then
    memory_gib="$(docker_memory_gib)"
    if [ -n "$memory_gib" ]; then
        if ! extractor_disables_sidecar; then
            if [ "$memory_gib" -le "$MEMORY_SIDECAR_FAILED_GIB" ] && [ -z "${extractor_requested:-}${restored_extractor:-}" ]; then
                memory_left="Nothing was changed."
                [ -z "${NATIVE_STAGED:-}" ] || memory_left="Nothing else was changed: the download in $native_dir is kept for a rerun (delete it to free the space)."
                echo "Docker on this host has about $memory_gib GiB of memory, too little for the default extractor mode, sidecar, which runs the bundled sidecar model beside the daemon: that stack crash-looped on a 4 GiB host and held on a 10 GiB one. Rerun with a mode that runs no sidecar (the daemon alone held on 4 GiB): --extractor claude-only, --extractor openai-only, or --extractor endpoint --extractor-url <url> --model <name>; or give Docker more memory; or, if this host can carry it (swap, or a lighter sidecar model as docs/guide/dreaming.md describes), rerun with --extractor sidecar to install it anyway. $memory_left" >&2
                exit 2
            elif [ "$memory_gib" -le "$MEMORY_SIDECAR_FAILED_GIB" ]; then
                echo "Warning: Docker on this host has about $memory_gib GiB of memory. Extractor mode $EXTRACTOR runs the bundled sidecar model beside the daemon, and with the default model that stack crash-looped on a 4 GiB host and held on a 10 GiB one. Going on, because this mode was chosen; if the daemon keeps restarting, rerun with --extractor claude-only, openai-only or endpoint, which run no sidecar." >&2
            elif [ "$memory_gib" -lt "$MEMORY_SIDECAR_HELD_GIB" ]; then
                echo "Note: Docker on this host has about $memory_gib GiB of memory. Extractor mode $EXTRACTOR runs the bundled sidecar model, which held on a 10 GiB host and crash-looped on a 4 GiB one; sizes in between are not measured. If the daemon keeps restarting, rerun with --extractor claude-only, openai-only or endpoint, which run no sidecar."
            fi
        elif [ "$memory_gib" -lt "$MEMORY_DAEMON_HELD_GIB" ]; then
            echo "Note: Docker on this host has about $memory_gib GiB of memory. The daemon alone held on a 4 GiB host; smaller hosts are not measured."
        fi
    fi
fi
# <<< memory check <<<
# >>> disk check >>>
# The disk Docker needs at the peak of an install, checked before anything is
# pulled or built (issue #2732). The numbers were measured on a clean Ubuntu
# 24.04 system in December 2026 and rounded up; docs/guide/install-and-move.md
# has them. Refused is only what is known not to fit: a first install, or a
# switch to the local extractor. Where part of it may be here already, or the
# user's own override changes the extractor, the need is said and the install
# goes on.
DISK_DAEMON_GB=6
DISK_SIDECAR_GB=7
# What every install asks for: later steps refuse below 8 GiB.
DISK_LEAST_GB=9
docker_data_folder() {  # where this host's Docker keeps images; nothing when that is not here
    local name system root rest images address
    IFS='|' read -r name system root rest <<< "$disk_about"
    # Docker Desktop keeps its data on a virtual disk of its own, and a remote
    # Docker on another machine, whose name it then gives.
    [ "$name" = "$(uname -n)" ] || return 0
    case "$system" in *"Docker Desktop"*) return 0 ;; esac
    [ -d "$root" ] || return 0
    images="$root"
    # Docker 29 and newer leave the images to containerd: one that Docker runs
    # itself, under its root folder, or the system's, which says where. One
    # started with options of its own may use another folder.
    case "$rest" in *io.containerd.snapshotter*)
        address="$(docker info --format '{{.Containerd.Address}}' 2>/dev/null)" || return 0
        case "$address" in
            */run/docker/containerd/containerd.sock) ;;
            */run/containerd/containerd.sock)
                case "$(ps -o args= -C containerd 2>/dev/null)" in ""|*" "*) return 0 ;; esac
                images="$(containerd config dump 2>/dev/null | sed -n "s/^root = [\"']\(.*\)[\"']\$/\1/p")" || return 0 ;;
            *) return 0 ;;
        esac ;;
    esac
    [ -n "$images" ] && [ -d "$images" ] || return 0
    # The models go into a volume under Docker's root folder. With images and
    # volumes on two disks, neither reading speaks for the whole.
    [ "$(df -Pk "$images" 2>/dev/null | awk 'NR == 2 { print $1, $2 }')" = "$(df -Pk "$root" 2>/dev/null | awk 'NR == 2 { print $1, $2 }')" ] || return 0
    printf '%s\n' "$images"
}
if [ -z "${CLIENT_ONLY:-}" ]; then
    disk_need=0
    disk_partly=""     # part of the need may be met already
    disk_model=""      # the local extractor's model is still to be downloaded
    disk_about="$(docker info --format '{{.Name}}|{{.OperatingSystem}}|{{.DockerRootDir}}|{{.DriverStatus}}' 2>/dev/null)" || disk_about=""
    if ! docker container inspect pseudolife-mcp-daemon >/dev/null 2>&1; then
        disk_need=$DISK_DAEMON_GB
        # An install that broke off, or a stack taken down.
        if docker volume inspect pseudolife-mcp_pseudolife_rust_models >/dev/null 2>&1; then disk_partly=1; fi
    fi
    if ! extractor_disables_sidecar; then
        if [ -f "$override_file" ] && grep -q pseudolife-extractor "$override_file"; then
            case "$(head -1 "$override_file")" in
                "# pseudolife-mcp install: managed override "*) ;;
                *) disk_partly=1 ;;
            esac
        fi
        # The model is in its volume, or in an older release's image: stage 7
        # copies it from there, and looks at the disk itself first.
        if ! docker volume inspect pseudolife-mcp_pseudolife_extractor_model >/dev/null 2>&1 &&
            ! docker image inspect pseudolife-extractor:gemma4-e4b >/dev/null 2>&1; then
            disk_model=1
            disk_need=$((disk_need + DISK_SIDECAR_GB))
        fi
    fi
    if [ "$disk_need" -gt 0 ]; then
        disk_folder="$(docker_data_folder)"
        disk_free=""
        [ -z "$disk_folder" ] || disk_free="$(df -Pk "$disk_folder" 2>/dev/null | awk 'NR == 2 { printf "%d", $4 * 1024 / 1000000000 }')" || disk_free=""
        case "$disk_free" in *[!0-9]*) disk_free="" ;; esac
        disk_ask=$disk_need
        [ "$disk_ask" -ge "$DISK_LEAST_GB" ] || disk_ask=$DISK_LEAST_GB
        if [ -z "$disk_free" ]; then
            step "Extractor mode $EXTRACTOR needs about $disk_ask GB of free disk in Docker's storage, which cannot be measured from here."
        elif [ "$disk_free" -ge "$disk_need" ]; then
            :
        elif [ -n "$disk_partly" ]; then
            step "Extractor mode $EXTRACTOR can need up to $disk_ask GB of free disk while it installs, and $disk_free GB are free in $disk_folder, where Docker keeps its data. Part of that may be here already, so the install goes on."
        else
            disk_left="Nothing was changed."
            [ -z "${NATIVE_STAGED:-}" ] || disk_left="Nothing else was changed: the download in $native_dir is kept for a rerun (delete it to free the space)."
            disk_less=""
            [ -z "$disk_model" ] || disk_less=", or rerun with a mode that runs no local model, which takes $DISK_LEAST_GB GB of free disk: --extractor claude-only, --extractor openai-only, or --extractor endpoint --extractor-url <url> --model <name>"
            echo "Extractor mode $EXTRACTOR needs about $disk_ask GB of free disk while it installs, and $disk_free GB are free in $disk_folder, where Docker keeps its data. Free up space there$disk_less. $disk_left" >&2
            exit 2
        fi
    fi
fi
# <<< disk check <<<

# ── 3b. dreamer model choice (Claude-shim modes only) ──────────────────────
# Opus is the recommended family per the 2026-08-02 same-harness comparison
# (evals/results/dreamer-choice-verdict.json, run on claude-opus-5); Opus 5.5
# was the default from 2026-09-29, when it cleared the paired extraction-ladder
# gate with no regression against claude-opus-5
# (evals/results/ladder-opus55-paired-verdict-threshold.json), until
# 2026-12-23. Opus 5.6, run at high effort, is the default since then by the
# maintainer's decision, its ladder run pending. The shim honours per-request
# claude-* names, so this is only the launch default — switchable later from
# the Console's Extractor panel without a reinstall.
if [ -n "$claude_shim_mode" ] && [ -z "$MODEL" ]; then
    if [ -z "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] && [ -t 0 ]; then
        echo ""
        echo "Which Claude model should extract memories (the 'dreamer')?"
        # >>> extractor catalogue: claude menu >>>
        echo "  1) claude-opus-5-6   — the default since 23 December 2026, run at high effort (not yet measured on the extraction ladder)"
        echo "  2) claude-opus-5-5   — the previous default: clears the extraction-ladder gate with no regression against claude-opus-5 (measured 2026-09-28); the 2026-08-02 judged comparison that chose Opus over Sonnet (best measured extraction quality) ran on claude-opus-5"
        echo "  3) claude-opus-5     — an earlier default: the 2026-08-02 judged comparison chose Opus over Sonnet (best measured extraction quality) on it"
        echo "  4) claude-sonnet-5-5 — the previous Sonnet"
        echo "  5) claude-sonnet-5   — an earlier Sonnet"
        echo "  6) claude-haiku-5-5  — fastest / lightest on plan usage"
        echo "  7) claude-haiku-4-5  — the earlier Haiku"
        echo "  8) claude-fable-5-1  — the previous Fable"
        echo "  9) claude-fable-5    — an earlier Fable"
        echo "  10) claude-sonnet-5-6 — balanced (extraction quality unmeasured)"
        echo "  11) claude-fable-5-2  — most capable tier (extraction quality unmeasured)"
        while [ -z "$MODEL" ]; do
            printf "Choose 1-11 (Enter = 1): "
            read -r choice
            case "$choice" in
                ""|1) MODEL=claude-opus-5-6 ;;
                2) MODEL=claude-opus-5-5 ;;
                3) MODEL=claude-opus-5 ;;
                4) MODEL=claude-sonnet-5-5 ;;
                5) MODEL=claude-sonnet-5 ;;
                6) MODEL=claude-haiku-5-5 ;;
                7) MODEL=claude-haiku-4-5 ;;
                8) MODEL=claude-fable-5-1 ;;
                9) MODEL=claude-fable-5 ;;
                10) MODEL=claude-sonnet-5-6 ;;
                11) MODEL=claude-fable-5-2 ;;
                *) echo "  please answer 1-11" ;;
            esac
        done
    else
        MODEL=claude-opus-5-6
        # <<< extractor catalogue: claude menu <<<
    fi
    step "Dreamer model: $MODEL${INSTALLER_UNATTENDED:+ (unattended default)}"
fi
# GPT menu: no 'recommended' — extraction quality is unmeasured for all of
# them; GPT-6.1 Terra is the default since 2026-12-23, when OpenAI retired
# GPT-5.6 Terra from Codex and named it the successor. The GPT-6 ids were
# accepted by the Codex CLI on 2026-09-29; no ladder run has measured them.
if [ -n "$codex_shim_mode" ] && [ -z "$MODEL" ]; then
    if [ -z "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] && [ -t 0 ]; then
        echo ""
        echo "Which GPT model should extract memories (the 'dreamer')?"
        # >>> extractor catalogue: openai menu >>>
        echo "  1) gpt-6.1-terra — GPT-6.1 fast and efficient, the default since 23 December 2026 (not yet measured on the extraction ladder)"
        echo "  2) gpt-5.6-luna  — GPT-5.6 fastest / lightest on plan usage (unmeasured)"
        echo "  3) gpt-6-sol     — GPT-6 for everyday work (unmeasured)"
        echo "  4) gpt-6-luna    — GPT-6 fastest / lightest (unmeasured)"
        echo "  5) gpt-6.1-sol   — GPT-6.1 for everyday work (unmeasured)"
        echo "  6) gpt-6.2-sol   — GPT-6.2 for everyday work (unmeasured)"
        echo "  7) gpt-6.3-astra — GPT-6.3 most capable tier (unmeasured)"
        while [ -z "$MODEL" ]; do
            printf "Choose 1/2/3/4/5/6/7 (Enter = 1): "
            read -r choice
            case "$choice" in
                ""|1) MODEL=gpt-6.1-terra ;;
                2) MODEL=gpt-5.6-luna ;;
                3) MODEL=gpt-6-sol ;;
                4) MODEL=gpt-6-luna ;;
                5) MODEL=gpt-6.1-sol ;;
                6) MODEL=gpt-6.2-sol ;;
                7) MODEL=gpt-6.3-astra ;;
                *) echo "  please answer 1, 2, 3, 4, 5, 6 or 7" ;;
            esac
        done
    else
        MODEL=gpt-6.1-terra
        # <<< extractor catalogue: openai menu <<<
    fi
    step "Dreamer model: $MODEL${INSTALLER_UNATTENDED:+ (unattended default)}"
fi

# ── 3c. ops/.env line endings ──────────────────────────────────────────────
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
[ -n "$CLIENT_ONLY" ] || normalize_env_line_endings "$env_file"
# <<< env line endings <<<
[ -z "${env_backup:-}" ] || NATIVE_HOST_CHANGING=1  # the rewrite above changed ops/.env

# ── 4. volumes (respect names overridden in an existing ops/.env) ─────────
resolve_installer_volumes() {
    native_helper volume-names --repo "$repo" --env-file "$env_file"
}
# >>> volumes >>>
# A trailing CR is dropped here too: a reader placed before stage 3c, or a
# file rewritten by hand, still yields clean names.
get_env() { [ -f "$env_file" ] && sed -n "s/^$1=//p" "$env_file" | tail -1 | tr -d '\r' || true; }
if [ -z "$CLIENT_ONLY" ]; then
    resolved_volumes="$(resolve_installer_volumes)" || exit 1
    bank_vol="$(printf '%s\n' "$resolved_volumes" | sed -n '1p')"
    state_vol="$(printf '%s\n' "$resolved_volumes" | sed -n '2p')"
    existing_volumes="$(docker volume ls --format '{{.Name}}')"
    volumes_changed=""
    BANK_EXISTED=""
    if printf '%s\n' "$existing_volumes" | grep -Fxq -- "$bank_vol"; then BANK_EXISTED=1; fi
fi
# <<< volumes <<<

# ── 4b. daemon engine ──────────────────────────────────────────────────────
# >>> daemon engine >>>
# The bearer stage 5b will have: one already set, or one it mints for the
# shim transport. Rust is verified with an authenticated read.
rust_token_expected() {
    [ -n "$RUST_BEARER" ] || return 1
    [ -n "${PSEUDOLIFE_MCP_TOKEN:-}${PSEUDOLIFE_MCP_TOKENS:-}" ] && return 0
    [ -n "$(get_env PSEUDOLIFE_MCP_TOKEN)$(get_env PSEUDOLIFE_MCP_TOKENS)" ] && return 0
    [ "$TRANSPORT" = shim ]
}
# The Python daemon is retired (maintainer, 27 November 2026): an install
# runs Rust. A host still on Python, and a bank no daemon runs, are refused
# (the retired daemon block, and here again); pseudolife-mcp update moves
# them, checking the bank's schema and counters first. Without a bearer to
# come the install refuses.
# Rust pulls the release's image and provisions its models into their own
# volume here, before any container starts, so a refusal starts nothing.
engine_helper() { native_helper engine "$@"; }
INSTALLED_ENGINE=""
COMPOSE_ENGINE=""
engine_files=()
if [ -z "$CLIENT_ONLY" ]; then
    INSTALLED_ENGINE="$(engine_helper detect --repo "$repo")" || exit 1
    # A stale Python record with no container (the retired daemon block) is a
    # host with no daemon.
    if [ "$INSTALLED_ENGINE" = python ] && [ -n "$RETIRED_STALE_PYTHON" ]; then INSTALLED_ENGINE=none; fi
    case "$INSTALLED_ENGINE" in
        none)
            # An existing bank reaches Rust only through update, which checks
            # its schema and counters first, and that needs its daemon running.
            if [ -n "${BANK_EXISTED:-}" ] && ! installer_made_volume "$bank_vol"; then retired_bank_refusal "$bank_vol"; exit 1; fi
            COMPOSE_ENGINE=rust ;;
        # This checkout's own unfinished Rust install: redo it.
        rust-unaccepted) COMPOSE_ENGINE=rust ;;
        # A host still on the retired Python daemon: refused, as above.
        python) retired_python_refusal; exit 1 ;;
        *) COMPOSE_ENGINE="$INSTALLED_ENGINE" ;;
    esac
    # Before anything is pulled: Rust with no bearer to come refuses here.
    if [ "$COMPOSE_ENGINE" = rust ] && ! rust_token_expected; then
        # Another release's unfinished Rust container is refused by prepare
        # whatever the token, so its refusal comes first: no fix below passes it.
        # A client without the step (a usage error, exit 2) leaves it to prepare.
        if [ "$INSTALLED_ENGINE" = rust-unaccepted ]; then
            engine_helper foreign --repo "$repo" || { [ $? = 2 ] || exit 1; }
        fi
        echo "The Rust daemon needs its bearer token, and this install cannot mint one (--no-token, or --transport http with no token, given now or recorded in ops/.env by an earlier run): rerun with --no-token=0 --transport shim, or set PSEUDOLIFE_MCP_TOKEN in ops/.env and rerun with --no-token=0. Nothing was pulled or started." >&2
        exit 2
    fi
    # An unavailable Rust image or models refuse here with the helper's own
    # cause and fix; nothing falls back to Python. By then the image, the model
    # volume or a part of the models can be there.
    NATIVE_MAY_HAVE_CHANGED=1
    engine_out="$(engine_helper prepare --repo "$repo" --engine "$COMPOSE_ENGINE")" || exit 1
    while IFS= read -r engine_file; do
        [ -z "$engine_file" ] || engine_files+=("$engine_file")
    done <<< "$engine_out"
    # A Rust engine always comes with its overlay; without one the base file
    # would start the retired Python image, so the install stops instead.
    if [ "$COMPOSE_ENGINE" = rust ] && [ ${#engine_files[@]} -eq 0 ]; then
        echo "The native client's engine step prepared no Rust daemon overlay, so this install would start the retired Python daemon; rerun the installer (it refreshes the native client). Nothing was started." >&2
        exit 1
    fi
    if [ "$INSTALLED_ENGINE" = none ] || [ "$INSTALLED_ENGINE" = rust-unaccepted ]; then step "Daemon engine: ${COMPOSE_ENGINE%-checkout}"
    else step "Daemon engine unchanged: ${COMPOSE_ENGINE%-checkout}"; fi
fi
# <<< daemon engine <<<

# ── 4c. create volumes (after every refusal above) ───────────────────────
# >>> create volumes >>>
if [ -z "$CLIENT_ONLY" ]; then
    for volume in "$bank_vol" "$state_vol"; do
        if ! printf '%s\n' "$existing_volumes" | grep -Fxq -- "$volume"; then
            NATIVE_HOST_CHANGING=1
            # Noted first, so that a new bank gets its daily backup also when
            # this run stops half-way and the next one finds the volume.
            if [ "$volume" = "$bank_vol" ]; then native_helper backup-job new-bank || true; fi
            docker volume create --label org.pseudolife.created-by=installer "$volume" >/dev/null
            volumes_changed=1
        fi
    done
    if [ -n "$volumes_changed" ]; then step "Volumes ready: $bank_vol, $state_vol"
    else step "Volumes unchanged: $bank_vol, $state_vol"; fi
fi
# <<< create volumes <<<

# ── 5. managed env block ───────────────────────────────────────────────────
# >>> extractor env >>>
# What the managed block of ops/.env says about the extractor. The daemon
# runs in Docker, where this host is host.docker.internal (extra_hosts in
# ops/docker-compose.yml), so a server named on loopback is written that way.
extractor_container_url() {  # $1 = URL; echoes it as written for the daemon container
    url_scheme="${1%%://*}"
    url_rest="${1#*://}"
    url_authority="${url_rest%%/*}"
    url_path="${url_rest#"$url_authority"}"
    case "$url_authority" in
        \[*) url_host="${url_authority%%]*}]" ;;
        *) url_host="${url_authority%%:*}" ;;
    esac
    url_port="${url_authority#"$url_host"}"
    case "$url_host" in localhost|\[::1\]|127.*) url_host=host.docker.internal ;; esac
    printf '%s://%s%s%s\n' "$url_scheme" "$url_host" "$url_port" "$url_path"
}
extractor_env_lines() {
    case "$EXTRACTOR" in
        sidecar)
            echo "# extractor: sidecar (stock defaults — nothing to set)" ;;
        claude-fallback|openai-fallback)
            echo "PSEUDOLIFE_DREAM_BASE_URL=http://host.docker.internal:$SHIM_PORT/v1"
            echo "PSEUDOLIFE_DREAM_MODEL=extractor"
            echo "PSEUDOLIFE_DREAM_FALLBACK_BASE_URL=http://pseudolife-extractor:8081/v1"
            echo "PSEUDOLIFE_DREAM_FALLBACK_MODEL=extractor"
            echo "PSEUDOLIFE_DREAM_EXTRACTOR_MODE=auto" ;;
        claude-only|openai-only)
            echo "PSEUDOLIFE_DREAM_BASE_URL=http://host.docker.internal:$SHIM_PORT/v1"
            echo "PSEUDOLIFE_DREAM_MODEL=extractor"
            # `primary` (not `auto`): states the single-extractor intent and
            # keeps the auto-without-fallback startup warning silent.
            echo "PSEUDOLIFE_DREAM_EXTRACTOR_MODE=primary" ;;
        endpoint|endpoint-fallback)
            echo "PSEUDOLIFE_DREAM_BASE_URL=$(extractor_container_url "$EXTRACTOR_URL")"
            echo "PSEUDOLIFE_DREAM_MODEL=$MODEL"
            if [ "$EXTRACTOR" = endpoint-fallback ]; then
                echo "PSEUDOLIFE_DREAM_FALLBACK_BASE_URL=http://pseudolife-extractor:8081/v1"
                echo "PSEUDOLIFE_DREAM_FALLBACK_MODEL=extractor"
                echo "PSEUDOLIFE_DREAM_EXTRACTOR_MODE=auto"
            else
                echo "PSEUDOLIFE_DREAM_EXTRACTOR_MODE=primary"
            fi ;;
    esac
}
# <<< extractor env <<<
# Daemon-side writer default: a single first-class provider gets its own id;
# any multi-provider or generic install falls back to the neutral id — the
# per-provider ids then ride each MCP registration's env instead (stage 10).
case "$CLIENTS" in
    claude) WRITER_ID=claude-code ;;
    claude-desktop) WRITER_ID=claude-desktop ;;
    codex)  WRITER_ID=codex ;;
    gemini) WRITER_ID=gemini ;;
    antigravity) WRITER_ID=antigravity ;;
    *)      WRITER_ID=mcp-client ;;
esac
# >>> managed configuration >>>
if [ -z "$CLIENT_ONLY" ]; then
    managed_block="$({
        echo "$ENV_BEGIN"
        extractor_env_lines
        echo "PSEUDOLIFE_WRITER_ID=$WRITER_ID"
        echo "PSEUDOLIFE_INSTALL_EXTRACTOR=$EXTRACTOR"
        echo "PSEUDOLIFE_INSTALL_MODEL=$MODEL"
        echo "PSEUDOLIFE_INSTALL_EXTRACTOR_URL=$EXTRACTOR_URL"
        echo "PSEUDOLIFE_INSTALL_SHIM_PORT=$SHIM_PORT"
        echo "PSEUDOLIFE_INSTALL_CLIENT=$CLIENT_LIST"
        if [ -n "${REQUESTED_CLIENTS:-}" ]; then echo "PSEUDOLIFE_INSTALL_CLIENT_REQUESTED=$CLIENT_LIST"; fi
        if [ -n "${extractor_requested:-}" ]; then echo "PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED=$EXTRACTOR"; fi
        echo "PSEUDOLIFE_INSTALL_BANK_LOCATION=$BANK_LOCATION"
        echo "PSEUDOLIFE_INSTALL_INSTRUCTIONS=${INSTRUCTIONS:-${CLAUDE_MD:-auto}}"
        echo "PSEUDOLIFE_INSTALL_CODEX_HOOKS=$CODEX_HOOKS"
        echo "PSEUDOLIFE_INSTALL_CLAUDE_PLUGIN=$CLAUDE_PLUGIN"
        echo "PSEUDOLIFE_INSTALL_CLAUDE_LEGACY_HOOKS=$CLAUDE_LEGACY_HOOKS"
        echo "PSEUDOLIFE_INSTALL_TRANSPORT=$TRANSPORT"
        echo "PSEUDOLIFE_INSTALL_NO_TOKEN=${NO_TOKEN:-0}"
        echo "$ENV_END"
    })"
    NATIVE_HOST_CHANGING=1
    managed_status="$(printf '%s\n' "$managed_block" | installer_state write-env --env-file "$env_file" --template "$repo/ops/.env.example")" || exit 1
    if [ "$managed_status" = unchanged ]; then step "Managed configuration unchanged: ops/.env"
    else step "Wrote managed block in ops/.env"; fi
    case "$EXTRACTOR" in endpoint|endpoint-fallback)
        endpoint_in_container="$(extractor_container_url "$EXTRACTOR_URL")"
        [ "$endpoint_in_container" = "$EXTRACTOR_URL" ] ||
            step "Extractor endpoint written as $endpoint_in_container: the daemon runs in Docker, where this host is host.docker.internal."
        echo "    If the server wants a key, set PSEUDOLIFE_DREAM_API_KEY in ops/.env outside the managed block." ;;
    esac
fi
# <<< managed configuration <<<

# ── 5b. bearer token (the agent board needs one) ──────────────────────────
# A default install mints one, so the board is on; every client wired below
# then carries it in an owner-only token file. The value is never printed.
# --no-token and --transport http, whose registrations cannot carry a token
# file, mint none; the Rust daemon is then refused below.
# >>> mint token >>>
TOKEN_STATE=""
# A client-only install never mints: the remote daemon's token is the file
# the operator supplied. A token already set gates the daemon whatever this
# run may mint, and the HTTP-registration warning and the board hint depend
# on knowing that.
if [ -n "${CLIENT_ONLY:-}" ]; then
    TOKEN_STATE=remote
elif [ -n "${PSEUDOLIFE_MCP_TOKEN:-}${PSEUDOLIFE_MCP_TOKENS:-}" ] ||
        [ -n "$(get_env PSEUDOLIFE_MCP_TOKEN)$(get_env PSEUDOLIFE_MCP_TOKENS)" ]; then
    TOKEN_STATE=present
elif [ -n "$NO_TOKEN" ]; then
    TOKEN_STATE=opted-out
elif [ "$TRANSPORT" != shim ]; then
    TOKEN_STATE=http
else
    NATIVE_HOST_CHANGING=1
    mint_output=$(native_helper credentials mint --env-file "$env_file") || true
    case "$mint_output" in
        *'"minted"'*)
            TOKEN_STATE=minted
            step "Minted a bearer token in ops/.env (owner-only, never printed) - the agent board needs one." ;;
        *'"present"'*) TOKEN_STATE=present ;;
        *)
            TOKEN_STATE=failed
            echo "WARNING: could not mint a bearer token in ops/.env, so the agent board stays off. Set PSEUDOLIFE_MCP_TOKEN there by hand and re-run." >&2 ;;
    esac
fi
# <<< mint token <<<
# >>> engine token >>>
# The default Rust daemon is verified with an authenticated read, so it
# follows the bearer this stage actually produced, not the one stage 4b
# predicted (a mint can still fail).
if [ "${COMPOSE_ENGINE:-}" = rust ] && [ "$TOKEN_STATE" != minted ] && [ "$TOKEN_STATE" != present ]; then
    echo "The Rust daemon needs its bearer token, and this install has none ($TOKEN_STATE): set PSEUDOLIFE_MCP_TOKEN in ops/.env, or rerun with --no-token=0 --transport shim so the installer mints one. Nothing was started; any Rust image and models already downloaded stay for the rerun." >&2
    exit 1
fi
# <<< engine token <<<

# ── 6. sidecar enable/disable via the compose override ────────────────────
# >>> sidecar override >>>
installer_owns_override() {
    [ -f "$override_file" ] || return 1
    local first
    first="$(head -1 "$override_file")"
    [ "$first" = "$OVERRIDE_MARKER" ] || [ "$first" = "$LEGACY_OVERRIDE_MARKER" ] ||
        [ "$first" = "$LEGACY_SHIM_OVERRIDE_MARKER" ]
}
if [ -n "$CLIENT_ONLY" ]; then
    :  # no local daemon here, so its compose override is not this run's to change
elif extractor_disables_sidecar; then
    if [ ! -f "$override_file" ] || installer_owns_override; then
        override_contents="$(cat <<EOF
$OVERRIDE_MARKER
# A profiled service is skipped by \`up\` entirely: the extractor image is
# never built or pulled. Re-run ops/install.sh with a sidecar mode to remove.
services:
  pseudolife-extractor:
    profiles: ["disabled"]
EOF
)"
        NATIVE_HOST_CHANGING=1
        override_status="$(printf '%s\n' "$override_contents" | installer_state write-file --path "$override_file")" || exit 1
        if [ "$override_status" = unchanged ]; then step "Sidecar override unchanged (disabled)."
        else step "Sidecar disabled via ops/docker-compose.override.yml"; fi
    else
        if [ -n "${INSTALLER_RERUN:-}" ]; then
            step "Operator override unchanged (not installer-managed)."
        else
            echo "NOTE: ops/docker-compose.override.yml exists and is not installer-managed."
            echo "      Add this to it yourself to disable the sidecar:"
            echo "        services:"
            echo "          pseudolife-extractor:"
            echo "            profiles: [\"disabled\"]"
        fi
    fi
    # Remove a leftover running extractor container (container only: its image
    # and the volume with its model are kept for an easy switch back).
    extractor_owner="$(docker inspect -f '{{.Id}} {{index .Config.Labels "com.docker.compose.project"}}' pseudolife-mcp-extractor 2>/dev/null || true)"
    if [[ "$extractor_owner" =~ ^([a-f0-9]+)\ pseudolife-mcp$ ]]; then
        # Remove the verified ID, never a name another stack could acquire.
        NATIVE_HOST_CHANGING=1
        docker rm -f "${BASH_REMATCH[1]}" >/dev/null
        step "Removed the running extractor container"
    fi
else
    if installer_owns_override; then
        NATIVE_HOST_CHANGING=1
        rm "$override_file"
        step "Removed installer-managed override (sidecar re-enabled)"
    else
        step "Sidecar override unchanged (enabled)."
    fi
fi
# <<< sidecar override <<<

# ── 7. bring the stack up ──────────────────────────────────────────────────
if [ -z "$CLIENT_ONLY" ]; then
    # The engine overlays (stage 4b) follow the base and override files, in
    # the planner's checks and the stack's start alike.
    engine_state_args=()
    for engine_file in ${engine_files[@]+"${engine_files[@]}"}; do
        engine_state_args+=(--overlay "$engine_file")
    done
    if ! extractor_disables_sidecar; then
        # The local extractor's model comes into its Docker volume here: copied
        # out of the image that an older release built, or downloaded. Exit 10
        # says that the extractor stays on that image, 12 that it stays on one
        # of your own; a refusal names its fix.
        NATIVE_HOST_CHANGING=1
        extractor_model=0
        native_helper extractor-model --repo "$repo" --env-file "$env_file" --override "$override_file" ${engine_state_args[@]+"${engine_state_args[@]}"} || extractor_model=$?
        case "$extractor_model" in
            0) ;;
            10) engine_state_args+=(--overlay "$repo/ops/docker-compose.keep-extractor.yml") ;;
            12) engine_state_args+=(--overlay "$repo/ops/docker-compose.keep-extractor-build.yml") ;;
            *) exit 1 ;;
        esac
    fi
    compose_snapshot_json="$(installer_state plan --snapshot --repo "$repo" --env-file "$env_file" --override "$override_file" ${engine_state_args[@]+"${engine_state_args[@]}"})" || exit 1
    compose_plan="$(printf '%s' "$compose_snapshot_json" | native_helper json-field action)"
    case "$compose_plan" in
        unchanged) step "Docker stack unchanged; no Compose up or build needed." ;;
        start|build)
            if [ "$compose_plan" = start ]; then
                step "Starting Docker stack with existing images (no build)..."
            else
                step "Starting the Docker stack (checkout or images changed)..."
            fi
            NATIVE_HOST_CHANGING=1
            # The native step runs the stack's docker compose up. While a
            # PostgreSQL container exists it leaves PostgreSQL out of that up
            # and moves it only after update's checks, a bank backup and a
            # rollback tag (issue #2363); a refusal names its cause and fix.
            native_helper postgres --plan "$compose_plan" --repo "$repo" --env-file "$env_file" --override "$override_file" ${engine_state_args[@]+"${engine_state_args[@]}"} || exit 1 ;;
        *) echo "Cannot determine the Docker startup step; rerun ops/preflight-native.sh." >&2; exit 1 ;;
    esac
    compose_snapshot_json="$(printf '%s' "$compose_snapshot_json" | installer_state started --expected-stdin --repo "$repo" --env-file "$env_file" --override "$override_file" ${engine_state_args[@]+"${engine_state_args[@]}"})" || exit 1
fi

# ── 8b. Claude Code plugin (hooks + commands layer) ────────────────────────
# From here on every mode changes client configuration (plugin, hooks,
# instructions, registrations).
NATIVE_HOST_CHANGING=1
# >>> claude plugin >>>
# The plugin is the third install beside the daemon and the shim, and the
# only one that needed two commands typed inside Claude Code. Installing it
# here gives a fresh machine the session briefing and per-turn hooks from
# the plugin (section 9 then skips the settings.json hooks). Idempotent: an
# installed plugin is left alone — its cache moves through /plugin update,
# and the daemon's session briefing says when it is behind — except that a
# marketplace recorded with the old github source is moved to HTTPS.
CLAUDE_PLUGIN_ID="pseudolife-memory@pseudolife-mcp"
CLAUDE_PLUGIN_MARKETPLACE="pseudolife-mcp"
# The HTTPS git URL, not the owner/repo shorthand: Claude Code records the
# shorthand as a GitHub source and refreshes it over SSH, which fails on a
# host with no GitHub key (seen 2026-10-04). The repository is public.
CLAUDE_PLUGIN_MARKETPLACE_SOURCE="https://github.com/Pseudogiant-xr/Pseudolife-MCP.git"
# Claude Code's override points to the plugins root, which contains cache/.
CLAUDE_PLUGIN_DIR="${CLAUDE_CODE_PLUGIN_CACHE_DIR:-${CLAUDE_CONFIG_DIR:-$HOME/.claude}/plugins}"
PLUGIN_CLAUDE=""
PLUGIN_CLAUDE_RECOVERY=""
claude_plugin_manual() {
    echo "inside Claude Code run /plugin marketplace add $CLAUDE_PLUGIN_MARKETPLACE_SOURCE then /plugin install $CLAUDE_PLUGIN_ID"
}
claude_plugin_recorded() {
    local registry="$CLAUDE_PLUGIN_DIR/installed_plugins.json" status=0
    [ -e "$registry" ] || return 1
    if [ -f "$registry" ]; then
        grep "\"$CLAUDE_PLUGIN_ID\"" "$registry" >/dev/null 2>&1 || status=$?
    else
        status=2
    fi
    if [ "$status" -gt 1 ] && [ "$CLAUDE_PLUGIN" != skip ]; then
        PLUGIN_CLAUDE=failed
        PLUGIN_CLAUDE_RECOVERY="Could not read the Claude Code plugin registry at $registry. Fix its permissions and rerun the installer."
        echo "WARNING: $PLUGIN_CLAUDE_RECOVERY" >&2
    fi
    return "$status"
}
claude_plugin_installed_version() {
    # The record is pretty-printed JSON: the plugin's entry follows its key
    # within a few lines. curl+sed hosts only — no jq or python assumed.
    { grep -A 12 "\"$CLAUDE_PLUGIN_ID\"" "$CLAUDE_PLUGIN_DIR/installed_plugins.json" 2>/dev/null \
        | sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -1; } || true
}
claude_marketplace_https() {
    # Up to 0.16.1 the marketplace was added by the owner/repo shorthand,
    # which Claude Code records as a github source and refreshes over SSH:
    # on a host with no GitHub SSH key the plugin stops updating (2026-10-04).
    # The native client's plugin-marketplace step moves it to the HTTPS URL
    # through Claude Code's own CLI (settings.json backed up and edited
    # first), prints one line, and prints nothing when no marketplace is
    # recorded.
    if mk_out=$(native_helper plugin-marketplace); then
        [ -z "$mk_out" ] || step "$mk_out"
    else
        echo "WARNING: ${mk_out:-the plugin marketplace could not be moved to HTTPS}" >&2
    fi
}
install_claude_plugin() {
    case " $CLIENTS " in *" claude "*) ;; *) return 0 ;; esac
    if [ "$CLAUDE_PLUGIN" != skip ] && command -v claude >/dev/null 2>&1; then
        claude_marketplace_https
    fi
    # An installed plugin is reported as such even under skip: the ladder
    # line must agree with the hook-ownership lines section 9 derives from
    # the same record.
    if claude_plugin_recorded; then
        PLUGIN_CLAUDE="present:$(claude_plugin_installed_version)"
        return 0
    fi
    if [ "$PLUGIN_CLAUDE" = failed ]; then return 0; fi
    if [ "$CLAUDE_PLUGIN" = skip ]; then PLUGIN_CLAUDE=skipped; return 0; fi
    if ! command -v claude >/dev/null 2>&1; then
        PLUGIN_CLAUDE=no-cli
        PLUGIN_CLAUDE_RECOVERY="the claude CLI is not on PATH; $(claude_plugin_manual)"
        return 0
    fi
    if ! grep -q "\"$CLAUDE_PLUGIN_MARKETPLACE\"" "$CLAUDE_PLUGIN_DIR/known_marketplaces.json" 2>/dev/null; then
        step "Adding the $CLAUDE_PLUGIN_MARKETPLACE plugin marketplace to Claude Code..."
        if ! claude plugin marketplace add "$CLAUDE_PLUGIN_MARKETPLACE_SOURCE"; then
            PLUGIN_CLAUDE=failed
            PLUGIN_CLAUDE_RECOVERY="'claude plugin marketplace add $CLAUDE_PLUGIN_MARKETPLACE_SOURCE' failed. Fix the reported error and rerun the installer."
            echo "WARNING: $PLUGIN_CLAUDE_RECOVERY" >&2
            return 0
        fi
    fi
    step "Installing the $CLAUDE_PLUGIN_ID plugin into Claude Code..."
    # --yes skips a confirmation newer CLIs require without a TTY; older
    # ones lack the flag, so probe rather than assume. Captured, not piped:
    # under pipefail a `grep -q` that exits early makes the CLI's SIGPIPE
    # read as "no such flag", and some CLIs print help on stderr.
    yes_flag=""
    install_help=$(claude plugin install --help 2>&1 || true)
    case "$install_help" in *--yes*) yes_flag=--yes ;; esac
    if ! claude plugin install ${yes_flag:+"$yes_flag"} "$CLAUDE_PLUGIN_ID"; then
        PLUGIN_CLAUDE=failed
        PLUGIN_CLAUDE_RECOVERY="'claude plugin install $CLAUDE_PLUGIN_ID' failed. Fix the reported error and rerun the installer."
        echo "WARNING: $PLUGIN_CLAUDE_RECOVERY" >&2
        return 0
    fi
    if claude_plugin_recorded; then
        PLUGIN_CLAUDE="installed:$(claude_plugin_installed_version)"
    elif [ "$PLUGIN_CLAUDE" != failed ]; then
        PLUGIN_CLAUDE=failed
        PLUGIN_CLAUDE_RECOVERY="'claude plugin install' returned success but $CLAUDE_PLUGIN_DIR/installed_plugins.json does not list $CLAUDE_PLUGIN_ID. Run /plugin install $CLAUDE_PLUGIN_ID inside Claude Code."
        echo "WARNING: $PLUGIN_CLAUDE_RECOVERY" >&2
    fi
}
describe_plugin() {  # $1 = state
    case "$1" in
        installed:*) echo "[x] Plugin               installed (v${1#*:}) - restart Claude Code or /reload-plugins to load it" ;;
        present:*)   echo "[x] Plugin               already installed (v${1#*:})" ;;
        skipped)     echo "[-] Plugin               skipped (--claude-plugin skip) - hooks come from settings.json instead" ;;
        no-cli|failed) echo "[!] Plugin               not installed - $PLUGIN_CLAUDE_RECOVERY" ;;
        *)           echo "[-] Plugin               not installed" ;;
    esac
}
# <<< claude plugin <<<
install_claude_plugin

# >>> claude legacy hooks >>>
# Installs from before the plugin wrote the briefing, coordination and
# discipline hooks (and, before 2026-07-14, episode hooks) into
# ~/.claude/settings.json. The plugin provides them now, so an upgraded user
# runs each one twice. install-hook removes only the exact entries the
# installers wrote, only while the plugin runs for every project, after a
# backup. Section 9 calls this for a plugin-owned Claude; it asks first
# unless --claude-legacy-hooks says otherwise.
LEGACY_CLAUDE=""
LEGACY_CLAUDE_BACKUP=""
claude_legacy_answer() {  # prints the reply; fails when there is no terminal
    [ -z "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] && [ -t 0 ] || return 1
    printf 'Remove them from ~/.claude/settings.json (a timestamped backup is taken first)? [y/N] ' >&2
    read -r legacy_reply || legacy_reply=""
    printf '%s' "$legacy_reply"
}
cleanup_claude_legacy_hooks() {
    legacy_rc=0
    legacy_report=$(PSEUDOLIFE_NATIVE_CLI="${NATIVE_STAGED:-}" "$repo/ops/install-hook-native.sh" --client claude --remove-legacy --dry-run \
        </dev/null 2>&1) || legacy_rc=$?
    case "$legacy_rc" in
        0) ;;
        3)  # Nothing to remove; a lookalike the user should review still shows.
            case "$legacy_report" in *"by hand"*) printf '%s\n' "$legacy_report" ;; esac
            return 0 ;;
        4) LEGACY_CLAUDE=inactive; printf '%s\n' "$legacy_report"; return 0 ;;
        *) LEGACY_CLAUDE=error; printf '%s\n' "$legacy_report" >&2; return 0 ;;
    esac
    step "Found hooks an earlier install wrote to ~/.claude/settings.json; the plugin provides them now:"
    printf '%s\n' "$legacy_report"
    legacy_choice="$CLAUDE_LEGACY_HOOKS"
    if [ "$legacy_choice" = ask ]; then
        if legacy_reply=$(claude_legacy_answer); then
            case "$legacy_reply" in y|Y|yes|YES|Yes) legacy_choice=remove ;; *) legacy_choice=keep ;; esac
        else
            legacy_choice=keep
            echo "    No terminal to ask: left them in place. Rerun with --claude-legacy-hooks remove to remove them."
        fi
    fi
    if [ "$legacy_choice" != remove ]; then
        LEGACY_CLAUDE=kept
        return 0
    fi
    legacy_rc=0
    legacy_report=$(PSEUDOLIFE_NATIVE_CLI="${NATIVE_STAGED:-}" "$repo/ops/install-hook-native.sh" --client claude --remove-legacy \
        </dev/null 2>&1) || legacy_rc=$?
    printf '%s\n' "$legacy_report"
    if [ "$legacy_rc" = 0 ]; then
        LEGACY_CLAUDE=removed
        LEGACY_CLAUDE_BACKUP=$(printf '%s\n' "$legacy_report" | sed -n 's/^Backed up -> //p')
    else
        LEGACY_CLAUDE=error
    fi
}
describe_legacy_hooks() {  # $1 = state
    case "$1" in
        removed)  echo "[x] Old hooks            removed from ~/.claude/settings.json (backup: $LEGACY_CLAUDE_BACKUP)" ;;
        kept)     echo "[!] Old hooks            still in ~/.claude/settings.json, so they run twice - rerun with --claude-legacy-hooks remove" ;;
        inactive) echo "[-] Old hooks            kept in ~/.claude/settings.json - the plugin is not enabled for all projects" ;;
        error)    echo "[!] Old hooks            not removed (see the error above) - remove them by hand (plugin/README.md, Migrating from installer hook wiring)" ;;
    esac
}
# <<< claude legacy hooks <<<

# ── 9. session lifecycle hooks (hook-capable providers only) ───────────────
# Claude skips hooks owned by its plugin. Codex resolves ownership, consent,
# exact hook trust, runtime verification, and instruction fallback together.
# Gemini/generic have no hook system.
# The stdio shim helpers come first: a client-only install runs the
# installed shim's connect (the client-only connect block) before the
# Codex credential setup here and the registrars in section 11.
#
# The shim install itself is client-agnostic; memoize one attempt so
# multi-provider runs install once. The install runs as an `if` condition so
# `set -e` is suspended around it: a failed install leaves SHIM_OK unset so
# the per-client HTTP fallback and its remediation text fire, instead of
# aborting the run after the images are already built (issue #176;
# install.ps1 exit-checks the same path).
SHIM_TRIED=""
SHIM_OK=""
SHIM_PATH=""
SHIM_HELD=""
SHIM_MANAGER_KIND=""
resolve_installed_shim() {  # status 0 with SHIM_PATH = the stable launcher, when it is the native client
    resolved_launcher="$(native_installed_launcher)"
    [ -n "$resolved_launcher" ] || return 1
    SHIM_PATH="$resolved_launcher"
    return 0
}
ensure_shim() {
    if [ -n "$SHIM_TRIED" ]; then return 0; fi
    SHIM_TRIED=1
    # The native client (the native client block): a new runtime beside any
    # older one, so nothing a running session uses is replaced, and the
    # launcher every client registers starts the newest complete runtime.
    if native_install; then
        SHIM_OK=1
        SHIM_MANAGER_KIND=runtime
    else
        echo "WARNING: the native client could not be installed from $NATIVE_ARCHIVE (see above); rerun the installer, which reuses the verified download." >&2
    fi
    return 0
}

shim_registration_migrates() {  # $1 = client id (claude-code, codex, gemini); status 0 = its registration now runs the native launcher
    # A pipx, pip --user or Python runtime registration moves to the native
    # launcher (each changed file is backed up first); editable, self-spawning
    # and unrecognised registrations stay as they are. Status 0 once it runs
    # the launcher, with SHIM_MIGRATED=moved (now) or current (already); 1
    # leaves it as it was, with SHIM_GONE=what to correct when the file it starts
    # is no longer on disk.
    ensure_shim
    if [ -z "$SHIM_OK" ]; then return 1; fi
    SHIM_MIGRATED=""
    migrate_output="$("$SHIM_PATH" installer migrate-registrations --client "$1")" || true
    case "$migrate_output" in
        "moved $1 to the native client"*) SHIM_MIGRATED=moved; printf '%s\n' "$migrate_output" ;;
        "$1 already runs the native client"*)
            SHIM_MIGRATED=current
            # Where the old Python client stays is said even when the
            # registration needed no edit (it named the stable launcher).
            case "$migrate_output" in *"old Python client"*) echo "  ${migrate_output#*(}" | sed 's/)$//' ;; esac ;;
        "$1 has a launcher that is gone: "*)
            SHIM_GONE="${migrate_output%%$'\n'*}"
            SHIM_GONE="${SHIM_GONE#"$1 has a launcher that is gone: "}"
            case "$migrate_output" in *$'\n'*) printf '%s\n' "${migrate_output#*$'\n'}" ;; esac
            return 1 ;;
        *) [ -z "$migrate_output" ] || printf '%s\n' "$migrate_output"; return 1 ;;
    esac
    return 0
}

cli_env_flag() {  # $1 = cli; echoes the supported env flag, or nothing
    if "$1" mcp add --help 2>/dev/null | grep -q -- '--env'; then
        echo "--env"
    fi
}
registration_is_http() {
    printf '%s\n' "$1" | grep -Eqi '(^|[[:space:]])"?(transport|type)"?[[:space:]]*:[[:space:]]*"?(streamable_)?http"?([,}]|[[:space:]]|$)|\(http\)'
}
no_spawn_guard_is_enabled() {
    printf '%s\n' "$1" | grep -Eqi '(^|[,{}])[[:space:]]*"?PSEUDOLIFE_MCP_NO_SPAWN"?[[:space:]]*[:=][[:space:]]*"?(1|true|yes|on)"?[[:space:]]*([,}]|$)'
}
registered_stdio_command() {
    printf '%s\n' "$1" | sed -nE \
        -e 's/^[[:space:]]*"?[Cc]ommand"?[[:space:]]*:[[:space:]]*"([^"]+)"[,]?[[:space:]]*$/\1/p' \
        -e 's/^[[:space:]]*[Cc]ommand:[[:space:]]*(.+)[[:space:]]*$/\1/p' | sed -n '1p'
}
warn_unverified_no_spawn_guard() {
    echo "WARNING: the existing $1 stdio registration's no-spawn guard is missing or cannot be verified; the registration was preserved and Docker-tier setup is incomplete." >&2
    echo "  Edit the existing registration in place and set PSEUDOLIFE_MCP_NO_SPAWN=1; preserve its command, arguments, daemon URL, token file, and all other environment values." >&2
    echo "  Re-run this installer after verifying the effective value with $2." >&2
}

# Two env pairs ride each shim registration: PSEUDOLIFE_WRITER_ID (the shim
# forwards it as the X-PL-Writer header — per-provider write attribution)
# and PSEUDOLIFE_MCP_NO_SPAWN=1 (Docker-tier no-spawn guard, 2026-08-29
# incident). CLI env-flag support is probed, never assumed: a missing flag
# fails closed before registration. HTTP transport cannot carry env, so there
# the daemon default (ops/.env) applies and no shim exists to spawn anything.
MCP_CLAUDE=""
MCP_CLAUDE_DESKTOP=""
MCP_CODEX=""
MCP_GEMINI=""

# >>> client-only connect >>>
# A client-only install re-points the registrations this machine already has
# (an earlier install's, naming another daemon) with the installed shim's
# `connect`, before the Codex credential setup below and the registrars in
# section 11: those create only what is still missing, and the Codex setup
# refuses a daemon URL its configured server does not name. The dry run sends
# no token and writes nothing; when it finds no registration (exit 3),
# connect is not run again. Keep the grouped move on success, including
# its all-client schedule step. Isolate the providers if that move fails.
# The native connect-report current mode identifies plans that only need the
# read-only credentials verify-token-file check. The credentials gemini-guard
# step reads Gemini settings separately because its CLI listing omits env.
CONNECTED_CLIENTS=""
CONNECT_CHECKED_CLIENTS=""
CONNECT_CURRENT_CHECKED=""
CONNECT_CURRENT_FAILURE=""
# >>> client registration state >>>
HTTP_CREDENTIAL_WARNINGS=""
set_client_state() {
    case "$1" in
        claude) MCP_CLAUDE="$2" ;;
        claude-desktop) MCP_CLAUDE_DESKTOP="$2" ;;
        codex) MCP_CODEX="$2" ;;
        gemini) MCP_GEMINI="$2" ;;
    esac
}
record_client_failure() {
    set_client_state "$1" failed
    case "$1" in
        claude) CLAUDE_CLIENT_FAILURE="$2" ;;
        claude-desktop) DESKTOP_CLIENT_FAILURE="$2" ;;
        codex) CODEX_CLIENT_FAILURE="$2" ;;
        antigravity) ANTIGRAVITY_CLIENT_FAILURE="$2" ;;
        gemini) GEMINI_CLIENT_FAILURE="$2" ;;
    esac
}
client_setup_failure() {
    case "$1" in
        claude) printf '%s' "${CLAUDE_CLIENT_FAILURE:-}" ;;
        claude-desktop) printf '%s' "${DESKTOP_CLIENT_FAILURE:-}" ;;
        codex) printf '%s' "${CODEX_CLIENT_FAILURE:-}" ;;
        antigravity) printf '%s' "${ANTIGRAVITY_CLIENT_FAILURE:-}" ;;
        gemini) printf '%s' "${GEMINI_CLIENT_FAILURE:-}" ;;
    esac
}
warn_client_failure() {
    record_client_failure "$1" "$2"
    printf 'WARNING: %s\n' "$2" >&2
}
client_connect_checked() {
    case " ${CONNECT_CHECKED_CLIENTS:-} " in *" $1 "*) return 0 ;; esac
    return 1
}
# <<< client registration state <<<
connect_report_lines() {  # mode and the connect --json report on stdin
    # valid checks the report shape. error, plan, manual and handled print
    # parts of the report. current selects read-only credential verification.
    native_helper connect-report "$1"
}
verify_current_client_token() {
    if [ -z "$CONNECT_CURRENT_CHECKED" ]; then
        CONNECT_CURRENT_CHECKED=1
        local report status=0
        step "Verifying the current credential for $1. If the daemon is unreachable, this can take up to 180 seconds."
        report=$(native_helper credentials verify-token-file --daemon-url "$DAEMON_URL" --token-file "$TOKEN_FILE") || status=$?
        if [ "$status" -ne 0 ] || [ "$(native_helper json-field status <<< "$report" 2>/dev/null)" != ready ]; then
            CONNECT_CURRENT_FAILURE=$(native_helper json-field recovery <<< "$report" 2>/dev/null) || CONNECT_CURRENT_FAILURE=""
            if [ -z "$CONNECT_CURRENT_FAILURE" ]; then
                CONNECT_CURRENT_FAILURE="The current registration's credential could not be verified. Check the daemon and rerun the installer."
            fi
        fi
    fi
    [ -z "$CONNECT_CURRENT_FAILURE" ]
}
# A client-only install registers Codex's own copy of the token file's token,
# and connect --token-file would re-point it at the file although nothing
# changed (issue #1908). A plan is treated as current when its only changes
# are Codex's rows (connect-report codex-only) and the native step answers
# exactly "same": the registration names that copy, it holds the same token,
# and Codex's rows change nothing but that pointer. Any other answer, or none,
# applies the plan as before.
codex_token_copy_current() {  # $1 = connect's client list
    local report
    case ",$1," in *,codex,*) ;; *) return 1 ;; esac
    [ "$(printf '%s' "$connect_report" | connect_report_lines codex-only 2>/dev/null)" = codex-only ] || return 1
    report=$(native_helper codex-token-copy --daemon-url "$DAEMON_URL" --token-file "$TOKEN_FILE" </dev/null 2>/dev/null) || return 1
    [ "$(native_helper json-field state <<< "$report" 2>/dev/null)" = same ]
}
connect_existing_registration() {
    local provider="$1" connect_name="$2" grouped="${3:-}"
    ensure_shim
    if [ -z "$SHIM_OK" ] || [ -z "$SHIM_PATH" ]; then
        echo "WARNING: existing registrations were not checked against $DAEMON_URL: the pseudolife-mcp shim is unavailable (see above). One that names another daemon stays as it is." >&2
        return 0
    fi
    connect_rc=0
    connect_report=$("$SHIM_PATH" connect "$DAEMON_URL" --token-file "$TOKEN_FILE" --client "$connect_name" --dry-run --json </dev/null) || connect_rc=$?
    # Only connect's own report is trusted. Anything else (a shim from before
    # connect, a held one, one that cannot start) leaves the install as it
    # was: the registrars run, with their earlier advice for a mismatch.
    if ! printf '%s' "$connect_report" | connect_report_lines valid; then
        connect_why="$SHIM_PATH did not answer with connect's plan (exit $connect_rc; a shim from before connect has none)"
        [ -z "${SHIM_HELD:-}" ] || connect_why="$connect_why. It is the shim left in place: $SHIM_HELD"
        echo "WARNING: existing registrations were not checked against $DAEMON_URL: $connect_why. One that names another daemon stays as it is." >&2
        return 0
    fi
    CONNECT_CHECKED_CLIENTS="$CONNECT_CHECKED_CLIENTS $provider"
    case "$connect_rc" in
        0) ;;
        3)  # No registration connect can write: the registrars create them.
            connect_manual=$(printf '%s' "$connect_report" | connect_report_lines manual) || true
            if [ -n "$connect_manual" ]; then
                echo "WARNING: pseudolife-mcp connect found entries it does not rewrite; change them by hand:" >&2
                printf '%s\n' "$connect_manual" >&2
            fi
            return 0 ;;
        *)
            [ -z "$grouped" ] || return 1
            # Under --json the reason is only in the report.
            connect_error=$(printf '%s' "$connect_report" | connect_report_lines error) || connect_error=""
            warn_client_failure "$provider" "pseudolife-mcp connect could not check the existing registration (exit $connect_rc${connect_error:+: $connect_error}). Fix the reported problem and rerun the installer."
            return 0 ;;
    esac
    if [ "$(printf '%s' "$connect_report" | connect_report_lines current 2>/dev/null)" = current ]; then
        if ! verify_current_client_token "$connect_name"; then
            [ -z "$grouped" ] || return 1
            warn_client_failure "$provider" "$CONNECT_CURRENT_FAILURE"
            return 0
        fi
        step "Verified the current credential for $connect_name at $DAEMON_URL. Nothing to write."
    elif codex_token_copy_current "$connect_name"; then
        # Only Codex's token-file pointer would change: as a current plan.
        if ! verify_current_client_token "$connect_name"; then
            [ -z "$grouped" ] || return 1
            warn_client_failure "$provider" "$CONNECT_CURRENT_FAILURE"
            return 0
        fi
        step "Verified the current credential for $connect_name at $DAEMON_URL: Codex's registration already names its own copy of the token in $TOKEN_FILE. Nothing to write."
        connect_manual=$(printf '%s' "$connect_report" | connect_report_lines manual) || true
        if [ -n "$connect_manual" ]; then
            echo "WARNING: pseudolife-mcp connect found entries it does not rewrite; change them by hand:" >&2
            printf '%s\n' "$connect_manual" >&2
        fi
    else
        step "Existing registrations: pseudolife-mcp connect points them at $DAEMON_URL:"
        printf '%s' "$connect_report" | connect_report_lines plan || true
        connect_rc=0
        connect_result=$("$SHIM_PATH" connect "$DAEMON_URL" --token-file "$TOKEN_FILE" --client "$connect_name" --yes </dev/null 2>&1) || connect_rc=$?
        [ -z "$connect_result" ] || printf '%s\n' "$connect_result"
        if [ "$connect_rc" -ne 0 ]; then
            [ -z "$grouped" ] || return 1
            case "$connect_rc" in
                1) connect_meaning="an entry could not be changed as planned (see its reason above), and the others are done" ;;
                4) connect_meaning="verification failed, and nothing was written (see its reason above)" ;;
                5) connect_meaning="the plan was applied, but the check after it failed; restore the backups it listed, or re-run connect" ;;
                *) connect_meaning="see its message above" ;;
            esac
            connect_error="$(printf '%s\n' "$connect_result" | sed -n 's/^connect: //p' | tail -1)"
            warn_client_failure "$provider" "pseudolife-mcp connect exited $connect_rc: ${connect_error:-$connect_meaning}. Fix the reported problem and rerun the installer."
            return 0
        fi
    fi
    connect_handled=$(printf '%s' "$connect_report" | connect_report_lines handled) || connect_handled=""
    CONNECTED_CLIENTS="$CONNECTED_CLIENTS $connect_handled"
}
connect_existing_registrations() {
    local provider name providers="" names=""
    for provider in $CLIENTS; do
        case "$provider" in
            claude|codex|gemini)
                command -v "$provider" >/dev/null 2>&1 || continue ;;
        esac
        case "$provider" in
            claude) name=claude-code ;;
            claude-desktop|codex|gemini) name="$provider" ;;
            *) continue ;;
        esac
        providers="${providers:+$providers }$provider"
        names="${names:+$names,}$name"
    done
    case "$names" in
        "") return 0 ;;
        *,*)
            if connect_existing_registration "$providers" "$names" grouped; then return 0; fi
            step "Checking existing registrations individually after the grouped connection failed." ;;
    esac
    for provider in $providers; do
        name="$provider"
        [ "$provider" != claude ] || name=claude-code
        connect_existing_registration "$provider" "$name"
    done
}
# <<< client-only connect <<<
# >>> client-only pair >>>
# A pairing code (--pairing-code, or one pasted where the token is asked
# for) is redeemed by the installed shim's `pair` before anything reads the
# token file: pair mints the token here, writes it owner-only to the token
# file (never over an existing one) and has the daemon accept it. The code
# goes to pair on stdin through a shell builtin, never in an argument list
# or the output, and is forgotten once pair has it. The file is then checked
# as a given one is, and the install continues exactly as with a token file.
# Any failure stops the install: pair's exit 5 keeps the file, which may
# hold a token the daemon now accepts.
pair_report_field() {  # $1 = field; pair's --json report on stdin; echoes it when it is text
    native_helper json-field "$1"
}
pair_with_code() {
    ensure_shim
    if [ -z "$SHIM_OK" ] || [ -z "$SHIM_PATH" ]; then
        PAIRING_CODE=""
        echo "client-only install: pairing needs the pseudolife-mcp shim, and it is unavailable (see above). Fix its installation and re-run with the pairing code, or pass --token-file <path> with the daemon's token" >&2
        exit 1
    fi
    pair_rc=0
    pair_report=$(printf '%s\n' "$PAIRING_CODE" |
        "$SHIM_PATH" pair "$DAEMON_URL" --read-code --token-file "$TOKEN_FILE" --json) || pair_rc=$?
    PAIRING_CODE=""
    if [ "$pair_rc" -ne 0 ]; then
        pair_error=$(printf '%s' "$pair_report" | pair_report_field error) || pair_error=""
        case "$pair_rc" in
            4) pair_meaning="the daemon did not accept the code, and nothing was kept. Ask for a new code (pseudolife-mcp invite <machine> on the daemon's host, with --replace for a name that was paired before; that signs out everything else that uses the name, so give an app its own), then re-run" ;;
            5) pair_meaning="the outcome is unknown, or the check after it failed. The token file was kept at $TOKEN_FILE and may hold a token the daemon now accepts: re-run with --token-file $TOKEN_FILE to use it, or remove it and ask for a new code" ;;
            *) pair_meaning="see its message above" ;;
        esac
        echo "client-only install: pseudolife-mcp pair exited $pair_rc${pair_error:+ ($pair_error)}: $pair_meaning" >&2
        exit 1
    fi
    pair_principal=$(printf '%s' "$pair_report" | pair_report_field principal) || pair_principal=""
    step "Paired with the daemon at $DAEMON_URL${pair_principal:+ as $pair_principal}: wrote the token file $TOKEN_FILE (owner-only; the token is not shown)."
    check_client_token_file
}
# <<< client-only pair <<<
[ -z "${PAIRING_CODE:-}" ] || pair_with_code
[ -z "${CLIENT_ONLY:-}" ] || connect_existing_registrations

instruction_choice="${INSTRUCTIONS:-${CLAUDE_MD:-auto}}"
plugin_registry="${CLAUDE_PLUGIN_DIR:-$HOME/.claude/plugins}/installed_plugins.json"
CLAUDE_BLOCK_WANTED=""
if [ -f "$plugin_registry" ] && grep -q "pseudolife-memory@pseudolife-mcp" "$plugin_registry" 2>/dev/null; then
    CLAUDE_PLUGIN_INSTALLED=1
    case " $CLIENTS " in *" claude "*)
        # A plugin that is switched off, or installed for one project, and a
        # Claude Code that runs no hooks give sessions no rules, so there a
        # requested append is written.
        if [ "$instruction_choice" = append ] &&
            ! SETTINGS_PATH="${CLAUDE_CONFIG_DIR:-$HOME/.claude}/settings.json" \
                native_helper hook-settings plugin-active >/dev/null 2>&1; then
            CLAUDE_BLOCK_WANTED=1
        fi
        step "pseudolife-memory Claude Code plugin detected — skipping Claude"
        if [ -n "$CLAUDE_BLOCK_WANTED" ]; then
            echo "    hook. It is not certain that the plugin gives its rules to every"
            echo "    session here, so the full CLAUDE.md block is added, as requested. The"
            echo "    plugin bundles no MCP server, so the transport is still wired below."
        else
            echo "    hook and CLAUDE.md block (the plugin provides the hook, which serves a"
            echo "    compact memory core; the full block stays optional). The plugin no"
            echo "    longer bundles an MCP server, so the transport is still wired below."
        fi ;;
    esac
else
    CLAUDE_PLUGIN_INSTALLED=""
fi

HOOK_CLAUDE=""
HOOK_CODEX=""
INSTR_CODEX=""
CODEX_HOOK_SOURCE=skip
CODEX_HOOK_RECOVERY=""
CODEX_SETUP_VALID=""
CODEX_CREDENTIAL_FILE=""
CODEX_CREDENTIAL_URL=""
CODEX_CONNECTION_CONFIGURED=""
CODEX_CREDENTIAL_BOOTSTRAP_FAILED=""
CODEX_CREDENTIAL_FAILURE=""
CODEX_RUNTIME_DEFAULTS=""
CODEX_RUNTIME_RECOVERY=""
briefing_command="docker exec pseudolife-mcp-daemon pseudolife-mcp briefing --hook-json"
for selected_client in $CLIENTS; do
    case "$selected_client" in claude|codex) ;; *) continue ;; esac
    [ -z "$(client_setup_failure "$selected_client")" ] || continue
    if [ "$selected_client" = claude ] && [ -n "$CLAUDE_PLUGIN_INSTALLED" ]; then
        HOOK_CLAUDE=plugin
        cleanup_claude_legacy_hooks
        continue
    fi
    if [ "$selected_client" = codex ]; then
        HOOK_CODEX=unavailable
        INSTR_CODEX=skipped
        CODEX_HOOK_RECOVERY=""
        CODEX_MARKETPLACE_NOTE=""
        CODEX_MAILBOX_AFTER_REGISTRATION=""
        {
            credential_exit=0
            installer_token="$(get_env PSEUDOLIFE_MCP_TOKEN)"
            installer_url="${DAEMON_URL:-$(get_env PSEUDOLIFE_MCP_DAEMON_URL)}"
            installer_url="${installer_url:-http://127.0.0.1:8765}"
            if [ -n "${CLIENT_ONLY:-}" ]; then
                # The remote daemon's token, from the operator's file on stdin;
                # the client compares the address stored beside that file.
                credential_output=$(native_helper codex-credentials --installer-token-stdin \
                    --installer-token-from "$TOKEN_FILE" \
                    --installer-daemon-url "$installer_url" < "$TOKEN_FILE") || credential_exit=$?
            elif [ -n "$installer_token" ]; then
                credential_output=$(native_helper codex-credentials --installer-token-stdin \
                    --installer-daemon-url "$installer_url" <<< "$installer_token") || credential_exit=$?
            else
                credential_output=$(native_helper codex-credentials --installer-daemon-url "$installer_url") || credential_exit=$?
            fi
            if [ "$credential_exit" -eq 0 ] && credential_fields=$(native_helper codex-fields credentials <<< "$credential_output" 2>/dev/null); then
                {
                    IFS= read -r credential_configured
                    IFS= read -r CODEX_CONNECTION_CONFIGURED
                    IFS= read -r CODEX_CREDENTIAL_FILE || true
                    IFS= read -r CODEX_CREDENTIAL_URL || true
                } <<< "$credential_fields"
                if [ "$CODEX_CONNECTION_CONFIGURED" != 1 ]; then
                    CODEX_CONNECTION_CONFIGURED=""
                fi
                if [ "$credential_configured" = 1 ]; then
                    step "Codex credential file ready; future rotations are picked up by new requests."
                fi
                # pseudolife-mcp connect (the client-only connect block)
                # re-pointed an existing registration already; one still
                # naming another daemon is one it could not write, or
                # connect did not run (a shim from before it).
                if [ -n "${CLIENT_ONLY:-}" ] && [ "${CODEX_CREDENTIAL_URL%/}" != "$DAEMON_URL" ]; then
                    CODEX_CREDENTIAL_BOOTSTRAP_FAILED=1
                    if client_connect_checked codex; then
                        CODEX_HOOK_RECOVERY="The existing Codex registration names the daemon at ${CODEX_CREDENTIAL_URL:-(none)}, not the daemon at $DAEMON_URL, and pseudolife-mcp connect did not re-point it (see its lines above for why). Set PSEUDOLIFE_MCP_DAEMON_URL=$DAEMON_URL where that Codex configuration sets it, or run pseudolife-mcp connect $DAEMON_URL --client codex --token-file $TOKEN_FILE, then re-run."
                    else
                        CODEX_HOOK_RECOVERY="The existing Codex registration names the daemon at ${CODEX_CREDENTIAL_URL:-(none)}, not the daemon at $DAEMON_URL. Edit it in place in the Codex config.toml: set PSEUDOLIFE_MCP_DAEMON_URL=$DAEMON_URL in [mcp_servers.pseudolife-memory.env], then re-run."
                    fi
                fi
            else
                CODEX_CREDENTIAL_BOOTSTRAP_FAILED=1
                if [ "$credential_exit" -ne 0 ]; then
                    CODEX_HOOK_RECOVERY=$(native_helper json-field recovery <<< "$credential_output" 2>/dev/null) || CODEX_HOOK_RECOVERY=""
                fi
                CODEX_HOOK_RECOVERY="${CODEX_HOOK_RECOVERY:-Codex credential setup failed. The helper did not return a usable report. Rerun the installer to retry.}"
            fi
            if [ -n "$CODEX_CREDENTIAL_BOOTSTRAP_FAILED" ]; then
                CODEX_CREDENTIAL_FAILURE="$CODEX_HOOK_RECOVERY"
            else
                setup_args=(codex-hooks --checkout "$repo" --source "$CODEX_HOOKS"
                    --trust "$CODEX_HOOK_TRUST" --instructions "$instruction_choice")
                if { [ -n "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] || [ ! -t 0 ]; }; then setup_args+=(--non-interactive); fi
                setup_exit=0
                if [ -n "$CODEX_CONNECTION_CONFIGURED" ]; then
                    if [ -n "$CODEX_CREDENTIAL_FILE" ]; then
                        setup_output=$(unset PSEUDOLIFE_MCP_TOKEN; export PSEUDOLIFE_MCP_TOKEN_FILE="$CODEX_CREDENTIAL_FILE" PSEUDOLIFE_MCP_DAEMON_URL="$CODEX_CREDENTIAL_URL"; native_helper "${setup_args[@]}") || setup_exit=$?
                    else
                        setup_output=$(unset PSEUDOLIFE_MCP_TOKEN PSEUDOLIFE_MCP_TOKEN_FILE; export PSEUDOLIFE_MCP_DAEMON_URL="$CODEX_CREDENTIAL_URL"; native_helper "${setup_args[@]}") || setup_exit=$?
                    fi
                elif [ -n "$CODEX_CREDENTIAL_FILE" ]; then
                    setup_output=$(unset PSEUDOLIFE_MCP_TOKEN; export PSEUDOLIFE_MCP_TOKEN_FILE="$CODEX_CREDENTIAL_FILE" PSEUDOLIFE_MCP_DAEMON_URL="$CODEX_CREDENTIAL_URL"; native_helper "${setup_args[@]}") || setup_exit=$?
                else
                    setup_output=$(native_helper "${setup_args[@]}") || setup_exit=$?
                fi
                # Parse only data, never shell code. A failed helper must leave the
                # remaining provider setup available and must never imply readiness.
                if [ "$setup_exit" -le 1 ] && setup_fields=$(native_helper codex-fields hooks <<< "$setup_output" 2>/dev/null); then
                    {
                        IFS= read -r HOOK_CODEX
                        IFS= read -r CODEX_HOOK_SOURCE
                        IFS= read -r INSTR_CODEX
                        IFS= read -r CODEX_HOOK_RECOVERY || true
                        # The marketplace pin's line (#2290), present only
                        # when it pinned, left a user's choice or failed.
                        IFS= read -r CODEX_MARKETPLACE_NOTE || true
                    } <<< "$setup_fields"
                    CODEX_SETUP_VALID=1
                    if grep -Eq '(^|[,{])[[:space:]]*"instructions_error"[[:space:]]*:[[:space:]]*\{' <<< "$setup_output"; then
                        CODEX_INSTRUCTION_WARNING=1
                    fi
                    # Consent was given before the server existed: the
                    # runtime-defaults step applies the approval once it is
                    # registered (issue #1903).
                    if grep -Eq '(^|[,{])[[:space:]]*"mailbox_approval"[[:space:]]*:[[:space:]]*"after-registration"' <<< "$setup_output"; then
                        CODEX_MAILBOX_AFTER_REGISTRATION=1
                    fi
                else
                    CODEX_HOOK_RECOVERY="Codex setup did not return a valid result. Rerun this installer to retry."
                fi
            fi
        }
        step "Codex hooks: $HOOK_CODEX; standing instructions: $INSTR_CODEX."
        if [ -n "$CODEX_HOOK_RECOVERY" ]; then echo "    $CODEX_HOOK_RECOVERY"; fi
        if [ -n "$CODEX_MARKETPLACE_NOTE" ]; then echo "    $CODEX_MARKETPLACE_NOTE"; fi
        continue
    fi
    if [ -n "${CLIENT_ONLY:-}" ]; then
        # No daemon container here: the hook runs the installed shim by its
        # path, known once section 11 installed it (after section 12's check).
        HOOK_CLAUDE=deferred
        continue
    fi
    step "Installing $selected_client session hook..."
    if PSEUDOLIFE_NATIVE_CLI="${NATIVE_STAGED:-}" "$repo/ops/install-hook-native.sh" --client "$selected_client" "" "$briefing_command"; then
        HOOK_CLAUDE=hook
    else
        HOOK_CLAUDE=failed
        echo "WARNING: The Claude Code session hook could not be written. Check the hook error above and rerun the installer." >&2
    fi
done

# ── 10. standing memory instructions (consent; never edited without it) ────
# Codex instructions are resolved by the setup helper after hook verification.
# Other clients retain the existing auto/append/skip behavior and prompts.
INSTR_CLAUDE=""
INSTR_GEMINI=""
INSTR_GENERIC=""
RESOLVED_INSTRUCTIONS_GEMINI=""
RESOLVED_INSTRUCTIONS_GENERIC=""
RESOLVED_GENERIC_TARGET=""

record_instr() {
    case "$1" in
        claude)  INSTR_CLAUDE="$2" ;;
        codex)   INSTR_CODEX="$2" ;;
        gemini)  INSTR_GEMINI="$2" ;;
        generic) INSTR_GENERIC="$2" ;;
    esac
}

append_block() {  # $1 = target path, $2 = provider
    # Presence check HERE, not only at the loop top: the generic prompt
    # resolves its target path after that check ran against an empty
    # --agents-file, and a re-run must never double-append.
    if grep -q "pseudolife-memory" "$1" 2>/dev/null; then
        step "Memory block already present in $1 — skipping."
        record_instr "$2" "present:$1"
        return 0
    fi
    if ! mkdir -p "$(dirname "$1")" || ! cat "$repo/examples/CLAUDE.memory.md" >> "$1"; then
        echo "WARNING: Could not write standing instructions to $1. Check its permissions and rerun the installer." >&2
        record_instr "$2" "failed:$1"
        return 0
    fi
    step "Appended memory block to $1"
    record_instr "$2" "appended:$1"
}

for selected_client in $CLIENTS; do
    if [ "$selected_client" = codex ]; then
        # A valid helper result owns the fallback. Otherwise preserve explicit
        # append consent even when Python is missing or setup cannot run.
        if [ -z "$CODEX_SETUP_VALID" ] && { [ "$instruction_choice" = append ] ||
            { [ "$instruction_choice" = auto ] && [ "$CODEX_HOOK_TRUST" = yes ]; }; }; then
            codex_home="${CODEX_HOME:-$HOME/.codex}"
            fallback_path="$codex_home/AGENTS.md"
            if [ -f "$codex_home/AGENTS.override.md" ] &&
                grep -q '[^[:space:]]' "$codex_home/AGENTS.override.md"; then
                fallback_path="$codex_home/AGENTS.override.md"
            fi
            if grep -Eq '^## Memory([[:space:]]|$)' "$fallback_path" 2>/dev/null &&
                grep -q 'pseudolife-memory' "$fallback_path" &&
                grep -q 'RECALL' "$fallback_path" && grep -q 'CAPTURE' "$fallback_path" &&
                grep -q 'REFLECT' "$fallback_path"; then
                INSTR_CODEX=present
            else
                fallback_ok=1
                mkdir -p "$codex_home" || fallback_ok=""
                if [ -n "$fallback_ok" ] && [ -f "$fallback_path" ]; then
                    saved=$(mktemp "$fallback_path.bak-pseudolife-XXXXXXXX") &&
                        cp "$fallback_path" "$saved" || fallback_ok=""
                    if [ -n "$fallback_ok" ]; then step "Backed up Codex standing instructions to $saved"; fi
                fi
                if [ -n "$fallback_ok" ] && [ -r "$repo/examples/CLAUDE.memory.md" ] &&
                    { printf '\n\n'; cat "$repo/examples/CLAUDE.memory.md"; } >> "$fallback_path"; then
                    INSTR_CODEX=appended
                else
                    CODEX_HOOK_RECOVERY="$CODEX_HOOK_RECOVERY Could not write standing instructions; check the Codex home and file permissions."
                    INSTR_CODEX="failed:$fallback_path"
                    step "$CODEX_HOOK_RECOVERY"
                fi
            fi
            step "Codex standing instructions: $INSTR_CODEX ($fallback_path). Hooks still require setup."
        fi
        continue
    fi
    if [ "$selected_client" = claude-desktop ] || [ "$selected_client" = antigravity ]; then
        # Neither client needs a standing file; the MCP instructions field is its
        # only briefing channel.
        continue
    fi
    if [ "$selected_client" = claude ] && [ -n "$CLAUDE_PLUGIN_INSTALLED" ] && [ -z "$CLAUDE_BLOCK_WANTED" ] &&
        ! grep -q "pseudolife-memory" "$HOME/.claude/CLAUDE.md" 2>/dev/null; then
        # The plugin's SessionStart hook serves a compact memory core. An
        # append is asked for the apps without hooks, so CLAUDE.md stays as it
        # is; the summary names the block for whoever wants the full text. A
        # file that already has the block is reported below.
        record_instr claude "covered-by-plugin"
        continue
    fi
    choice="$instruction_choice"
    if [ "$choice" = auto ]; then
        case " $EXPLICIT_ARGS " in *" --instructions "*|*" --claude-md "*) ;; *)
            case "$selected_client" in
                gemini) choice="${RECORDED_INSTRUCTIONS_GEMINI:-auto}" ;;
                generic) case " $EXPLICIT_ARGS " in *" --agents-file "*) ;; *) choice="${RECORDED_INSTRUCTIONS_GENERIC:-auto}" ;; esac ;;
            esac ;;
        esac
    fi
    case "$selected_client" in
        gemini)  instruction_path="$HOME/.gemini/GEMINI.md" ;;
        generic) instruction_path="$AGENTS_FILE" ;;
        *)       instruction_path="$HOME/.claude/CLAUDE.md" ;;
    esac
    if [ -n "$instruction_path" ] \
            && grep -q "pseudolife-memory" "$instruction_path" 2>/dev/null; then
        step "Memory block already present in $instruction_path — skipping."
        record_instr "$selected_client" "present:$instruction_path"
        case "$selected_client" in
            gemini) RESOLVED_INSTRUCTIONS_GEMINI="${choice/auto/append}" ;;
            generic)
                RESOLVED_INSTRUCTIONS_GENERIC="${choice/auto/append}"
                case "$instruction_path" in /*|[A-Za-z]:*) RESOLVED_GENERIC_TARGET="$instruction_path" ;; *) RESOLVED_GENERIC_TARGET="$PWD/$instruction_path" ;; esac ;;
        esac
        continue
    fi
    if [ "$choice" = auto ]; then
        case "$selected_client" in
            claude)
                # Skipped by default. The settings.json SessionStart hook
                # serves the compact memory core and the live briefing, not
                # this block; the summary names the file to append it to.
                choice=skip ;;
            gemini)
                if [ -z "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] && [ -t 0 ]; then
                    printf 'Gemini CLI has no hook system - append the standing memory block to %s? [Y/n] ' "$instruction_path"
                    read -r yn
                    case "$yn" in n|N|no|NO) choice=skip ;; *) choice=append ;; esac
                else
                    choice=append
                    echo "Unattended default: Gemini standing instructions=append ($instruction_path)."
                fi ;;
            generic)
                if [ -n "$AGENTS_FILE" ]; then
                    choice=append
                elif [ -z "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] && [ -t 0 ]; then
                    printf 'Append the standing memory block to which file? (Enter = %s, "-" to skip) ' "$HOME/AGENTS.md"
                    read -r answer
                    if [ "$answer" = "-" ]; then
                        choice=skip
                    else
                        instruction_path="${answer:-$HOME/AGENTS.md}"
                        choice=append
                    fi
                else
                    instruction_path="$HOME/AGENTS.md"
                    choice=append
                    echo "Unattended default: generic standing instructions=append ($instruction_path)."
                fi ;;
        esac
    fi
    if [ "$choice" = append ] && [ "$selected_client" = generic ] \
            && [ -z "$instruction_path" ]; then
        echo "NOTE: generic append needs a target — pass --agents-file <path>." >&2
        choice=skip
    fi
    case "$selected_client" in
        gemini) RESOLVED_INSTRUCTIONS_GEMINI="$choice" ;;
        generic) RESOLVED_INSTRUCTIONS_GENERIC="$choice" ;;
    esac
    if [ "$choice" = append ]; then
        append_block "$instruction_path" "$selected_client"
    else
        hint_path="${instruction_path:-<your AGENTS.md>}"
        if [ -n "${INSTALLER_RERUN:-}" ]; then step "Standing instructions unchanged (skipped): $selected_client"
        else
            step "Standing memory block not written for $selected_client. To add it:"
            echo "  cat $repo/examples/CLAUDE.memory.md >> $hint_path"
        fi
        record_instr "$selected_client" "skipped:$hint_path"
    fi
done

# ── 11. wire into selected MCP clients ─────────────────────────────────────
# Runs even with the plugin installed: the plugin is the hooks/commands layer
# only, so the MCP transport (shim by default) always comes from here.
# Its shim helpers (ensure_shim and the registration checks) are defined at
# the top of section 9, where a client-only install first needs them.
#
# Claude Desktop launches MCP servers with a sanitized environment, so a
# token-gated daemon needs a token FILE path on the entry — never the value,
# and never an OS env var, which Desktop cannot see (2026-09-19 incident).
# Honour an explicit PSEUDOLIFE_MCP_TOKEN_FILE; otherwise the registrar puts
# the daemon's token for Claude Desktop into the folder of this bank, and
# never points the entry at a file it did not write or validate.
# The singular daemon token, from the installer's environment or ops/.env
# (a per-principal PSEUDOLIFE_MCP_TOKENS map names no single value to copy).
desktop_token_source() {
    if [ -n "${PSEUDOLIFE_MCP_TOKEN:-}" ]; then
        echo "$PSEUDOLIFE_MCP_TOKEN"
        return 0
    fi
    get_env PSEUDOLIFE_MCP_TOKEN
}
desktop_tokens_source() {
    if [ -n "${PSEUDOLIFE_MCP_TOKENS:-}" ]; then
        echo "$PSEUDOLIFE_MCP_TOKENS"
        return 0
    fi
    get_env PSEUDOLIFE_MCP_TOKENS
}
configure_codex_runtime_defaults() {
    local runtime_args=(codex-runtime-defaults)
    # The memory_message approval the hook step deferred until now.
    if [ -n "${CODEX_MAILBOX_AFTER_REGISTRATION:-}" ]; then runtime_args+=(--approve-memory-message); fi
    runtime_exit=0
    runtime_output=$(native_helper "${runtime_args[@]}") || runtime_exit=$?
    if [ "$runtime_exit" -eq 0 ] && runtime_state=$(native_helper codex-fields runtime-defaults <<< "$runtime_output" 2>/dev/null); then
        CODEX_RUNTIME_DEFAULTS="$runtime_state"
        step "Codex runtime defaults ready (startup 240s, tools 240s, required)."
    else
        CODEX_RUNTIME_DEFAULTS=failed
        CODEX_RUNTIME_RECOVERY="Rerun this installer with --client codex, then retry the Codex task."
        echo "WARNING: Codex was registered, but its runtime defaults were not confirmed. $CODEX_RUNTIME_RECOVERY" >&2
    fi
    return 0
}
# >>> client registration helpers >>>
client_requires_bearer() {
    case "${TOKEN_STATE:-}" in minted|present|remote) return 0 ;; esac
    return 1
}
check_client_http_auth() {
    if [ "${2:-}" = existing ]; then
        local warning="The $1 HTTP registration was preserved. The daemon requires a bearer token. Verify the registration's bearer credential in the client."
        local newline=$'\n'
        HTTP_CREDENTIAL_WARNINGS="${HTTP_CREDENTIAL_WARNINGS:+$HTTP_CREDENTIAL_WARNINGS$newline}$warning"
        printf 'WARNING: %s\n' "$warning" >&2
    elif [ "$TRANSPORT" = shim ]; then
        warn_client_failure "$1" "The native client could not be installed (see above), and the daemon requires a bearer token for this connection. Fix the native client install, then rerun the installer."
    else
        warn_client_failure "$1" "The installer cannot add the daemon's required bearer token to an HTTP registration. Rerun the installer with --transport shim."
    fi
}
register_client() {
    local provider="$1" state="$2" result credential_file
    shift 2
    if client_requires_bearer; then
        if [ "$state" = http ]; then check_client_http_auth "$provider"; return 0; fi
        case "$provider" in
            claude) credential_file="${CLAUDE_TOKEN_FILE:-}" ;;
            codex) credential_file="${CODEX_CREDENTIAL_FILE:-}" ;;
            gemini) credential_file="${GEMINI_TOKEN_FILE:-}" ;;
        esac
        if [ -z "$credential_file" ]; then
            warn_client_failure "$provider" "The daemon requires a bearer token, and the client credential file could not be prepared. Repair its credential setup and rerun the installer."
            return 0
        fi
    fi
    if "$provider" mcp add "$@"; then
        set_client_state "$provider" "$state"
    else
        result=$?
        warn_client_failure "$provider" "MCP registration failed (exit $result). Fix the CLI error above and rerun the installer."
    fi
}
# <<< client registration helpers <<<
# Board credentials for the Claude Code, Gemini and Antigravity shims: an
# owner-only token file per client, in the folder of this bank, holding its
# principal's own PSEUDOLIFE_MCP_TOKENS entry, else the singular token; the
# shim re-reads it per call. Claude Code also
# gets a private directory for its board address, keyed by session id so
# `claude --resume <id>` keeps it. The plugin's hooks read the Claude Code
# process environment, not the registration, so they get the file through
# settings.json unless the user's own environment supplies a credential.
# >>> client token files >>>
CLIENT_DAEMON_URL="${DAEMON_URL:-$(get_env PSEUDOLIFE_MCP_DAEMON_URL)}"
CLIENT_DAEMON_URL="${CLIENT_DAEMON_URL:-http://127.0.0.1:8765}"
CLAUDE_AGENT_STATE_DIR="$HOME/.pseudolife-mcp/claude-code-agents"
CLAUDE_JSON="${CLAUDE_CONFIG_DIR:-$HOME}/.claude.json"
client_token_file() {  # $1 = principal; echoes its token file for this bank, or nothing
    [ "$TRANSPORT" = shim ] || return 0
    # The value rides process-scoped env vars, never an argument.
    client_output=$(PSEUDOLIFE_INSTALLER_TOKEN="$(desktop_token_source)" \
        PSEUDOLIFE_INSTALLER_TOKENS="$(desktop_tokens_source)" \
        native_helper credentials bank-login \
        --principal "$1" --daemon-url "$CLIENT_DAEMON_URL") || true
    case "$client_output" in
        *'"ready"'*) printf '%s' "$client_output" | native_helper json-field path ;;
        *'"tokenless"'*) ;;
        *) echo "WARNING: could not write the $1 token file ($client_output); its registration gets no board credential." >&2 ;;
    esac
}
CLAUDE_TOKEN_FILE=""
GEMINI_TOKEN_FILE=""
if [ -n "${CLIENT_ONLY:-}" ]; then
    # A remote daemon's token stays in the file the operator supplied.
    case " $CLIENTS " in *" claude "*) CLAUDE_TOKEN_FILE="$TOKEN_FILE" ;; esac
    case " $CLIENTS " in *" gemini "*) GEMINI_TOKEN_FILE="$TOKEN_FILE" ;; esac
else
    case " $CLIENTS " in *" claude "*) CLAUDE_TOKEN_FILE="$(client_token_file claude-code)" ;; esac
    case " $CLIENTS " in *" gemini "*) GEMINI_TOKEN_FILE="$(client_token_file gemini)" ;; esac
fi
# A client-only install's settings.json hooks run the host shim, which needs
# the file and the URL there as much as the plugin's hooks do.
if { [ "${HOOK_CLAUDE:-}" = plugin ] || [ -n "${CLIENT_ONLY:-}" ]; } && [ -n "$CLAUDE_TOKEN_FILE" ] &&
        [ -z "${CLAUDE_CLIENT_FAILURE:-}" ]; then
    claude_hook_settings="${CLAUDE_CONFIG_DIR:-$HOME/.claude}/settings.json"
    settings_args=(credentials claude-settings-env
        --settings "$claude_hook_settings"
        --token-file "$CLAUDE_TOKEN_FILE" --daemon-url "$CLIENT_DAEMON_URL")
    # A client-only install's hooks must reach the remote daemon with the
    # operator's file, whatever an earlier local install left there.
    [ -z "${CLIENT_ONLY:-}" ] || settings_args+=(--replace)
    settings_output=$(native_helper "${settings_args[@]}") || true
    case "$settings_output" in
        *'"updated"'*)
            if [ -n "${CLIENT_ONLY:-}" ]; then
                settings_changed=$(printf '%s' "$settings_output" | sed -n 's/.*"changed": \[\([^]]*\)\].*/\1/p' | tr -d '"')
                settings_backup=$(printf '%s' "$settings_output" | sed -n 's/.*"backup": "\([^"]*\)".*/\1/p')
                step "Claude Code hooks: set ${settings_changed:-the daemon URL and token file} in ~/.claude/settings.json (env) for the daemon at $CLIENT_DAEMON_URL${settings_backup:+ (backup: $settings_backup)}."
            else
                step "Claude Code plugin hooks: PSEUDOLIFE_MCP_TOKEN_FILE set in ~/.claude/settings.json (env)."
            fi ;;
        *'"kept"'*|*'"unchanged"'*) ;;
        # Another entry of Claude Code works with the login in the settings.
        *'"held"'*) echo "WARNING: $(printf '%s' "$settings_output" | native_helper json-field recovery)." >&2 ;;
        *) CLIENT_HOOK_SETTINGS_WARNING="Hook credentials were not written. Set the daemon URL and token file in the env block of $claude_hook_settings as shown above."
           echo "WARNING: could not give the Claude Code hooks the token file ($settings_output). Set PSEUDOLIFE_MCP_TOKEN_FILE=$CLAUDE_TOKEN_FILE and PSEUDOLIFE_MCP_DAEMON_URL=$CLIENT_DAEMON_URL in the env block of $claude_hook_settings." >&2 ;;
    esac
fi
# <<< client token files <<<
# >>> client registrations >>>
for selected_client in $CLIENTS; do
    SHIM_GONE=""
    [ -z "$(client_setup_failure "$selected_client")" ] || continue
    case "$selected_client" in claude|codex|gemini)
        if ! command -v "$selected_client" >/dev/null 2>&1; then
            warn_client_failure "$selected_client" "The $selected_client CLI is not on PATH. Install it and rerun, or drop it from --client."
            continue
        fi ;;
    esac
    if [ "$selected_client" = antigravity ]; then
        if [ "$TRANSPORT" != shim ]; then
            warn_client_failure antigravity "Google Antigravity needs the shim transport: rerun with --transport shim."
            continue
        fi
        if ! antigravity_here asked || ! mkdir -p "$HOME/.gemini/config"; then
            warn_client_failure antigravity "Open Antigravity once, or create the folder ~/.gemini/config yourself, then rerun."
            continue
        fi
        ensure_shim
        if [ -z "$SHIM_OK" ] || [ -z "$SHIM_PATH" ]; then
            warn_client_failure antigravity "Fix the shim installation above and rerun."
            continue
        fi
        ag_args=(credentials antigravity --config "$HOME/.gemini/config/mcp_config.json" --daemon-url "$CLIENT_DAEMON_URL" --command "$SHIM_PATH")
        if [ -n "${CLIENT_ONLY:-}" ]; then
            ag_args+=(--token-file "$TOKEN_FILE")
        else
            # An entry that names a bank already keeps it.
            ag_token_file="$(client_token_file antigravity)"
            if [ -z "$ag_token_file" ] && client_requires_bearer; then
                warn_client_failure antigravity "The daemon requires a bearer token, and the client credential file could not be prepared. Repair its credential setup and rerun the installer."
                continue
            fi
            ag_args+=(--token-file "$ag_token_file" --keep)
        fi
        if ag_report=$(native_helper "${ag_args[@]}"); then
            ag_status="$(printf '%s' "$ag_report" | native_helper json-field status)"
            step "Google Antigravity: $ag_status"
            ANTIGRAVITY_T3_NOTES="$(antigravity_t3_notes "$ag_status")"
        else
            ag_why=$(printf '%s' "$ag_report" | native_helper json-field recovery) || ag_why=""
            case "$ag_why" in "Custom entry preserved. Nothing to do if "*)
                # An entry of the user's own, which may well work.
                ANTIGRAVITY_NOTE="$ag_why"
                echo "WARNING: Google Antigravity: $ag_why" >&2
                continue ;;
            esac
            warn_client_failure antigravity "${ag_why:-The native client stopped before it could report. Check ~/.gemini/config/mcp_config.json, then rerun.}"
        fi
        continue
    fi
    if [ "$selected_client" = claude-desktop ]; then
        # No `mcp add` CLI: the entry is merged into claude_desktop_config.json
        # by the native client's installer step (absolute shim path — Desktop's
        # sanitized PATH omits pipx/venv bin dirs; token FILE when gated). It is
        # named pseudolife-desktop so Code-tab sessions keep their own
        # per-session pseudolife-memory server.
        if [ "$TRANSPORT" != "shim" ]; then
            echo "WARNING: Claude Desktop needs the stdio shim (its connector dialog rejects plain-http URLs) — ignoring --transport http for it." >&2
        fi
        ensure_shim
        if [ -z "$SHIM_OK" ] || [ -z "$SHIM_PATH" ]; then
            warn_client_failure claude-desktop "pseudolife-mcp shim installation did not yield a usable executable — Claude Desktop not wired. Re-run once the native client installs."
            continue
        fi
        token_source=""
        tokens_source=""
        desktop_args=(--command "$SHIM_PATH" --writer-id claude-desktop)
        if [ -n "${CLIENT_ONLY:-}" ]; then
            # The operator's file as it is: a remote daemon's token is never copied.
            desktop_args+=(--daemon-url "$CLIENT_DAEMON_URL" --token-file "$TOKEN_FILE")
        else
            desktop_args+=(--daemon-url "$CLIENT_DAEMON_URL")
            # The token value rides a process-scoped env var the registrar
            # reads by NAME — never a command-line argument, never printed.
            token_source="$(desktop_token_source)"
            tokens_source="$(desktop_tokens_source)"
            if [ -n "${PSEUDOLIFE_MCP_TOKEN_FILE:-}" ]; then
                desktop_args+=(--token-file "$PSEUDOLIFE_MCP_TOKEN_FILE")
                if [ -n "$token_source" ]; then
                    desktop_args+=(--token-from-env PSEUDOLIFE_INSTALLER_TOKEN)
                elif [ -n "$tokens_source" ]; then
                    desktop_args+=(--tokens-from-env PSEUDOLIFE_INSTALLER_TOKENS)
                fi
            else
                desktop_args+=(--own-bank)
            fi
        fi
        if PSEUDOLIFE_INSTALLER_TOKEN="$token_source" \
                PSEUDOLIFE_INSTALLER_TOKENS="$tokens_source" \
                native_helper claude-desktop "${desktop_args[@]}"; then
            MCP_CLAUDE_DESKTOP=shim-env
        else
            warn_client_failure claude-desktop "Claude Desktop registration failed (exit $?). Fix the error above and rerun the installer."
        fi
        if [ "$MCP_CLAUDE_DESKTOP" = shim-env ]; then
            step "Wired into Claude Desktop as pseudolife-desktop via the pseudolife-mcp shim (claude_desktop_config.json) — fully quit and relaunch Desktop to load it."
        fi
        continue
    fi
    if [ "$selected_client" = generic ]; then
        echo ""
        step "Other MCP-capable agents — paste-ready config:"
        echo ""
        show_generic_snippets
        echo ""
        if [ -n "${CLIENT_ONLY:-}" ]; then
            echo "  This daemon is remote: use the stdio shape, with"
            echo "  \"PSEUDOLIFE_MCP_DAEMON_URL\": \"$CLIENT_DAEMON_URL\" and"
            echo "  \"PSEUDOLIFE_MCP_TOKEN_FILE\": \"$TOKEN_FILE\" added to its env"
            echo "  (the HTTP shape cannot carry the token)."
            echo ""
        fi
        continue
    fi
    if [ "$selected_client" = codex ]; then
        if [ -n "$CODEX_CREDENTIAL_BOOTSTRAP_FAILED" ]; then
            record_client_failure codex "$CODEX_CREDENTIAL_FAILURE"
            echo "WARNING: Codex MCP registration was skipped because credential setup failed." >&2
            continue
        elif [ -n "${CLIENT_ONLY:-}" ] && [ -z "$CODEX_CREDENTIAL_FILE" ]; then
            # Without it Codex would reach whatever daemon its defaults name.
            warn_client_failure codex "Codex was not registered: credential setup for the daemon at $CLIENT_DAEMON_URL did not produce a token file. Fix the error above and rerun the installer."
            continue
        elif existing_codex=$(codex mcp get pseudolife-memory 2>/dev/null); then
            existing_codex_guard=$(codex mcp get pseudolife-memory --json 2>/dev/null || printf '%s' "$existing_codex")
            codex_guard_unverified=""
            if [ "$TRANSPORT" = "shim" ] && ! registration_is_http "$existing_codex_guard" && ! registration_is_http "$existing_codex"; then
                if ! no_spawn_guard_is_enabled "$existing_codex_guard"; then
                    codex_guard_unverified=1
                fi
                managed_registered_shim=""
                bare_registered_shim=""
                registered_shim=$(registered_stdio_command "$existing_codex")
                if printf '%s' "$registered_shim" | grep -Eqi '^pseudolife-mcp(\.exe)?$'; then
                    managed_registered_shim=1; bare_registered_shim=1
                elif resolve_installed_shim; then
                    if [ -n "$registered_shim" ] && command -v cygpath >/dev/null 2>&1; then
                        registered_shim=$(cygpath -aw "$registered_shim" 2>/dev/null || printf '%s' "$registered_shim")
                        managed_shim=$(cygpath -aw "$SHIM_PATH" 2>/dev/null || printf '%s' "$SHIM_PATH")
                    else
                        managed_shim="$SHIM_PATH"
                    fi
                    if [ -n "$registered_shim" ] && [ "$registered_shim" = "$managed_shim" ]; then managed_registered_shim=1; fi
                fi
                if [ -z "$managed_registered_shim" ] && shim_registration_migrates codex; then
                    if [ "$SHIM_MIGRATED" = current ]; then
                        step "Codex registration preserved; it already runs the native client."
                        MCP_CODEX=present-current
                    else
                        step "Codex registration moved to the shim launcher; the native client is installed."
                        MCP_CODEX=present-migrated
                    fi
                elif [ -n "$managed_registered_shim" ]; then
                    ensure_shim
                    if [ -n "$SHIM_OK" ]; then
                        if [ -n "${SHIM_HELD:-}" ]; then
                            warn_client_failure codex "the existing Codex registration was preserved, but its pseudolife-mcp shim was not upgraded — see the warning above."
                        elif [ -z "$bare_registered_shim" ]; then
                            # a pipx or pip launcher registration moves to the native launcher
                            if [ "${SHIM_MANAGER_KIND:-}" != runtime ]; then
                                step "Codex registration preserved; it runs the native client installed from this release."
                                MCP_CODEX=present-upgraded
                            elif shim_registration_migrates codex "$registered_shim"; then
                                if [ "$SHIM_MIGRATED" = current ]; then
                                    step "Codex registration preserved; it already runs the native client."
                                    MCP_CODEX=present-current
                                else
                                    step "Codex registration moved to the shim launcher; the native client is installed."
                                    MCP_CODEX=present-upgraded
                                fi
                            else
                                warn_client_failure codex "the Codex registration still names $registered_shim, which nothing upgrades any more: the native client was installed but the registration could not be moved to it (see above). Move it by hand: \"$SHIM_PATH\" installer migrate-registrations --client codex"
                            fi
                        elif shim_registration_migrates codex; then
                            if [ "$SHIM_MIGRATED" = current ]; then
                                step "Codex registration preserved; it already runs the native client."
                                MCP_CODEX=present-current
                            else
                                step "Codex registration moved from bare pseudolife-mcp to the shim launcher; the native client is installed."
                                MCP_CODEX=present-upgraded
                            fi
                        else
                        resolved_shim=$(command -v pseudolife-mcp 2>/dev/null || true)
                        installed_shim="$SHIM_PATH"
                        if command -v cygpath >/dev/null 2>&1; then
                            resolved_shim=$(cygpath -aw "$resolved_shim" 2>/dev/null || printf '%s' "$resolved_shim")
                            installed_shim=$(cygpath -aw "$installed_shim" 2>/dev/null || printf '%s' "$installed_shim")
                        elif command -v readlink >/dev/null 2>&1; then
                            resolved_shim=$(readlink -f "$resolved_shim" 2>/dev/null || printf '%s' "$resolved_shim")
                            installed_shim=$(readlink -f "$installed_shim" 2>/dev/null || printf '%s' "$installed_shim")
                        fi
                        if [ -n "$resolved_shim" ] && [ "$resolved_shim" = "$installed_shim" ]; then
                            step "Codex registration preserved; it runs the native client installed from this release."
                            MCP_CODEX=present-upgraded
                        else
                            warn_client_failure codex "the existing Codex registration was preserved and the checkout shim installed, but bare pseudolife-mcp still resolves to a different executable. Remove the earlier pseudolife-mcp from PATH or put the installed scripts directory first, then re-run."
                        fi
                        fi
                    else
                        warn_client_failure codex "the existing Codex registration was preserved, but its pseudolife-mcp native client install failed — see the message above and re-run."
                    fi
                elif [ -n "${SHIM_GONE:-}" ]; then
                    warn_client_failure codex "$SHIM_GONE"
                else
                    echo "WARNING: the existing Codex stdio registration uses a custom registered command or interpreter; it was preserved and may need a separate update." >&2
                    MCP_CODEX=present-custom
                fi
                if [ -n "$codex_guard_unverified" ] && [ -z "${SHIM_GONE:-}" ]; then
                    warn_unverified_no_spawn_guard "Codex" "codex mcp get pseudolife-memory --json"
                    record_client_failure codex "The existing stdio registration has no verifiable no-spawn guard. Set PSEUDOLIFE_MCP_NO_SPAWN=1 in the existing entry, then rerun."
                fi
            else
                step "MCP server already wired into Codex — registration preserved."
                MCP_CODEX=present
            fi
            if client_requires_bearer && { registration_is_http "$existing_codex_guard" || registration_is_http "$existing_codex"; }; then
                check_client_http_auth codex existing
            fi
            CODEX_RUNTIME_DEFAULTS=preserved
        elif [ "$TRANSPORT" = "shim" ]; then
            ensure_shim
            if [ -n "$SHIM_OK" ]; then
                env_flag="$(cli_env_flag codex)"
                if [ -n "$env_flag" ]; then
                    # Name first, env after — the documented codex form
                    # (an env flag directly before the name risks the
                    # variadic-option parse that breaks claude's CLI).
                    # PSEUDOLIFE_MCP_NO_SPAWN: Docker-tier install — the
                    # shim must wait for the compose container, never spawn
                    # a host-side fallback that can win the port-bind race
                    # against a still-booting Docker and shadow the real
                    # bank (2026-08-29 incident). Flag repeated per pair:
                    # codex's --env takes one KEY=VALUE per occurrence.
                    if [ -n "$CODEX_CONNECTION_CONFIGURED" ] && [ -n "$CODEX_CREDENTIAL_FILE" ]; then
                        register_client codex shim-env pseudolife-memory "$env_flag" PSEUDOLIFE_WRITER_ID=codex "$env_flag" PSEUDOLIFE_MCP_NO_SPAWN=1 "$env_flag" "PSEUDOLIFE_MCP_DAEMON_URL=$CODEX_CREDENTIAL_URL" "$env_flag" "PSEUDOLIFE_MCP_TOKEN_FILE=$CODEX_CREDENTIAL_FILE" -- "$SHIM_PATH"
                    elif [ -n "$CODEX_CONNECTION_CONFIGURED" ]; then
                        register_client codex shim-env pseudolife-memory "$env_flag" PSEUDOLIFE_WRITER_ID=codex "$env_flag" PSEUDOLIFE_MCP_NO_SPAWN=1 "$env_flag" "PSEUDOLIFE_MCP_DAEMON_URL=$CODEX_CREDENTIAL_URL" -- "$SHIM_PATH"
                    else
                        register_client codex shim-env pseudolife-memory "$env_flag" PSEUDOLIFE_WRITER_ID=codex "$env_flag" PSEUDOLIFE_MCP_NO_SPAWN=1 -- "$SHIM_PATH"
                    fi
                    if [ "$MCP_CODEX" = shim-env ]; then configure_codex_runtime_defaults; fi
                else
                    warn_client_failure codex "this Codex CLI has no env flag; the stdio registration was skipped because PSEUDOLIFE_MCP_NO_SPAWN=1 cannot be guaranteed."
                fi
                if [ "$MCP_CODEX" = shim-env ]; then
                    step "Wired into Codex via the pseudolife-mcp shim — per-session identity (a Codex session no longer inherits a concurrent Claude session's episode)."
                fi
            else
                if [ -n "$CODEX_CREDENTIAL_FILE" ] || [ -n "${CLIENT_ONLY:-}" ]; then
                    warn_client_failure codex "Codex authentication requires the stdio shim. HTTP fallback was not registered. Fix the native client install (see above), then rerun the installer."
                else
                    if ! client_requires_bearer; then
                        echo "WARNING: shim unavailable for Codex (see warnings above) — falling back to HTTP." >&2
                        echo "  Without the shim, a Codex session running beside a Claude Code session shares its episode identity." >&2
                    fi
                    codex_http_url="${CODEX_CREDENTIAL_URL:-http://127.0.0.1:8765}/mcp"
                    register_client codex http pseudolife-memory --url "$codex_http_url"
                    if [ "$MCP_CODEX" = http ]; then
                        step "Wired into Codex (codex mcp add, HTTP fallback)."
                        configure_codex_runtime_defaults
                    fi
                fi
            fi
        else
            if [ -n "$CODEX_CREDENTIAL_FILE" ] || [ -n "${CLIENT_ONLY:-}" ]; then
                warn_client_failure codex "Codex authentication requires the stdio shim. HTTP transport was not registered. Rerun the installer with --transport shim."
            else
                register_client codex http pseudolife-memory --url http://127.0.0.1:8765/mcp
                # As install-native.ps1 does: the runtime defaults, and the
                # memory_message approval the hook step deferred (#1903).
                if [ "$MCP_CODEX" = http ]; then
                    step "Wired into Codex (codex mcp add, HTTP)."
                    configure_codex_runtime_defaults
                fi
            fi
        fi
    elif [ "$selected_client" = gemini ]; then
        # The client reads the entry in Gemini's own settings file. The text
        # of `gemini mcp list` decides nothing: it went from stdout to stderr
        # once, and `gemini mcp add` replaces an entry without asking, so only
        # a file that certainly has none gets one (issue #2789).
        GEMINI_SETTINGS_FILE="${GEMINI_CLI_HOME:-~}/.gemini/settings.json"
        gemini_settings_check=$(native_helper credentials gemini-guard --daemon-url "$CLIENT_DAEMON_URL") || gemini_settings_check=""
        gemini_entry=$(native_helper json-field entry <<< "$gemini_settings_check" 2>/dev/null) || gemini_entry=""
        if [ "$gemini_entry" = stdio ] || [ "$gemini_entry" = http ]; then
            gemini_guard_unverified=""
            gemini_credential=""
            gemini_bank=$(native_helper json-field bank <<< "$gemini_settings_check" 2>/dev/null) || gemini_bank=""
            if [ "$TRANSPORT" = "shim" ] && [ "$gemini_entry" = stdio ]; then
                # Distinguish "missing guard" from "cannot be read".
                gemini_guard_status=$(native_helper json-field status <<< "$gemini_settings_check" 2>/dev/null) || gemini_guard_status=""
                gemini_credential=$(native_helper json-field credential <<< "$gemini_settings_check" 2>/dev/null) || gemini_credential=""
                gemini_command=$(native_helper json-field command <<< "$gemini_settings_check" 2>/dev/null) || gemini_command=""
                case "$gemini_guard_status" in
                    enabled) ;;
                    absent) gemini_guard_unverified=1 ;;
                    *)
                        GEMINI_GUARD_WARNING=1
                        echo "WARNING: The existing Gemini CLI stdio guard was not verified. Check the pseudolife-memory entry in $GEMINI_SETTINGS_FILE." >&2 ;;
                esac
                managed_registered_shim=""
                bare_registered_shim=""
                # Set here, not left from the Codex branch: the warning below
                # names it, and the installer runs under set -u.
                registered_shim=""
                if printf '%s' "$gemini_command" | grep -Eqi '^pseudolife-mcp(\.exe)?$'; then
                    managed_registered_shim=1; bare_registered_shim=1
                    registered_shim=pseudolife-mcp
                elif resolve_installed_shim && [ "$gemini_command" = "$SHIM_PATH" ]; then
                    managed_registered_shim=1
                    registered_shim=$SHIM_PATH
                fi
                if [ -z "$managed_registered_shim" ] && shim_registration_migrates gemini; then
                    if [ "$SHIM_MIGRATED" = current ]; then
                        step "Gemini CLI registration preserved; it already runs the native client."
                        MCP_GEMINI=present-current
                    else
                        step "Gemini CLI registration moved to the shim launcher; the native client is installed."
                        MCP_GEMINI=present-migrated
                    fi
                elif [ -n "$managed_registered_shim" ]; then
                    ensure_shim
                    if [ -n "$SHIM_OK" ]; then
                        if [ -n "${SHIM_HELD:-}" ]; then
                            warn_client_failure gemini "the existing Gemini CLI registration was preserved, but its pseudolife-mcp shim was not upgraded — see the warning above."
                        elif [ -z "$bare_registered_shim" ]; then
                            # a pipx or pip launcher registration moves to the native launcher
                            if [ "${SHIM_MANAGER_KIND:-}" != runtime ]; then
                                step "Gemini CLI registration preserved; it runs the native client installed from this release."
                                MCP_GEMINI=present-upgraded
                            elif shim_registration_migrates gemini "$registered_shim"; then
                                if [ "$SHIM_MIGRATED" = current ]; then
                                    step "Gemini CLI registration preserved; it already runs the native client."
                                    MCP_GEMINI=present-current
                                else
                                    step "Gemini CLI registration moved to the shim launcher; the native client is installed."
                                    MCP_GEMINI=present-upgraded
                                fi
                            else
                                # Only the native launcher itself reaches here
                                # (the bare command takes the branch below).
                                warn_client_failure gemini "the Gemini CLI registration names the native launcher $registered_shim, but the native client could not confirm it (see above), so the registration was left as it is. Check it with \"$SHIM_PATH\" installer migrate-registrations --client gemini, then rerun the installer."
                            fi
                        elif shim_registration_migrates gemini; then
                            if [ "$SHIM_MIGRATED" = current ]; then
                                step "Gemini CLI registration preserved; it already runs the native client."
                                MCP_GEMINI=present-current
                            else
                                step "Gemini CLI registration moved from bare pseudolife-mcp to the shim launcher; the native client is installed."
                                MCP_GEMINI=present-upgraded
                            fi
                        else
                        resolved_shim=$(command -v pseudolife-mcp 2>/dev/null || true)
                        installed_shim="$SHIM_PATH"
                        if command -v cygpath >/dev/null 2>&1; then
                            resolved_shim=$(cygpath -aw "$resolved_shim" 2>/dev/null || printf '%s' "$resolved_shim")
                            installed_shim=$(cygpath -aw "$installed_shim" 2>/dev/null || printf '%s' "$installed_shim")
                        elif command -v readlink >/dev/null 2>&1; then
                            resolved_shim=$(readlink -f "$resolved_shim" 2>/dev/null || printf '%s' "$resolved_shim")
                            installed_shim=$(readlink -f "$installed_shim" 2>/dev/null || printf '%s' "$installed_shim")
                        fi
                        if [ -n "$resolved_shim" ] && [ "$resolved_shim" = "$installed_shim" ]; then
                            step "Gemini CLI registration preserved; it runs the native client installed from this release."
                            MCP_GEMINI=present-upgraded
                        else
                            warn_client_failure gemini "the existing Gemini CLI registration was preserved and the checkout shim installed, but bare pseudolife-mcp still resolves to a different executable. Remove the earlier pseudolife-mcp from PATH or put the installed scripts directory first, then re-run."
                        fi
                        fi
                    else
                        warn_client_failure gemini "the existing Gemini CLI registration was preserved, but its pseudolife-mcp native client install failed — see the message above and re-run."
                    fi
                elif [ -n "${SHIM_GONE:-}" ]; then
                    warn_client_failure gemini "$SHIM_GONE"
                else
                    echo "WARNING: the existing Gemini CLI stdio registration uses a custom registered command or interpreter; it was preserved and may need a separate update." >&2
                    MCP_GEMINI=present-custom
                fi
                if [ -n "$gemini_guard_unverified" ] && [ -z "${SHIM_GONE:-}" ]; then
                    warn_unverified_no_spawn_guard "Gemini CLI" "the pseudolife-memory entry in $GEMINI_SETTINGS_FILE"
                    record_client_failure gemini "The existing stdio registration has no verifiable no-spawn guard. Set PSEUDOLIFE_MCP_NO_SPAWN=1 in the existing entry, then rerun."
                fi
            else
                step "MCP server already wired into Gemini CLI — registration preserved."
                MCP_GEMINI=present
            fi
            # As for Claude Code below: connect re-points an entry that it can
            # write; one that still names another daemon is left as it is.
            if [ -n "${CLIENT_ONLY:-}" ] && [ "$gemini_bank" != this ] && [ -z "$(client_setup_failure gemini)" ]; then
                if [ "$gemini_entry" = http ]; then
                    # One command: Gemini CLI swaps the entry in one step, and
                    # a rerun would refuse a pairing code that is spent.
                    printf -v gemini_swap ' %q' -e "PSEUDOLIFE_MCP_TOKEN_FILE=${GEMINI_TOKEN_FILE:-}" -e "PSEUDOLIFE_MCP_DAEMON_URL=$CLIENT_DAEMON_URL" pseudolife-memory "${SHIM_PATH:-pseudolife-mcp}"
                    warn_client_failure gemini "The existing Gemini CLI registration is an HTTP one for another address than $CLIENT_DAEMON_URL and was left as it is. To replace it with one for that daemon, run: gemini mcp add -s user -e PSEUDOLIFE_WRITER_ID=gemini -e PSEUDOLIFE_MCP_NO_SPAWN=1$gemini_swap"
                    continue
                fi
                warn_client_failure gemini "The existing Gemini CLI registration does not name the daemon at $CLIENT_DAEMON_URL and was left as it is. Edit it in place in $GEMINI_SETTINGS_FILE and set PSEUDOLIFE_MCP_DAEMON_URL=$CLIENT_DAEMON_URL and PSEUDOLIFE_MCP_TOKEN_FILE=${GEMINI_TOKEN_FILE:-}."
                continue
            fi
            if client_requires_bearer && [ "$gemini_entry" = http ]; then
                check_client_http_auth gemini existing
                continue
            fi
            case " ${CONNECTED_CLIENTS:-} " in *" gemini "*) gemini_connected=1 ;; *) gemini_connected="" ;; esac
            if client_requires_bearer && [ -z "$gemini_connected" ] && [ -z "$(client_setup_failure gemini)" ]; then
                # An entry at another bank keeps that bank's rules.
                if [ "$gemini_credential" = missing ] && [ "$gemini_bank" != other ] && [ -z "${PSEUDOLIFE_MCP_TOKEN:-}${PSEUDOLIFE_MCP_TOKEN_FILE:-}" ]; then
                    warn_client_failure gemini "The daemon requires a bearer token, and the existing Gemini CLI stdio entry has no credential in its settings or this launch environment. Set PSEUDOLIFE_MCP_TOKEN_FILE in $GEMINI_SETTINGS_FILE to a valid token file, then rerun."
                elif [ -z "$gemini_credential" ] && [ -n "${GEMINI_TOKEN_FILE:-}" ]; then
                    GEMINI_CREDENTIAL_WARNING="The daemon requires a bearer token. Verify the existing Gemini CLI registration. Edit it in place in $GEMINI_SETTINGS_FILE and set PSEUDOLIFE_MCP_TOKEN_FILE=$GEMINI_TOKEN_FILE if it has no credential."
                    printf 'WARNING: %s\n' "$GEMINI_CREDENTIAL_WARNING" >&2
                fi
            fi
        elif [ "$gemini_entry" != none ]; then
            gemini_recovery=$(native_helper json-field recovery <<< "$gemini_settings_check" 2>/dev/null) || gemini_recovery=""
            [ -n "$gemini_recovery" ] || gemini_recovery="The native client could not read the settings file of Gemini CLI, so it was left as it is. Rerun the installer."
            warn_client_failure gemini "$gemini_recovery"
        elif [ "$TRANSPORT" = "shim" ]; then
            ensure_shim
            if [ -n "$SHIM_OK" ]; then
                # Probe gemini's own spelling (`-e, --env`): the command
                # below emits the short form, so a help listing only `-e`
                # must still count as env support (cli_env_flag greps
                # `--env` alone, which is claude/codex's spelling).
                env_flag=""
                if gemini mcp add --help 2>/dev/null | grep -q -- '--env\|-e,'; then
                    env_flag="-e"
                fi
                if [ -n "$env_flag" ]; then
                    # -e repeated per pair (one KEY=VALUE each, verified on
                    # gemini CLI 0.57.0); PSEUDOLIFE_MCP_NO_SPAWN carries
                    # the same Docker-tier no-spawn guard as the claude and
                    # codex registrations (2026-08-29 incident).
                    if [ -n "${GEMINI_TOKEN_FILE:-}" ]; then
                        register_client gemini shim-env -s user -e PSEUDOLIFE_WRITER_ID=gemini -e PSEUDOLIFE_MCP_NO_SPAWN=1 -e "PSEUDOLIFE_MCP_TOKEN_FILE=$GEMINI_TOKEN_FILE" -e "PSEUDOLIFE_MCP_DAEMON_URL=$CLIENT_DAEMON_URL" pseudolife-memory "$SHIM_PATH"
                    else
                        register_client gemini shim-env -s user -e PSEUDOLIFE_WRITER_ID=gemini -e PSEUDOLIFE_MCP_NO_SPAWN=1 pseudolife-memory "$SHIM_PATH"
                    fi
                else
                    warn_client_failure gemini "this Gemini CLI has no env flag; the stdio registration was skipped because PSEUDOLIFE_MCP_NO_SPAWN=1 cannot be guaranteed."
                fi
                if [ "$MCP_GEMINI" = shim-env ]; then
                    step "Wired into Gemini CLI via the pseudolife-mcp shim — per-session identity."
                fi
            elif [ -n "${CLIENT_ONLY:-}" ]; then
                warn_client_failure gemini "shim unavailable for Gemini CLI (see warnings above), and a remote daemon needs it: an HTTP registration cannot carry the token file. Fix that and re-run."
            else
                if ! client_requires_bearer; then
                    echo "WARNING: shim unavailable for Gemini CLI (see warnings above) — falling back to HTTP." >&2
                fi
                register_client gemini http -s user -t http pseudolife-memory http://127.0.0.1:8765/mcp
                if [ "$MCP_GEMINI" = http ]; then step "Wired into Gemini CLI (gemini mcp add, HTTP fallback)."; fi
            fi
        else
            register_client gemini http -s user -t http pseudolife-memory http://127.0.0.1:8765/mcp
            if [ "$MCP_GEMINI" = http ]; then step "Wired into Gemini CLI (gemini mcp add, HTTP)."; fi
        fi
    elif existing_claude=$(claude mcp get pseudolife-memory 2>/dev/null); then
        claude_guard_unverified=""
        if [ "$TRANSPORT" = "shim" ] && ! registration_is_http "$existing_claude"; then
            if ! no_spawn_guard_is_enabled "$existing_claude"; then
                claude_guard_unverified=1
            fi
            managed_registered_shim=""
            bare_registered_shim=""
            registered_shim=$(registered_stdio_command "$existing_claude")
            if printf '%s' "$registered_shim" | grep -Eqi '^pseudolife-mcp(\.exe)?$'; then
                managed_registered_shim=1; bare_registered_shim=1
            elif resolve_installed_shim; then
                if [ -n "$registered_shim" ] && command -v cygpath >/dev/null 2>&1; then
                    registered_shim=$(cygpath -aw "$registered_shim" 2>/dev/null || printf '%s' "$registered_shim")
                    managed_shim=$(cygpath -aw "$SHIM_PATH" 2>/dev/null || printf '%s' "$SHIM_PATH")
                else
                    managed_shim="$SHIM_PATH"
                fi
                if [ -n "$registered_shim" ] && [ "$registered_shim" = "$managed_shim" ]; then managed_registered_shim=1; fi
            fi
            if [ -z "$managed_registered_shim" ] && shim_registration_migrates claude-code; then
                if [ "$SHIM_MIGRATED" = current ]; then
                    step "Claude Code registration preserved; it already runs the native client."
                    MCP_CLAUDE=present-current
                else
                    step "Claude Code registration moved to the shim launcher; the native client is installed."
                    MCP_CLAUDE=present-migrated
                fi
            elif [ -n "$managed_registered_shim" ]; then
                ensure_shim
                if [ -n "$SHIM_OK" ]; then
                    if [ -n "${SHIM_HELD:-}" ]; then
                        warn_client_failure claude "the existing Claude Code registration was preserved, but its pseudolife-mcp shim was not upgraded — see the warning above."
                    elif [ -z "$bare_registered_shim" ]; then
                        # a pipx or pip launcher registration moves to the native launcher
                        if [ "${SHIM_MANAGER_KIND:-}" != runtime ]; then
                            step "Claude Code registration preserved; it runs the native client installed from this release."
                            MCP_CLAUDE=present-upgraded
                        elif shim_registration_migrates claude-code "$registered_shim"; then
                            if [ "$SHIM_MIGRATED" = current ]; then
                                step "Claude Code registration preserved; it already runs the native client."
                                MCP_CLAUDE=present-current
                            else
                                step "Claude Code registration moved to the shim launcher; the native client is installed."
                                MCP_CLAUDE=present-upgraded
                            fi
                        else
                            warn_client_failure claude "the Claude Code registration still names $registered_shim, which nothing upgrades any more: the native client was installed but the registration could not be moved to it (see above). Move it by hand: \"$SHIM_PATH\" installer migrate-registrations --client claude-code"
                        fi
                    elif shim_registration_migrates claude-code; then
                        if [ "$SHIM_MIGRATED" = current ]; then
                            step "Claude Code registration preserved; it already runs the native client."
                            MCP_CLAUDE=present-current
                        else
                            step "Claude Code registration moved from bare pseudolife-mcp to the shim launcher; the native client is installed."
                            MCP_CLAUDE=present-upgraded
                        fi
                    else
                    resolved_shim=$(command -v pseudolife-mcp 2>/dev/null || true)
                    installed_shim="$SHIM_PATH"
                    if command -v cygpath >/dev/null 2>&1; then
                        resolved_shim=$(cygpath -aw "$resolved_shim" 2>/dev/null || printf '%s' "$resolved_shim")
                        installed_shim=$(cygpath -aw "$installed_shim" 2>/dev/null || printf '%s' "$installed_shim")
                    elif command -v readlink >/dev/null 2>&1; then
                        resolved_shim=$(readlink -f "$resolved_shim" 2>/dev/null || printf '%s' "$resolved_shim")
                        installed_shim=$(readlink -f "$installed_shim" 2>/dev/null || printf '%s' "$installed_shim")
                    fi
                    if [ -n "$resolved_shim" ] && [ "$resolved_shim" = "$installed_shim" ]; then
                        step "Claude Code registration preserved; it runs the native client installed from this release."
                        MCP_CLAUDE=present-upgraded
                    else
                        warn_client_failure claude "the existing Claude Code registration was preserved and the checkout shim installed, but bare pseudolife-mcp still resolves to a different executable. Remove the earlier pseudolife-mcp from PATH or put the installed scripts directory first, then re-run."
                    fi
                    fi
                else
                    warn_client_failure claude "the existing Claude Code registration was preserved, but its pseudolife-mcp native client install failed — see the message above and re-run."
                fi
            elif [ -n "${SHIM_GONE:-}" ]; then
                warn_client_failure claude "$SHIM_GONE"
                continue
            else
                echo "WARNING: the existing Claude Code stdio registration uses a custom registered command or interpreter; it was preserved and may need a separate update." >&2
                MCP_CLAUDE=present-custom
            fi
            if [ -n "$claude_guard_unverified" ]; then
                warn_unverified_no_spawn_guard "Claude Code" "claude mcp get pseudolife-memory"
                record_client_failure claude "The existing stdio registration has no verifiable no-spawn guard. Set PSEUDOLIFE_MCP_NO_SPAWN=1 in the existing entry, then rerun."
            fi
        else
            step "MCP server already wired into Claude Code — registration preserved."
            MCP_CLAUDE=present
        fi
        if client_requires_bearer && registration_is_http "$existing_claude"; then
            check_client_http_auth claude existing
            continue
        fi
        # An install from before the board token: the upgraded shim reads a
        # token file, so add it, the daemon URL and the state directory to
        # the registration in place (never a remove and re-add), keeping any
        # credential it already has. Anything else gets the manual fix.
        claude_credential_ok=""
        if { [ "$MCP_CLAUDE" = present-upgraded ] || [ "$MCP_CLAUDE" = present-migrated ] || [ "$MCP_CLAUDE" = present-current ]; } && [ -n "${CLAUDE_TOKEN_FILE:-}" ]; then
            claude_env_output=$(native_helper credentials registration-env \
                --config "$CLAUDE_JSON" \
                --set "PSEUDOLIFE_MCP_TOKEN_FILE=$CLAUDE_TOKEN_FILE" \
                --set "PSEUDOLIFE_MCP_DAEMON_URL=$CLIENT_DAEMON_URL" \
                --set "PSEUDOLIFE_AGENT_STATE_DIR=$CLAUDE_AGENT_STATE_DIR") || true
            case "$claude_env_output" in
                *'"updated"'*)
                    claude_credential_ok=1
                    step "Claude Code registration: added the board token file, daemon URL and state directory in place. Restart Claude Code sessions to load them." ;;
                *'"unchanged"'*) claude_credential_ok=1 ;;
            esac
        fi
        if [ -z "$claude_credential_ok" ] && [ -n "${CLAUDE_TOKEN_FILE:-}" ] &&
                ! printf '%s\n' "$existing_claude" | grep -q 'PSEUDOLIFE_MCP_TOKEN'; then
            warn_client_failure claude "The daemon requires a bearer token, but the existing Claude Code registration carries none. Set PSEUDOLIFE_MCP_TOKEN_FILE=$CLAUDE_TOKEN_FILE in its stdio registration, then rerun."
        fi
        # pseudolife-mcp connect (the client-only connect block) re-pointed
        # an existing registration already; one still naming another daemon
        # is one it could not write (a project scope, an HTTP entry), or
        # connect did not run (a shim from before it).
        # Captured, then matched: a `grep -q` that exits early under
        # pipefail would read the CLI's SIGPIPE as a mismatch.
        if [ -n "${CLIENT_ONLY:-}" ]; then
            claude_registration_now=$(claude mcp get pseudolife-memory 2>/dev/null || true)
            claude_registration_now=$(printf '%s\n' "$claude_registration_now" |
                native_helper credentials names-address --daemon-url "$CLIENT_DAEMON_URL") || true
            case "$claude_registration_now" in *'"named"'*) ;; *)
                if client_connect_checked claude; then
                    warn_client_failure claude "The existing Claude Code registration does not name the daemon at $CLIENT_DAEMON_URL, and pseudolife-mcp connect did not re-point it (see its lines above for why). Set PSEUDOLIFE_MCP_DAEMON_URL=$CLIENT_DAEMON_URL and PSEUDOLIFE_MCP_TOKEN_FILE=$CLAUDE_TOKEN_FILE in the entry it names."
                else
                    warn_client_failure claude "The existing Claude Code registration does not name the daemon at $CLIENT_DAEMON_URL. Edit it in place and set PSEUDOLIFE_MCP_DAEMON_URL=$CLIENT_DAEMON_URL and PSEUDOLIFE_MCP_TOKEN_FILE=$CLAUDE_TOKEN_FILE."
                fi ;;
            esac
        fi
    elif [ "$TRANSPORT" = "shim" ]; then
        ensure_shim
        if [ -n "$SHIM_OK" ]; then
            env_flag="$(cli_env_flag claude)"
            if [ -n "$env_flag" ]; then
                # --env is variadic and must come AFTER the server name:
                # placed earlier it swallows the name as another KEY=value
                # pair and the whole add fails (verified against the claude
                # CLI 2026-08-29; the `--` separator ends the value list).
                # PSEUDOLIFE_MCP_NO_SPAWN: Docker-tier shims wait for the
                # compose daemon instead of spawning a fallback that can
                # shadow the real bank (see the Codex registration above).
                # With a token, the board credential rides along: the token
                # file (re-read per call), the daemon URL, and the state
                # directory that keeps a resumed session's board address.
                if [ -n "${CLAUDE_TOKEN_FILE:-}" ]; then
                    register_client claude shim-env --scope user pseudolife-memory "$env_flag" PSEUDOLIFE_WRITER_ID=claude-code PSEUDOLIFE_MCP_NO_SPAWN=1 "PSEUDOLIFE_MCP_TOKEN_FILE=$CLAUDE_TOKEN_FILE" "PSEUDOLIFE_MCP_DAEMON_URL=$CLIENT_DAEMON_URL" "PSEUDOLIFE_AGENT_STATE_DIR=$CLAUDE_AGENT_STATE_DIR" -- "$SHIM_PATH"
                else
                    register_client claude shim-env --scope user pseudolife-memory "$env_flag" PSEUDOLIFE_WRITER_ID=claude-code PSEUDOLIFE_MCP_NO_SPAWN=1 -- "$SHIM_PATH"
                fi
            else
                warn_client_failure claude "this Claude CLI has no env flag; the stdio registration was skipped because PSEUDOLIFE_MCP_NO_SPAWN=1 cannot be guaranteed."
            fi
            if [ "$MCP_CLAUDE" = shim-env ]; then
                step "Wired into Claude Code via the pseudolife-mcp shim — per-session identity (required for correct episodes with concurrent sessions)."
            fi
        elif [ -n "${CLIENT_ONLY:-}" ]; then
            warn_client_failure claude "the pseudolife-mcp shim is unavailable (see the message above), and a remote daemon needs it: an HTTP registration cannot carry the token file. Fix that and re-run."
        else
            if ! client_requires_bearer; then
                echo "WARNING: the pseudolife-mcp shim is unavailable: the native client install failed (see the message above)." >&2
                echo "  Without the shim, concurrent Claude Code sessions share one episode identity." >&2
                echo "  Re-run once that is fixed (the verified download is reused), or pass --transport http to silence this." >&2
            fi
            register_client claude http --transport http --scope user pseudolife-memory http://127.0.0.1:8765/mcp
            if [ "$MCP_CLAUDE" = http ]; then step "Wired into Claude Code via HTTP (fallback — shim tooling not found)."; fi
        fi
    else
        register_client claude http --transport http --scope user pseudolife-memory http://127.0.0.1:8765/mcp
        if [ "$MCP_CLAUDE" = http ]; then step "Wired into Claude Code via HTTP (--transport http)."; fi
    fi
done

# <<< client registrations <<<
# ── 12. health ─────────────────────────────────────────────────────────────
# >>> claude profile scope >>>
case "${MCP_CLAUDE:-}" in
    ""|skipped|failed) ;;
    *)
        echo "Claude Code user-profile MCP destination: ${CLAUDE_CONFIG_DIR:-$HOME}/.claude.json"
        echo "Project/local registrations may take precedence over this user-scope file."
        echo "MCP registration is per-profile; shared plugins or settings do not share memory tools."
        echo "To add another profile, rerun this installer with CLAUDE_CONFIG_DIR set to that profile's directory; unset CLAUDE_CONFIG_DIR for the default profile."
        ;;
esac
# <<< claude profile scope <<<

# >>> endpoint container probe >>>
# A server named on this machine's loopback is written as host.docker.internal
# (the extractor env block). Docker Desktop routes that name to this
# machine's loopback; Linux Docker Engine routes it to the docker bridge,
# where a server bound only to 127.0.0.1 is not listening (the same trap
# ops/install-shim-autostart.sh binds the Claude shim around). So once the
# daemon is up, the endpoint is asked from inside its container, the only
# place the answer means anything.
ENDPOINT_CONTAINER=""
ENDPOINT_FIX=""
container_http_probe() {  # status 0 when the daemon's container gets any HTTP answer from $1/models
    case "${COMPOSE_ENGINE:-python}" in
        python)
            docker exec pseudolife-mcp-daemon python -c 'import sys, urllib.error, urllib.request
try:
    urllib.request.urlopen(sys.argv[1] + "/models", timeout=10)
except urllib.error.HTTPError:
    pass' "$1" >/dev/null 2>&1 ;;
        # The Rust image has curl and no Python; without -f any HTTP status is 0.
        # No proxy: the daemon asks host.docker.internal without one too.
        *) docker exec pseudolife-mcp-daemon curl --noproxy '*' -s -o /dev/null --max-time 10 "$1/models" >/dev/null 2>&1 ;;
    esac
}
endpoint_container_probe() {
    case "$EXTRACTOR" in endpoint|endpoint-fallback) ;; *) return 0 ;; esac
    probe_url="$(extractor_container_url "$EXTRACTOR_URL")"
    [ "$probe_url" != "$EXTRACTOR_URL" ] || return 0
    if [ "$(uname -s 2>/dev/null)" = Linux ]; then
        step "Note: on Linux, host.docker.internal is the docker bridge address, so a server listening only on 127.0.0.1 is out of the daemon container's reach."
    fi
    # Any HTTP answer counts: a 401 or 404 still means the server is there.
    if container_http_probe "$probe_url"; then
        ENDPOINT_CONTAINER=reachable
        step "The daemon's container reaches the extractor endpoint at $probe_url."
    else
        ENDPOINT_CONTAINER=unreachable
        ENDPOINT_FIX="Make the server listen where the container can reach it, not only on 127.0.0.1; the warning above says how."
        if [ "$EXTRACTOR" = endpoint-fallback ]; then endpoint_until="dreams fall back to the sidecar"
        else endpoint_until="dreams pause"; fi
        echo "WARNING: the daemon's container cannot reach the extractor endpoint at $probe_url/models. A server on this machine must listen where the container can reach it, not only on 127.0.0.1: OLLAMA_HOST=0.0.0.0 (or the docker bridge address) for Ollama, llama-server --host <bridge address>, LM Studio's \"Serve on Local Network\". Restart the server so; the daemon retries every sweep, and until then $endpoint_until." >&2
    fi
}
# The CLI shim modes: on Linux the shim autostart binds the docker bridge
# address (ops/install-shim-autostart.sh), where a host firewall such as
# ufw drops the container's traffic by default, so the shim answers on this
# host while every dream pauses. Docker Desktop routes host.docker.internal
# to this machine's loopback, with no bridge firewall in between, so the
# shim is probed on Linux only.
ENDPOINT_WHAT="Extractor endpoint"
# ufw's own switch and policy, readable without root, unlike `ufw status`.
UFW_CONF=/etc/ufw/ufw.conf
UFW_DEFAULTS=/etc/default/ufw
docker_bridge_address() {
    ip -4 addr show docker0 2>/dev/null | sed -n 's/.*inet \([0-9.]*\).*/\1/p' | head -1 || true
}
# The subnet of the compose network the daemon sits on: the narrowest
# source a rule can name that outlives the daemon's recreation on update
# (only `down` drops the network, and `up` may then give it another one).
# Echoes nothing unless there is exactly one well-formed IPv4 subnet with a
# /8 to /32 prefix: a daemon on several networks, or a value such as
# 0.0.0.0/0, gets no rule offered rather than a guess or a wide one.
daemon_subnet() {
    docker inspect -f '{{range $k, $v := .NetworkSettings.Networks}}{{$k}} {{end}}' pseudolife-mcp-daemon 2>/dev/null \
        | tr ' ' '\n' | while IFS= read -r net; do
            [ -n "$net" ] || continue
            docker network inspect -f '{{range .IPAM.Config}}{{.Subnet}} {{end}}' "$net" 2>/dev/null || true
        done | tr ' ' '\n' | grep -E '^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+/[0-9]+$' \
        | awk -F'[./]' '$1 <= 255 && $2 <= 255 && $3 <= 255 && $4 <= 255 && $5 >= 8 && $5 <= 32 { n++; s = $0 }
            END { if (n == 1) print s }' || true
}
ufw_drops_input() {  # status 0 when ufw is on and drops what no rule allows
    grep -qs '^ENABLED=yes' "$UFW_CONF" || return 1
    ufw_policy="$(sed -n 's/^DEFAULT_INPUT_POLICY="\{0,1\}\([A-Z]*\).*/\1/p' "$UFW_DEFAULTS" 2>/dev/null | head -1 || true)"
    # DROP, REJECT, or a defaults file this user cannot read: ufw's default.
    [ "$ufw_policy" != ACCEPT ]
}
container_reaches_shim() {  # any HTTP answer counts, as for the endpoint
    container_http_probe "$1"
}
# A firewall rule is a persistent change the user did not choose by running
# the installer: asked once at a terminal, no by default, and never applied
# unattended unless --firewall-rule yes says so.
firewall_rule_wanted() {
    case "${FIREWALL_RULE:-ask}" in
        yes) return 0 ;;
        no) echo "  Not added (--firewall-rule no): run the command above when you want dreams to reach the shim."; return 1 ;;
    esac
    # The prompt goes to stderr, which stays the terminal when stdout is
    # captured; with no terminal on either side nothing is asked.
    if { [ -n "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] || [ ! -t 0 ]; } || [ ! -t 2 ]; then
        echo "  Not added (no terminal to ask on): run the command above, or re-run with --firewall-rule yes."
        return 1
    fi
    printf "Add this ufw rule now? It runs sudo and opens only port %s on %s to the daemon's network [y/N]: " "$SHIM_PORT" "$bridge" >&2
    firewall_reply=""
    IFS= read -r firewall_reply || firewall_reply=""
    case "$firewall_reply" in
        y|Y|yes|Yes|YES) return 0 ;;
    esac
    echo "  Not added: run the command above when you are ready."
    return 1
}
shim_container_probe() {
    [ -n "${claude_shim_mode:-}${codex_shim_mode:-}" ] || return 0
    [ "$(uname -s 2>/dev/null)" = Linux ] || return 0
    if [ -n "${claude_shim_mode:-}" ]; then
        shim_name="Claude shim"; shim_unit=pseudolife-sonnet-shim.service
    else
        shim_name="Codex shim"; shim_unit=pseudolife-codex-shim.service
    fi
    ENDPOINT_WHAT="Extractor shim"
    probe_url="http://host.docker.internal:$SHIM_PORT/v1"
    # The autostart unit started moments ago: give it a few tries.
    for attempt in 1 2 3; do
        if container_reaches_shim "$probe_url"; then
            ENDPOINT_CONTAINER=reachable
            step "The daemon's container reaches the $shim_name at $probe_url."
            return 0
        fi
        [ "$attempt" = 3 ] || sleep 2
    done
    ENDPOINT_CONTAINER=unreachable
    case "$EXTRACTOR" in *-fallback) shim_until="dreams fall back to the sidecar" ;; *) shim_until="dreams pause" ;; esac
    bridge="$(docker_bridge_address)"; bridge="${bridge:-172.17.0.1}"
    ENDPOINT_FIX="Check the shim: systemctl --user status $shim_unit."
    # Any HTTP answer counts, without -f: a shim whose CLI is signed out
    # serves /health as 503 but is up, and the firewall is still the cause.
    if ! curl --noproxy '*' -sS --max-time 5 -o /dev/null "http://$bridge:$SHIM_PORT/health" >/dev/null 2>&1; then
        echo "WARNING: the $shim_name is not answering at $bridge:$SHIM_PORT, so the daemon's container cannot reach it either. Check it: systemctl --user status $shim_unit (log: journalctl --user -u $shim_unit). The daemon retries every sweep, and until then $shim_until." >&2
        return 0
    fi
    ENDPOINT_FIX="Allow traffic from the docker networks to $bridge port $SHIM_PORT/tcp in this host's firewall; the warning above says more."
    if ! ufw_drops_input; then
        echo "WARNING: the $shim_name answers on this host at $bridge:$SHIM_PORT, but the daemon's container cannot reach it: a host firewall (nftables, firewalld or iptables rules) drops traffic from the docker networks to $bridge port $SHIM_PORT/tcp. Allow it; the daemon retries every sweep, and until then $shim_until." >&2
        return 0
    fi
    subnet="$(daemon_subnet)"
    if [ -z "$subnet" ]; then
        echo "WARNING: the $shim_name answers on this host at $bridge:$SHIM_PORT, but the daemon's container cannot reach it; ufw is enabled with a dropping input policy, the likely cause. The daemon's network subnet could not be read as one IPv4 network, so no rule is offered. Find it with docker network inspect pseudolife-mcp_default, then allow only that network: sudo ufw allow from <subnet> to $bridge port $SHIM_PORT proto tcp comment 'pseudolife dream shim'. The daemon retries every sweep, and until then $shim_until." >&2
        return 0
    fi
    echo "WARNING: the $shim_name answers on this host at $bridge:$SHIM_PORT, but the daemon's container cannot reach it; ufw is enabled with a dropping input policy, the likely cause. This rule lets only the daemon's network through, to that one port: sudo ufw allow from $subnet to $bridge port $SHIM_PORT proto tcp comment 'pseudolife dream shim'. If a later docker compose down gives the network another subnet, the installer's next run names the new rule." >&2
    ENDPOINT_FIX="Allow it in the firewall: sudo ufw allow from $subnet to $bridge port $SHIM_PORT proto tcp comment 'pseudolife dream shim'."
    if firewall_rule_wanted; then
        # Without a terminal on both sides sudo must not ask for a password
        # (it could still prompt on /dev/tty and wait): -n fails instead.
        sudo_ask=-n
        if [ -z "${INSTALLER_UNATTENDED:-}${INSTALLER_RERUN:-}" ] && [ -t 0 ] && [ -t 2 ]; then sudo_ask=""; fi
        if sudo ${sudo_ask:+"$sudo_ask"} ufw allow from "$subnet" to "$bridge" port "$SHIM_PORT" proto tcp comment 'pseudolife dream shim'; then
            if container_reaches_shim "$probe_url"; then
                ENDPOINT_CONTAINER=reachable
                step "Added the ufw rule: the daemon's container now reaches the $shim_name at $probe_url."
                return 0
            fi
            ENDPOINT_FIX="Another firewall rule may drop it: sudo ufw status numbered."
            echo "WARNING: the ufw rule was added, but the daemon's container still cannot reach the $shim_name: another firewall rule may drop it (sudo ufw status numbered)." >&2
        else
            echo "WARNING: the ufw rule was not added (see above): run the command above yourself." >&2
        fi
    fi
    echo "  The daemon retries every sweep, and until then $shim_until." >&2
}
describe_endpoint_container() {
    case "${ENDPOINT_CONTAINER:-}" in
        reachable) printf '  [x] %-21sreachable from the daemon'"'"'s container\n' "$ENDPOINT_WHAT" ;;
        unreachable) printf '  [!] %-21snot reachable from the daemon'"'"'s container - see the warning above\n' "$ENDPOINT_WHAT" ;;
    esac
}
# <<< endpoint container probe <<<

# >>> test login >>>
# The test suite's own Postgres login (`pseudolife-mcp test-login create`,
# run by the installed native client): a role that creates and drops its own
# databases and cannot connect to the bank, written to
# ~/.pseudolife-mcp/test-pg.env, which this checkout's tests read before
# ops/.env. So no checkout or agent session needs ops/.env, which holds the
# bank owner's password (2026-10-04). Only with --test-login: an end user's
# server has no use for a CREATEDB password login (review, 2026-10-04).
# Idempotent: a re-run re-applies the same password. It runs psql in the
# Postgres container as its own superuser; a failure leaves the install
# working.
setup_test_login() {
    ensure_shim
    if [ -z "$SHIM_OK" ] || [ -z "$SHIM_PATH" ]; then
        echo "WARNING: the native client is unavailable (see above), so the test suite's Postgres login was not set up. Later: pseudolife-mcp test-login create" >&2
        OPTIONAL_STEPS_OPEN="${OPTIONAL_STEPS_OPEN:-}The test suite's Postgres login was not set up. Run pseudolife-mcp test-login create once the client is installed."$'\n'
        return 0
    fi
    step "Setting up the test suite's Postgres login (it cannot open the bank)..."
    if ! "$SHIM_PATH" test-login create </dev/null; then
        echo "WARNING: the test suite's Postgres login was not set up (see above); the install is unaffected. Re-run later: $SHIM_PATH test-login create" >&2
        OPTIONAL_STEPS_OPEN="${OPTIONAL_STEPS_OPEN:-}The test suite's Postgres login was not set up. Fix what is reported above and run $SHIM_PATH test-login create."$'\n'
    fi
    return 0
}
# <<< test login <<<

# ── 12a. CLI shim autostart (Claude / Codex modes) ──────────────────────────
# Placed here, at the top of stage 12, for three reasons: after stage 11's
# shim install (below); before the health wait, so a daemon that is not yet
# healthy still leaves the autostart registered, as when this was stage 8;
# and outside every stage range the installer tests extract (they run
# stages 9 through the '12. health' header), so no test ever reaches the
# real systemctl / Task Scheduler calls below.
# >>> shim autostart >>>
# Best-effort, like the .ps1: a host without systemd --user (macOS, some WSL)
# must not abort the install after `compose up` — that strands a running
# stack that was never wired into Claude Code. Runs after stage 11 on
# purpose: the native client installed there runs the extractor shim
# (`pseudolife-mcp extractor-shim`), so no interpreter is involved. Its
# default prompt is evals/prompts/sonnet_extractor_v5.md
# (rust/shim/src/extractor_shim/config.rs), read from this checkout via --repo.
# A mode switch must tear down the OTHER family's autostart: an abandoned
# shim unit keeps making real CLI calls at every /health refresh, forever,
# on a plan whose owner believes it is turned off.
remove_shim_unit() {  # $1 = unit, $2 = the shim family it runs
    command -v systemctl >/dev/null 2>&1 || return 0
    if systemctl --user is-enabled "$1" >/dev/null 2>&1 \
            || systemctl --user is-active "$1" >/dev/null 2>&1; then
        systemctl --user disable --now "$1" >/dev/null 2>&1 || true
        step "Removed autostart unit $1 (the $2 shim): extractor mode $EXTRACTOR does not use it, and an abandoned shim keeps making real CLI calls at every health refresh"
    fi
}
# A client-only install leaves any local daemon's extractor shims alone.
# (The mode flags are set at stage 3; `:-` keeps this stage runnable on its
# own under `set -u`, the way tests extract stage ranges.)
[ -n "${codex_shim_mode:-}" ] || [ -n "$CLIENT_ONLY" ] || remove_shim_unit pseudolife-codex-shim.service Codex
[ -n "${claude_shim_mode:-}" ] || [ -n "$CLIENT_ONLY" ] || remove_shim_unit pseudolife-sonnet-shim.service Claude
shim_autostart_family=""
EXTRACTOR_AUTOSTART_WARNING=""
EXTRACTOR_AUTOSTART_NOTE=""
shim_answers() {  # any HTTP answer, also of a shim whose CLI is signed out; $1 = -f: only one that can work
    curl -sS ${1:+"$1"} --noproxy '*' --max-time 3 -o /dev/null "http://127.0.0.1:$SHIM_PORT/health" >/dev/null 2>&1
}
if [ -n "${claude_shim_mode:-}" ]; then shim_autostart_family=claude
elif [ -n "${codex_shim_mode:-}" ]; then shim_autostart_family=codex; fi
if [ -n "$shim_autostart_family" ]; then
    case "$shim_autostart_family" in claude) step "Registering the Claude shim autostart (systemd --user)..." ;; *) step "Registering the Codex shim autostart (systemd --user)..." ;; esac
    ensure_shim
    shim_autostart_args=(extractor-shim install-autostart "$shim_autostart_family" --repo "$repo" --port "$SHIM_PORT" --model "$MODEL")
    if [ "$(uname -s 2>/dev/null)" = Darwin ]; then
        printf -v manual_shim '%q ' "${SHIM_PATH:-pseudolife-mcp}" extractor-shim "$shim_autostart_family" \
            --repo "$repo" --port "$SHIM_PORT" --model "$MODEL"
        EXTRACTOR_AUTOSTART_WARNING="Native shim autostart is unavailable on macOS. Start the shim by hand with ${manual_shim% }, or rerun the installer with --extractor sidecar."
        # Started by hand already, it needs that again only after a restart.
        if shim_answers -f; then EXTRACTOR_AUTOSTART_NOTE=1
        elif shim_answers; then
            EXTRACTOR_AUTOSTART_WARNING="The model that reads the notes ($EXTRACTOR): its shim runs, but says that it cannot work yet, usually because its app is signed out. The reason: curl http://127.0.0.1:$SHIM_PORT/health"
        fi
        printf 'WARNING: %s\n' "$EXTRACTOR_AUTOSTART_WARNING" >&2
    elif [ -z "$SHIM_OK" ] || [ -z "$SHIM_PATH" ]; then
        echo "WARNING: shim autostart was not registered: the native client is unavailable (see above)" >&2
        EXTRACTOR_AUTOSTART_FAILURE="Shim autostart was not registered because the native client is unavailable. Fix the native client install and rerun the installer with the same extractor mode."
        echo "  Re-run later: pseudolife-mcp$(printf ' %q' "${shim_autostart_args[@]}")" >&2
    # The stable launcher, not the numbered runtime it starts: the service
    # then runs whatever release a later update installs.
    elif "$SHIM_PATH" "${shim_autostart_args[@]}" --native-exe "$SHIM_PATH"; then
        :
    else
        autostart_code=$?
        if [ "$autostart_code" -eq 3 ]; then
            # The Windows registrar has already printed the task and its repair.
            # A rerun has nothing to add while that task's shim answers.
            if { [ -n "${extractor_requested:-}" ] && [ -z "${restored_extractor:-}" ]; } || ! shim_answers; then
                EXTRACTOR_AUTOSTART_FAILURE="An existing Windows scheduled task was left unchanged because it was registered from an elevated shell, belongs to another account, or its run-as account could not be verified. Ask the task owner or a Windows administrator to remove it before rerunning the installer with the same extractor mode."
            fi
        else
            echo "WARNING: shim autostart registration failed (see above; usually its app is signed out, or systemd --user does not work here)" >&2
            case "$shim_autostart_family" in claude) shim_sign_in="If Claude Code is signed out, run claude and sign in" ;; *) shim_sign_in="If Codex is signed out, run codex login and sign in" ;; esac
            EXTRACTOR_AUTOSTART_FAILURE="Shim autostart registration or start failed. $shim_sign_in; otherwise fix the error reported above. Then rerun the installer with the same extractor mode."
            echo "  Re-run later:$(printf ' %q' "$SHIM_PATH" "${shim_autostart_args[@]}" --native-exe "$SHIM_PATH")" >&2
            echo "  Or start it manually:$(printf ' %q' "$SHIM_PATH" extractor-shim "$shim_autostart_family" --repo "$repo" --port "$SHIM_PORT" --model "$MODEL")" >&2
        fi
    fi
fi
# <<< shim autostart <<<
# A client-only install checked the remote daemon at preflight, and nothing
# starts locally, so there is nothing to wait for.
if [ -z "$CLIENT_ONLY" ]; then
    if [ "${compose_plan:-}" != unchanged ]; then step "Waiting for the daemon to report healthy..."; fi
    healthy=""
    # Rust verifies its provisioned models before it serves: allow it longer.
    health_tries=40
    [ "${COMPOSE_ENGINE:-python}" = python ] || health_tries=120
    # Rust answers "ok" while it still initializes: wait for "ready": true.
    health_ready='"status"[[:space:]]*:[[:space:]]*"ok"'
    [ "${COMPOSE_ENGINE:-python}" = python ] || health_ready='"ready"[[:space:]]*:[[:space:]]*true'
    # Where Docker publishes it. A client without this step looks at the default.
    health_at="$(native_helper published-address 2>/dev/null)" || health_at=""
    health_at="${health_at:-http://127.0.0.1:8765}"
    # A proxy in the environment cannot reach this computer's own loopback.
    curl_direct=""
    if is_loopback_url "$health_at"; then curl_direct="*"; fi
    for _ in $(seq 1 "$health_tries"); do
        if health_body="$(curl ${curl_direct:+--noproxy "$curl_direct"} -gfsS --max-time 3 "$health_at/health" 2>/dev/null)" \
            && printf '%s' "$health_body" | grep -q '"status"[[:space:]]*:[[:space:]]*"ok"' \
            && printf '%s' "$health_body" | grep -q "$health_ready"; then
            healthy=1; break
        fi
        sleep 1.5
    done
    [ -n "$healthy" ] || {
        echo "WARNING: daemon not healthy yet. Logs: docker logs pseudolife-mcp-daemon" >&2
        exit 1
    }
    step "Healthy: $health_at/health (Console: $health_at/ui/)"
    # >>> engine record >>>
    if [ "${COMPOSE_ENGINE:-python}" = rust ]; then
        # Recorded only now, as update records its own after its health gate.
        engine_status="$(engine_helper accept)" || exit 1
        [ "$engine_status" != accepted ] || step "Rust daemon selection recorded; pseudolife-mcp update keeps it"
    fi
    # <<< engine record <<<
    endpoint_container_probe
    shim_container_probe
    if [ -n "${TEST_LOGIN:-}" ]; then
        setup_test_login
    fi
fi

# >>> bank volumes >>>
# A small container of its own keeps the bank's two volumes in use, so that
# `docker volume prune -a` cannot delete them while the stack is down. A
# failure says why and never fails the install.
if [ -z "$CLIENT_ONLY" ]; then
    native_helper keep-volumes ensure | while IFS= read -r volume_line; do step "$volume_line"; done || true
fi
# <<< bank volumes <<<

# >>> daily backup >>>
# This computer runs the bank, so its scheduler backs it up every day, through
# the installed client. A bank that something already backs up gets no second
# job. A failure says why, and the end of the run names it.
BACKUP_JOB_FAILURE=""
if [ -z "$CLIENT_ONLY" ]; then
    ensure_shim
    backup_said="$(native_helper backup-job ensure)" ||
        BACKUP_JOB_FAILURE="${backup_said:-Daily backup: NOT set up: the client gave no reason. To see it, run: pseudolife-mcp backup --schedule}"
    while IFS= read -r backup_line; do [ -z "$backup_line" ] || step "$backup_line"; done <<<"$backup_said"
fi
# <<< daily backup <<<

# >>> app logins >>>
# Every app's login lies in the folder of its bank, whichever bank that is.
# An app set up by an earlier release moves there by itself, and one that
# lost its login gets a kept one back. One line for each app that changed.
if [ "$TRANSPORT" = shim ] && [ -n "${SHIM_PATH:-}" ]; then
    native_helper app-logins | while IFS= read -r login_line; do step "$login_line"; done || true
fi
# <<< app logins <<<

# >>> client-only claude hook >>>
# A client-only install's Claude Code session hook (deferred from section
# 9): the installed shim by its path, since a hook's PATH need not include
# pipx's directory. It reads the daemon's address and the token file from
# the settings.json env block section 11 wrote.
if [ "${HOOK_CLAUDE:-}" = deferred ]; then
    ensure_shim
    if [ -n "$SHIM_OK" ] && [ -n "$SHIM_PATH" ]; then
        shim_command="${SHIM_PATH%.exe}"
        case "$shim_command" in *[[:space:]]*)
            echo "WARNING: the shim's path holds a space, so the session hook runs pseudolife-mcp from PATH instead: $shim_command" >&2
            shim_command=pseudolife-mcp ;;
        esac
        step "Installing claude session hook..."
        if PSEUDOLIFE_NATIVE_CLI="${NATIVE_STAGED:-}" "$repo/ops/install-hook-native.sh" --client claude "" "$shim_command briefing --hook-json"; then
            HOOK_CLAUDE=hook
        else
            HOOK_CLAUDE=failed
            echo "WARNING: The Claude Code session hook could not be written. Check the hook error above and rerun the installer." >&2
        fi
    else
        echo "WARNING: the Claude Code session hook was not installed: it runs the pseudolife-mcp shim, which is unavailable (see above)." >&2
        HOOK_CLAUDE=failed
        CLAUDE_HOOK_RECOVERY="Hooks were not installed because the native client is unavailable. Fix the native client install and rerun the installer."
    fi
fi
# <<< client-only claude hook <<<

# ── 13. per-provider wiring ladder + per-mode verify hints ─────────────────
# [x] wired · [-] deliberately skipped · [!] unavailable, with remediation.
mcp_marker() {  # $1 = state
    if [ "$1" = failed ]; then echo "[!]"; else echo "[x]"; fi
}
describe_mcp() {  # $1 = state
    case "$1" in
        shim-env) echo "stdio shim (per-provider writer id set)" ;;
        shim)     echo "stdio shim (writer id: daemon default in ops/.env)" ;;
        http)     echo "HTTP (writer id: daemon default in ops/.env)" ;;
        present)  echo "already wired (unchanged)" ;;
        present-current) echo "already wired (unchanged; it runs the native client)" ;;
        present-upgraded) echo "already wired; it runs the native client from this release" ;;
        present-migrated) echo "already wired; registration moved to the native launcher (old file backed up)" ;;
        present-custom) echo "already wired with custom command (unchanged)" ;;
        failed)   echo "registration or shim upgrade FAILED - see warning above and re-run" ;;
        *)        echo "not wired" ;;
    esac
}
describe_instr() {  # $1 = state
    case "$1" in
        appended:*|present:*) echo "[x] Standing file        ${1#*:}" ;;
        failed:*)             echo "[!] Standing file        could not write ${1#*:}" ;;
        covered-by-plugin)    echo "[-] Standing file        skipped - the plugin serves a compact memory core; append examples/CLAUDE.memory.md for the full guide" ;;
        covered-by-hooks)     echo "[-] Standing file        skipped - verified hooks serve a compact memory core; append examples/CLAUDE.memory.md for the full guide" ;;
        present)             echo "[x] Standing file        existing Codex memory fallback" ;;
        appended)            echo "[x] Standing file        Codex memory fallback appended" ;;
        skipped:*) echo "[-] Standing file        skipped - append later: cat examples/CLAUDE.memory.md >> ${1#*:}" ;;
        *)         echo "[-] Standing file        skipped" ;;
    esac
}
echo ""
step "What got wired, per agent:"
if [ -n "$CLIENT_ONLY" ]; then
    echo ""
    echo "  Daemon: remote at $CLIENT_DAEMON_URL - this machine runs none (client-only install)"
fi
for selected_client in $CLIENTS; do
    echo ""
    case "$selected_client" in
        claude)
            echo "  Claude Code"
            echo "    $(mcp_marker "$MCP_CLAUDE") MCP transport        $(describe_mcp "$MCP_CLAUDE")"
            echo "    [x] Server instructions  automatic (MCP instructions field)"
            if [ "$HOOK_CLAUDE" = plugin ]; then
                echo "    [x] Session briefing     Claude Code plugin"
                echo "    [x] Per-turn discipline  Claude Code plugin"
            elif [ "$HOOK_CLAUDE" = failed ]; then
                echo "    [!] Session briefing     not installed"
                echo "    [!] Per-turn discipline  not installed"
            else
                echo "    [x] Session briefing     SessionStart hook -> ~/.claude/settings.json"
                echo "    [x] Per-turn discipline  UserPromptSubmit hook"
            fi
            echo "    $(describe_plugin "$PLUGIN_CLAUDE")"
            [ -z "$LEGACY_CLAUDE" ] || echo "    $(describe_legacy_hooks "$LEGACY_CLAUDE")"
            describe_instr "$INSTR_CLAUDE" | sed 's/^/    /' ;;
        claude-desktop)
            echo "  Claude Desktop"
            if [ "$MCP_CLAUDE_DESKTOP" = shim-env ]; then
                echo "    [x] MCP transport        $(describe_mcp "$MCP_CLAUDE_DESKTOP")"
            else
                echo "    [!] MCP transport        registration FAILED - see the warning above and re-run"
            fi
            echo "    [x] Server instructions  automatic (MCP instructions field)"
            echo "    [!] Session briefing     unavailable - Claude Desktop has no hook system"
            echo "    [!] Per-turn discipline  unavailable"
            echo "    [-] Standing file        none - Desktop reads no CLAUDE.md"
            echo "    Restart: fully quit Claude Desktop (tray / menu-bar icon) and relaunch to load the entry." ;;
        codex)
            echo "  OpenAI Codex"
            codex_marker="$(mcp_marker "$MCP_CODEX")"
            if [ "$CODEX_RUNTIME_DEFAULTS" = failed ]; then codex_marker='[!]'; fi
            echo "    $codex_marker MCP transport        $(describe_mcp "$MCP_CODEX")"
            echo "    [x] Server instructions  automatic (MCP instructions field)"
            if [ "$HOOK_CODEX" = ready ]; then
                echo "    [x] Memory hooks         trusted and verified ($CODEX_HOOK_SOURCE)"
            else
                echo "    [!] Memory hooks         $HOOK_CODEX"
                if [ -n "$CODEX_HOOK_RECOVERY" ]; then echo "    $CODEX_HOOK_RECOVERY"; fi
            fi
            echo "    Verify runtime: codex mcp get pseudolife-memory; run doctor from that command's environment."
            case "$CODEX_RUNTIME_DEFAULTS" in
                configured) echo "    [x] Runtime defaults     startup 240s; tools 240s; required" ;;
                preserved)  echo "    [-] Runtime settings     existing registration unchanged" ;;
                failed)     echo "    [!] Runtime defaults     not confirmed - $CODEX_RUNTIME_RECOVERY" ;;
                *)          echo "    [!] Runtime defaults     unavailable" ;;
            esac
            describe_instr "$INSTR_CODEX" | sed 's/^/    /' ;;
        gemini)
            echo "  Gemini CLI"
            echo "    $(mcp_marker "$MCP_GEMINI") MCP transport        $(describe_mcp "$MCP_GEMINI")"
            echo "    [x] Server instructions  automatic (MCP instructions field)"
            echo "    [!] Session briefing     unavailable - Gemini CLI has no hook system"
            echo "    [!] Per-turn discipline  unavailable"
            describe_instr "$INSTR_GEMINI" | sed 's/^/    /' ;;
        generic)
            echo "  Other MCP agent"
            echo "    [-] MCP transport        paste the printed config into your agent"
            echo "    [x] Server instructions  automatic once connected (MCP instructions field)"
            echo "    [!] Session briefing     unavailable - no hook system to wire"
            echo "    [!] Per-turn discipline  unavailable"
            describe_instr "$INSTR_GENERIC" | sed 's/^/    /' ;;
    esac
done
echo ""
# One line for the agent board, as the daemon answers it for the first client
# token file (else the daemon's singular token): on, or off and why.
# >>> board line >>>
board_hint=""
case "$TOKEN_STATE" in
    opted-out) board_hint=" (installed with --no-token; rerun with --no-token=0 to turn the board on)" ;;
    http)      board_hint=" (--transport http registrations cannot carry a token file)" ;;
esac
board_file="${CLAUDE_TOKEN_FILE:-${GEMINI_TOKEN_FILE:-${CODEX_CREDENTIAL_FILE:-${TOKEN_FILE:-}}}}"
if [ -n "$board_file" ]; then
    board_line=$(native_helper credentials board \
        --daemon-url "$CLIENT_DAEMON_URL" --token-file "$board_file") || board_line="unknown"
else
    board_line=$(PSEUDOLIFE_INSTALLER_TOKEN="$(desktop_token_source)" \
        native_helper credentials board \
        --daemon-url "$CLIENT_DAEMON_URL") || board_line="unknown"
fi
case "$board_line" in
    on*) echo "  [x] Agent board          $board_line" ;;
    *)   echo "  [!] Agent board          $board_line$board_hint" ;;
esac
case "$TOKEN_STATE" in minted|present)
    for http_state in "${MCP_CLAUDE:-}" "${MCP_GEMINI:-}" "${MCP_CODEX:-}"; do
        if [ "$http_state" = http ]; then
            echo "WARNING: an HTTP registration sends no bearer token, and this daemon requires one, so its memory calls will be refused. Register the stdio shim (fix its install and re-run without --transport http), or remove the token from ops/.env for an open-loopback install." >&2
            break
        fi
    done ;;
esac
echo ""
# <<< board line <<<
describe_endpoint_container
case "$EXTRACTOR" in
    sidecar)
        echo "Verify: memory_dream(action=\"status\") — primary_url should point at pseudolife-extractor:8081." ;;
    claude-fallback|openai-fallback)
        echo "Verify: memory_dream(action=\"status\") — fallback_url set and primary_healthy: true (shim up)." ;;
    claude-only|openai-only)
        echo "Verify: memory_dream(action=\"status\") — primary_url on :$SHIM_PORT, extractor_mode: primary."
        echo "Note: dreams pause (and retry next sweep) whenever the shim is down or the CLI is logged out." ;;
    endpoint-fallback)
        echo "Verify: memory_dream(action=\"status\") — primary_url on your endpoint, fallback_url set, primary_healthy: true." ;;
    endpoint)
        echo "Verify: memory_dream(action=\"status\") — primary_url on your endpoint, extractor_mode: primary."
        echo "Note: dreams pause (and retry next sweep) whenever the endpoint is down." ;;
esac
if [ -n "$codex_shim_mode" ]; then
    echo "Note: Codex-served extraction quality is unmeasured — see the 'OpenAI primary' section of docs/guide/dreaming.md."
fi
if [ -n "$CLIENT_ONLY" ]; then show_client_only_notes; echo ""; fi
if [ "${BANK_LOCATION:-}" = shared ]; then show_shared_bank_notes; echo ""; fi
if [ "${BANK_LOCATION:-}" = shared ]; then offer_shared_bank_expose; fi
if [ -n "$SHIM_HELD" ]; then echo "WARNING: $SHIM_HELD" >&2; fi
# >>> record successful deployment >>>
if [ -z "$CLIENT_ONLY" ]; then
    record_args=(record --expected-stdin --repo "$repo" --env-file "$env_file" --override "$override_file")
    [ -z "${RESOLVED_INSTRUCTIONS_GEMINI:-}" ] || record_args+=(--instruction-gemini "$RESOLVED_INSTRUCTIONS_GEMINI")
    [ -z "${RESOLVED_INSTRUCTIONS_GENERIC:-}" ] || record_args+=(--instruction-generic "$RESOLVED_INSTRUCTIONS_GENERIC")
    [ -z "${RESOLVED_GENERIC_TARGET:-}" ] || record_args+=(--generic-target "$RESOLVED_GENERIC_TARGET")
    record_args+=(${engine_state_args[@]+"${engine_state_args[@]}"})
    printf '%s' "$compose_snapshot_json" | installer_state "${record_args[@]}" >/dev/null
fi
# <<< record successful deployment <<<
if [ -z "$CLIENT_ONLY" ]; then offer_maintainer_setup; fi
if [ -z "$CLIENT_ONLY" ]; then open_console_signin; fi
# >>> update line >>>
# The installers do not put the shim launcher's directory on PATH, so a bare
# `pseudolife-mcp` finds an older pipx install, or nothing: name the shim this
# run installed by its path until PATH finds it.
update_command() {  # sets upd_cmd, and upd_path while PATH does not find the shim this run installed
    upd_cmd="pseudolife-mcp"
    upd_path=""
    if [ -n "${SHIM_PATH:-}" ]; then
        upd_found="$(command -v pseudolife-mcp 2>/dev/null || true)"
        if [ -z "$upd_found" ] || ! [ "$upd_found" -ef "$SHIM_PATH" ]; then
            upd_cmd="\"$SHIM_PATH\""
            upd_path=" (add $(dirname "$SHIM_PATH") to PATH to run it as plain pseudolife-mcp)"
        fi
    fi
}
print_update_line() {
    update_command
    if [ -n "${CLIENT_ONLY:-}" ]; then
        if [ "${CLIENT_SCHEDULE_STATE:-}" = scheduled ]; then
            upd_lead="The daily client update job keeps this machine's clients on the daemon's release; to update them now, no checkout needed:"
        else
            upd_lead="Update this machine's clients later with one command, no checkout needed:"
        fi
        echo "$upd_lead $upd_cmd update --clients-only (installs the daemon's release as a new shim runtime and refreshes the plugin cache; the daemon is updated on its own host)$upd_path."
        if [ -n "${PAIRING_HINT_URL:-}" ]; then
            echo "If another machine uses this same token, rotating it breaks both and neither can be revoked alone: give each machine its own with pseudolife-mcp invite <name> on the daemon's host and $upd_cmd connect $PAIRING_HINT_URL --read-code here. A machine paired with invite, or given a token no other machine uses, already has its own: nothing to do."
        fi
    else
        echo "Update later with one command: $upd_cmd update (--check reports whether a newer release exists)$upd_path; from this checkout, ops/update.sh --all does the same after a git pull."
        echo "Keep this checkout: ops/.env is this install's configuration and credential source, and extractor autostart may reference its files."
    fi
}
# <<< update line <<<
# >>> client update schedule offer >>>
# A client-only machine's shim and plugin move to the daemon's release only
# when something moves them: `pseudolife-mcp update --schedule` registers the
# daily job that does (pseudolife_memory/unattended_update.py). That is a
# persistent job the user did not choose by running the installer, so it is
# asked once, default no, and --client-update-schedule answers it. 04:30 is
# an hour after the 03:30 the docs give a daemon host's own job, so a daemon
# updated overnight is matched the same morning. --schedule installs a
# systemd --user timer here (a Windows task from install.ps1), never on macOS.
CLIENT_SCHEDULE_DEFAULT=04:30
CLIENT_SCHEDULE_UNIT=pseudolife-client-update   # unattended_update.CLIENT_UNIT_NAME
CLIENT_SCHEDULE_CONTAINER=pseudolife-mcp-daemon  # update_cli.DAEMON_CONTAINER
CLIENT_SCHEDULE_STATE=""
# Status 0 when the job's timer is installed and enabled, 2 when its files
# are there but the timer is not enabled (it never runs), 1 when there is
# none; sets its path, and with 0 the daemon URL and time it runs with.
client_schedule_existing() {
    sched_units="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
    CLIENT_SCHEDULE_WHERE="$sched_units/$CLIENT_SCHEDULE_UNIT.timer"
    [ -f "$CLIENT_SCHEDULE_WHERE" ] || return 1
    systemctl --user is-enabled --quiet "$CLIENT_SCHEDULE_UNIT.timer" >/dev/null 2>&1 || return 2
    CLIENT_SCHEDULE_URL="$(sed -n 's/^ExecStart=.*--daemon-url[= ]"\{0,1\}\([^" ]*\).*/\1/p' \
        "$sched_units/$CLIENT_SCHEDULE_UNIT.service" 2>/dev/null | head -n 1 || true)"
    # --schedule leaves the default daemon URL off the command line.
    CLIENT_SCHEDULE_URL="${CLIENT_SCHEDULE_URL:-http://127.0.0.1:8765}"
    CLIENT_SCHEDULE_TIME="$(sed -n 's/^OnCalendar=[^ ]* \([0-9][0-9]:[0-9][0-9]\).*/\1/p' \
        "$CLIENT_SCHEDULE_WHERE" 2>/dev/null | head -n 1 || true)"
    return 0
}
client_update_schedule_step() {
    sched_mode="$(printf '%s' "${CLIENT_UPDATE_SCHEDULE:-ask}" | tr '[:upper:]' '[:lower:]')"
    sched_url="${CLIENT_DAEMON_URL%/}"
    case "$sched_mode" in
        ask|yes|no) sched_time="$CLIENT_SCHEDULE_DEFAULT" ;;
        *) sched_time="$(printf '%02d:%s' "$((10#${sched_mode%%:*}))" "${sched_mode#*:}")" ;;
    esac
    ensure_shim
    update_command
    sched_cmd="$upd_cmd update --schedule $sched_time --daemon-url $sched_url"
    if [ "$sched_mode" = no ]; then
        CLIENT_SCHEDULE_STATE=declined
        echo "Automatic client updates: not set up (--client-update-schedule no); $sched_cmd sets them up later."
        return 0
    fi
    case "$(uname -s 2>/dev/null || true)" in
        Linux) ;;
        MINGW*|MSYS*|CYGWIN*)
            echo "Automatic client updates: not offered from Git Bash; ops\\install.ps1 offers them on Windows, or $sched_cmd sets them up."
            return 0 ;;
        *)
            # No scheduler that the client knows, a Mac's case: nothing the user could finish.
            CLIENT_SCHEDULE_STATE=unavailable
            if [ "$sched_mode" != ask ]; then
                echo "Automatic client updates: --client-update-schedule $sched_mode does nothing here, since the daily job needs systemd (Linux) or Task Scheduler (Windows); run $upd_cmd update --clients-only after the daemon upgrades." >&2
            fi
            return 0 ;;
    esac
    if ! systemctl --user show-environment >/dev/null 2>&1; then
        CLIENT_SCHEDULE_STATE=skipped
        echo "Automatic client updates: not set up, since no systemd user manager answers here (systemctl --user) to run the daily job; once one does (a login session, or loginctl enable-linger), $sched_cmd sets them up."
        return 0
    fi
    if [ -z "${SHIM_OK:-}" ] || [ -z "${SHIM_PATH:-}" ]; then
        CLIENT_SCHEDULE_STATE=failed
        echo "WARNING: the pseudolife-mcp shim is unavailable (see above), so automatic client updates were not set up: run pseudolife-mcp update --schedule $sched_time --daemon-url $sched_url once it is installed." >&2
        return 0
    fi
    # --schedule takes the client path only from a shim runtime.
    if [ "${SHIM_MANAGER_KIND:-}" != runtime ]; then
        CLIENT_SCHEDULE_STATE=skipped
        echo "Automatic client updates: not offered, since the shim is not installed as a shim runtime here (see above for why), and pseudolife-mcp update --schedule installs the client job only from one; re-run the installer once the runtime installs to be offered them."
        return 0
    fi
    # With a daemon container here, even a stopped one, --schedule installs
    # the daemon host's job, which this question never offered.
    if command -v docker >/dev/null 2>&1 &&
            docker inspect -f '{{.Id}}' "$CLIENT_SCHEDULE_CONTAINER" >/dev/null 2>&1; then
        CLIENT_SCHEDULE_STATE=skipped
        echo "Automatic client updates: not offered, since this machine still has a local daemon container ($CLIENT_SCHEDULE_CONTAINER), so pseudolife-mcp update --schedule here would install the daemon host's job rather than the client's; once that container is removed (docker rm $CLIENT_SCHEDULE_CONTAINER keeps its volumes and bank), $sched_cmd sets them up."
        return 0
    fi
    sched_found=0
    client_schedule_existing || sched_found=$?
    if [ "$sched_found" = 0 ]; then
        sched_at="${CLIENT_SCHEDULE_TIME:-its set time}"
        sched_move=""
        if [ "${CLIENT_SCHEDULE_URL%/}" != "$sched_url" ]; then
            CLIENT_SCHEDULE_STATE=elsewhere
            sched_move=", following the daemon at $CLIENT_SCHEDULE_URL rather than $sched_url"
            case "$sched_mode" in ask|yes) sched_time="${CLIENT_SCHEDULE_TIME:-$sched_time}" ;; esac
        else
            CLIENT_SCHEDULE_STATE=scheduled
            case "$sched_mode" in ask|yes) ;; *)
                [ "$sched_time" = "${CLIENT_SCHEDULE_TIME:-}" ] || sched_move=", rather than at $sched_time" ;;
            esac
        fi
        if [ -n "$sched_move" ]; then
            echo "Automatic client updates: already scheduled (daily at $sched_at, $CLIENT_SCHEDULE_WHERE)$sched_move; nothing changed: $upd_cmd update --schedule $sched_time --daemon-url $sched_url moves it."
        else
            echo "Automatic client updates: already scheduled (daily at $sched_at, $CLIENT_SCHEDULE_WHERE); nothing changed."
        fi
        return 0
    fi
    if [ "$sched_found" = 2 ]; then
        echo "Automatic client updates: $CLIENT_SCHEDULE_WHERE is installed but its timer is not enabled, so it never runs."
    fi
    if [ "$sched_mode" = ask ]; then
        if ! bank_can_ask; then
            CLIENT_SCHEDULE_STATE=skipped
            echo "Automatic client updates: not set up (no terminal to ask on): $sched_cmd sets them up, or re-run with --client-update-schedule yes."
            return 0
        fi
        bank_read "A daily job at $sched_time can keep this machine's Pseudolife clients on the daemon's release: it runs pseudolife-mcp update --unattended, which moves the shim and plugin to the release the daemon at $sched_url runs, never past it. Set it up? [y/N]: " ||
            BANK_REPLY=""
        case "$(bank_trimmed "$BANK_REPLY")" in
            y|Y|yes|Yes|YES) ;;
            *)
                CLIENT_SCHEDULE_STATE=declined
                echo "  Not now: $sched_cmd sets them up later (any time of day as HH:MM)."
                return 0 ;;
        esac
    fi
    sched_rc=0
    "$SHIM_PATH" update --schedule "$sched_time" --daemon-url "$sched_url" </dev/null || sched_rc=$?
    if [ "$sched_rc" -ne 0 ]; then
        CLIENT_SCHEDULE_STATE=failed
        echo "WARNING: pseudolife-mcp update --schedule exited $sched_rc (see its message above), so nothing was scheduled. The install itself is complete: run $sched_cmd once that is fixed." >&2
        return 0
    fi
    CLIENT_SCHEDULE_STATE=scheduled
}
offer_client_update_schedule() {
    client_update_schedule_step
    # Asked for on the command line, it is an open point when it did not happen.
    case "$sched_mode:$CLIENT_SCHEDULE_STATE" in ask:*|no:*|*:scheduled|*:elsewhere|*:unavailable) ;; *) CLIENT_SCHEDULE_STATE=failed ;; esac
}
# <<< client update schedule offer <<<
if [ -n "$CLIENT_ONLY" ]; then offer_client_update_schedule; fi
print_update_line
# >>> client setup result >>>
codex_hook_completion_reason() {
    case "${HOOK_CODEX:-}" in
        pending)
            if [[ "${CODEX_HOOK_RECOVERY:-}" == "PseudoLife hooks await approval."* ]]; then
                echo "Hooks await approval, so Codex sessions start without a memory briefing. The user decides: open /hooks in the Codex CLI or Settings > Hooks in the Codex app, review and trust the Pseudolife handlers, then start a new session."
            else
                echo "Hooks are not installed, so Codex sessions start without a memory briefing. The user decides: rerun the installer with --codex-hook-trust yes, which installs them, lets them run outside Codex's sandbox, now and after each update, and lets Codex handle mail from other agents without asking; or with --codex-hooks skip, and Codex goes without them."
            fi ;;
        unavailable)
            case "${CODEX_HOOK_RECOVERY:-}" in
                "Codex hooks are disabled in configuration (features.hooks = false);"*)
                    echo "Hooks are disabled in Codex. Set features.hooks = true in the active Codex configuration and rerun the installer." ;;
                *) echo "Hooks could not be set up. Fix the hook problem reported above and rerun the installer." ;;
            esac ;;
    esac
}
# What the installer cannot see for itself: said, but not counted as open.
client_setup_notes() {
    if [ -n "${HTTP_CREDENTIAL_WARNINGS:-}" ]; then printf '%s\n' "$HTTP_CREDENTIAL_WARNINGS"; fi
    if [ -n "${ANTIGRAVITY_NOTE:-}" ]; then printf 'Google Antigravity: %s\n' "$ANTIGRAVITY_NOTE"; fi
    if [ -n "${ANTIGRAVITY_T3_NOTES:-}" ]; then printf '%s\n' "$ANTIGRAVITY_T3_NOTES"; fi
    case " ${CLIENTS:-} " in *" generic "*) echo "Any other app (generic): it reaches the memory once the configuration printed above is in its settings." ;; esac
    if [ -n "${EXTRACTOR_AUTOSTART_NOTE:-}" ]; then printf 'The extractor shim runs now. After a restart of this computer: %s\n' "$EXTRACTOR_AUTOSTART_WARNING"; fi
}
dream_key_given() {  # in the environment or in ops/.env, in each form that Compose reads
    [ -z "${PSEUDOLIFE_DREAM_API_KEY:-}" ] || return 0
    grep -Eq "^[[:space:]]*(export[[:space:]]+)?PSEUDOLIFE_DREAM_API_KEY[[:space:]]*[=:][[:space:]]*[\"']?[^\"'#[:space:]]" "$env_file" 2>/dev/null
}
client_setup_warnings() {
    local state
    if [ "${LEGACY_CLAUDE:-}" = error ]; then echo "Claude Code legacy hook cleanup failed. See the repair above."; fi
    if [ "${CODEX_RUNTIME_DEFAULTS:-}" = failed ]; then printf 'Codex runtime defaults were not confirmed. %s\n' "$CODEX_RUNTIME_RECOVERY"; fi
    if [ -n "${GEMINI_GUARD_WARNING:-}" ]; then echo "Gemini CLI stdio guard was not verified. Check the pseudolife-memory entry in ${GEMINI_SETTINGS_FILE:-~/.gemini/settings.json}."; fi
    if [ -n "${GEMINI_CREDENTIAL_WARNING:-}" ]; then printf '%s\n' "$GEMINI_CREDENTIAL_WARNING"; fi
    if [ -n "${CODEX_INSTRUCTION_WARNING:-}" ]; then echo "Codex standing instructions could not be written. Check the Codex home and file permissions."; fi
    for state in "${INSTR_CLAUDE:-}" "${INSTR_CODEX:-}" "${INSTR_GEMINI:-}" "${INSTR_GENERIC:-}"; do
        case "$state" in failed:*) printf 'Standing instructions could not be written to %s. Check permissions and rerun.\n' "${state#*:}" ;; esac
    done
    if [ -n "${EXTRACTOR_AUTOSTART_FAILURE:-}" ]; then
        printf 'The model that reads the notes (%s): %s\n' "$EXTRACTOR" "$EXTRACTOR_AUTOSTART_FAILURE"
    elif [ "${ENDPOINT_CONTAINER:-}" = unreachable ]; then
        case "$EXTRACTOR" in *-fallback) state="the local model does its work" ;; *) state="no notes are turned into facts" ;; esac
        printf "The model that reads the notes (%s): The daemon's container cannot reach it, and until it can, %s. %s\n" "$EXTRACTOR" "$state" "$ENDPOINT_FIX"
    fi
    if [ -n "${ENDPOINT_WANTS_KEY:-}" ] && ! dream_key_given; then
        printf "The model that reads the notes (%s): The server wants a key. Set PSEUDOLIFE_DREAM_API_KEY in ops/.env, outside the installer's managed block, and rerun the installer.\n" "$EXTRACTOR"
    fi
    if [ -n "${EXTRACTOR_AUTOSTART_WARNING:-}" ] && [ -z "${EXTRACTOR_AUTOSTART_NOTE:-}" ]; then printf '%s\n' "$EXTRACTOR_AUTOSTART_WARNING"; fi
    if [ -n "${BACKUP_JOB_FAILURE:-}" ]; then
        update_command
        printf '%s%s\n' "$BACKUP_JOB_FAILURE" "${upd_path:-${NATIVE_PATH_NOTE:-}}"
    fi
    if [ "${CLIENT_SCHEDULE_STATE:-}" = failed ]; then echo "Automatic client updates were not scheduled. See the line about them above."; fi
    if [ -n "${OPTIONAL_STEPS_OPEN:-}" ]; then printf '%s' "$OPTIONAL_STEPS_OPEN"; fi
    if [ -n "${CONSOLE_SIGNIN_WARNING:-}" ]; then echo "Console sign-in did not finish. Run pseudolife-mcp console once the reported problem is fixed."; fi
}
client_completion_reasons() {
    local provider="$1" connection_failure="$2"
    case "$provider" in
        claude)
            case "${PLUGIN_CLAUDE:-}" in
                failed) printf 'Plugin was not installed. %s\n' "$PLUGIN_CLAUDE_RECOVERY" ;;
                no-cli) echo "Plugin was not installed because the claude CLI is not on PATH. Put the Claude Code CLI on PATH and rerun the installer." ;;
            esac
            if [ "${HOOK_CLAUDE:-}" = failed ]; then
                printf '%s\n' "${CLAUDE_HOOK_RECOVERY:-Hooks were not installed. Fix the hook error above and rerun the installer.}"
            fi
            if [ -n "${CLIENT_HOOK_SETTINGS_WARNING:-}" ]; then
                printf '%s\n' "$CLIENT_HOOK_SETTINGS_WARNING"
            fi ;;
        codex)
            # Who said no to the hooks, in this run or an earlier one, misses nothing.
            case "${CODEX_CREDENTIAL_BOOTSTRAP_FAILED:-}:${HOOK_CODEX:-}:${CODEX_HOOKS:-}:${CODEX_HOOK_RECOVERY:-}" in
                1:*|:pending:skip:*|:pending:*:"PseudoLife hooks stay off in Codex, as the user chose"*) ;;
                :unavailable:skip:*)
                    case "${INSTR_CODEX:-}" in
                        appended|present) ;;
                        *) echo "Codex setup did not finish, so Codex has no written instructions either. Fix the problem reported above and rerun the installer." ;;
                    esac ;;
                *) codex_hook_completion_reason ;;
            esac ;;
    esac
    if [ -n "$connection_failure" ]; then printf '%s\n' "$connection_failure"; fi
}
finish_client_setup() {
    local provider reason label connection_failure connected="" missing="" notes="" newline=$'\n'
    for provider in $CLIENTS; do
        connection_failure="$(client_setup_failure "$provider")"
        connection_failure="${connection_failure//$'\n'/ }"
        connection_failure="${connection_failure//$'\r'/ }"
        case "$provider" in
            claude) label="Claude Code" ;;
            claude-desktop) label="Claude Desktop" ;;
            codex) label="Codex" ;;
            antigravity) label="Google Antigravity" ;;
            gemini) label="Gemini CLI" ;;
            *) label="" ;;
        esac
        if [ "$provider" = antigravity ] && [ -n "${ANTIGRAVITY_NOTE:-}" ]; then label=""; fi
        if [ -n "$label" ] && [ -z "$connection_failure" ]; then connected="${connected:+$connected, }$label"; fi
        while IFS= read -r reason; do
            missing="${missing:+$missing$newline}  - $label: $reason"
        done < <(client_completion_reasons "$provider" "$connection_failure")
    done
    while IFS= read -r reason; do
        [ -z "$reason" ] || missing="${missing:+$missing$newline}  - $reason"
    done < <(client_setup_warnings)
    while IFS= read -r reason; do
        [ -z "$reason" ] || notes="${notes:+$notes$newline}  - $reason"
    done < <(client_setup_notes)
    NATIVE_RUN_DONE=1
    echo ""
    if [ -n "$connected" ]; then echo "Apps set up: $connected."; fi
    if [ -n "$notes" ]; then
        echo "The installer cannot check this for you:"
        printf '%s\n' "$notes"
    fi
    if [ -n "$missing" ]; then
        echo "Set up, but not finished. This needs you:"
        printf '%s\n' "$missing"
        echo "Everything else is set up. Run the installer again after a fix: it keeps what is there and checks these points."
        return 5
    fi
    echo "Done. First session: tell your coding agent to remember something."
}
finish_client_setup
# <<< client setup result <<<
