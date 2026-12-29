#!/usr/bin/env bash
# Per-turn memory-change note: prints only when memory changed since this
# session's last note (new lessons, other sessions' status notes).
# The installed client does it all (rust/shim/src/cli/plugin_prompt.rs). Exit
# code 0 is its whole answer; any other means that it left stdin unread.
umask 077
case "${OSTYPE:-}" in
    msys*|mingw*|cygwin*) CLIENT=${PSEUDOLIFE_SHIM_LAUNCHER:-${LOCALAPPDATA:+$LOCALAPPDATA/pseudolife-mcp/bin/pseudolife-mcp.exe}} ;;
    *) CLIENT=${PSEUDOLIFE_SHIM_LAUNCHER:-${XDG_DATA_HOME:-${HOME:-${USERPROFILE:-~}}/.local/share}/pseudolife-mcp/bin/pseudolife-mcp} ;;
esac
# Its folder changes with every installed client. A client older than this
# mode exits 2, and is asked again only after such a change; without the
# digests' folder, where that is remembered, no client is asked.
DIGESTS="${PSEUDOLIFE_DIGEST_DIR:-${HOME:-${USERPROFILE:-~}}/.pseudolife-mcp/digests}"
DECLINED="$DIGESTS/plugin-prompt.declined"
# With a proxy variable the script's own request is made: that one follows it.
if [ -z "${http_proxy:-}${HTTP_PROXY:-}${https_proxy:-}${HTTPS_PROXY:-}${all_proxy:-}${ALL_PROXY:-}" ] &&
        [ -d "$DIGESTS" ] && [ -f "$CLIENT" ] && [ -x "$CLIENT" ] &&
        [ ! "$DECLINED" -nt "${CLIENT%[/\\]*}" ]; then
    # Its stderr stays: a refused login names its reason and the fix there.
    "$CLIENT" plugin-prompt note
    case $? in
        0) exit 0 ;;
        2) { : > "$DECLINED"; } 2>/dev/null ;;
    esac
fi
# Without that client (a plugin installed on its own, a client that is older):
# the request, its cursor and the connection checks live in session-start.sh;
# sourcing it keeps one copy of those checks and costs no second bash
# process per turn.
set -- memory-changes
. "$(dirname "${BASH_SOURCE[0]}")/session-start.sh"
exit 0
