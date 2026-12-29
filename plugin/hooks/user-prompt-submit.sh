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
# So is the request to an https bank, whose address the client may also find in
# the connection that Codex saved. Then, and for every login that is not plain
# (a link or `..` in a path, say, or a login that is refused), it exits 1.
BANK="${PSEUDOLIFE_MCP_DAEMON_URL:-}"
if [ -z "${http_proxy:-}${HTTP_PROXY:-}${all_proxy:-}${ALL_PROXY:-}" ] &&
        [ "$BANK" = "${BANK#https:}" ] &&
        [ -d "$DIGESTS" ] && [ -f "$CLIENT" ] && [ -s "$CLIENT" ] && [ -x "$CLIENT" ] &&
        [ ! "$DECLINED" -nt "${CLIENT%[/\\]*}" ]; then
    # The client is told the folder: its own default is the Windows profile's,
    # which HOME may not be. In a group, because bash itself reports a client
    # that crashes. A failure in a list does not end this script under `set -e`.
    { PSEUDOLIFE_DIGEST_DIR="$DIGESTS" "$CLIENT" plugin-prompt note; } 2>/dev/null && exit 0
    [ $? != 2 ] || { : > "$DECLINED"; } 2>/dev/null || :
fi
# Without that client's answer: the request, its cursor and the connection
# checks live in session-start.sh; sourcing it keeps one copy of those checks
# and costs no second bash process per turn.
set -- memory-changes
. "$(dirname "${BASH_SOURCE[0]}")/session-start.sh"
exit 0
