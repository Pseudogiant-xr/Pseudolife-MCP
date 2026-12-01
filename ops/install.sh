#!/usr/bin/env bash
# Prompt, rerun and refusal behaviour follow docs/dev/install-ux.md; read it
# before changing what this script asks or prints.
# The Pseudolife-MCP installer. It runs ops/install-native.sh, the native
# client's installer, with the same flags: that script's header documents
# them, and --help prints them.
set -euo pipefail
# >>> client engine >>>
# This installer installs the native client: ops/install-native.sh, with the
# same flags. The Python client is retired (maintainer ruling, 1 December
# 2026), so PSEUDOLIFE_SHIM_ENGINE=python is refused, and so is a Python
# choice an earlier install recorded in ~/.pseudolife-mcp/client-engine
# unless PSEUDOLIFE_SHIM_ENGINE=native moves the machine (the native
# installer then removes the record). Each refusal changes nothing.
# The record lives in the home Python's Path.home() names too (on Windows
# USERPROFILE, which Git Bash's HOME need not be), and says python when its
# text, white space trimmed at both ends, is exactly that (as Python's
# str.strip() and PowerShell's Trim() read it).
client_engine_home="$HOME"
if [ -n "${USERPROFILE:-}" ] && command -v cygpath >/dev/null 2>&1; then
    client_engine_home="$(cygpath -u "$USERPROFILE" 2>/dev/null || printf '%s' "$HOME")"
fi
CLIENT_ENGINE_RECORD="$client_engine_home/.pseudolife-mcp/client-engine"
recorded_client_engine() {  # the record's text trimmed at both ends, or nothing
    [ -f "$CLIENT_ENGINE_RECORD" ] || return 0
    # Leading blank lines go, each line loses its outer blanks (a CR too),
    # and the command substitution drops the trailing newlines.
    sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' "$CLIENT_ENGINE_RECORD" 2>/dev/null | sed -e '/./,$!d' || true
}
case "${PSEUDOLIFE_SHIM_ENGINE:-}" in
    native) ;;
    "")
        if [ "$(recorded_client_engine)" = python ]; then
            echo "This machine recorded a Python client choice in $CLIENT_ENGINE_RECORD; the Python client is retired. To move this machine to the native client, rerun with PSEUDOLIFE_SHIM_ENGINE=native (the record is removed then). Nothing was changed." >&2
            exit 1
        fi ;;
    python)
        echo "PSEUDOLIFE_SHIM_ENGINE=python is retired: the Python client gets no more releases, so this installer installs only the native client. Unset PSEUDOLIFE_SHIM_ENGINE (or set it to native) and rerun. Nothing was changed." >&2
        exit 2 ;;
    *)
        echo "PSEUDOLIFE_SHIM_ENGINE=${PSEUDOLIFE_SHIM_ENGINE} is not a client this installer installs: use native (the native client), or unset it. Nothing was changed." >&2
        exit 2 ;;
esac
native_installer="$(cd "$(dirname "$0")" && pwd)/install-native.sh"
if [ ! -f "$native_installer" ]; then
    echo "This checkout has no $native_installer, which installs the native client (it predates the native installer): update the checkout (git pull) and rerun. Nothing was changed." >&2
    exit 1
fi
exec bash "$native_installer" "$@"
# <<< client engine <<<
