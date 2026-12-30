#!/usr/bin/env bash
# Pseudolife-MCP SubagentStart / SubagentStop hook (schema v50): keep a
# Claude Code session's board row listing the subagents running under it.
# A Claude Code subagent shares its parent's shim and so its board address;
# the parent's children list is how peers see it (maintainer decision
# 2026-09-30: children are liveness information on the parent, not peers).
#
# $1 is "start" or "stop". The payload's top-level session_id is the
# parent's, agent_id and agent_type the subagent's (measured 2026-09-30,
# Claude Code 2.1.283, plugin hooks). SubagentStart carries no task
# description, so the daemon labels the entry <agent_type>#<first 8 of the
# id>. The session's board address is the one the shim names in <key>.agent
# beside its digest, found the way stop-wake.sh finds it (the key is the
# sha256 of the session id, or the shim's key a SessionStart record confirms
# for this very session). One bounded request per event,
# POST /api/hook/subagent?agent=<id>&event=<start|stop>&child=<agent_id>
# &type=<agent_type>, whose answer is ignored.
#
# Fails open: every path exits 0 and prints nothing, so a down daemon, a
# refused bearer or a session without a board address never holds a
# subagent back. Codex loads the same hooks.json; its native subagents have
# their own board addresses (linked to their parent by the shim), so in
# Codex context this is a no-op, and so is any run Claude Code did not start
# for this very session (a Codex run inside a Claude Bash tool inherits
# CLAUDECODE).
# Every file this hook writes beside the digest is private (0600), as the
# shim's own state is: the native shim refuses markers others can write.
umask 077
EVENT="${1:-}"
case "$EVENT" in start|stop) ;; *) exit 0 ;; esac
setting() {
    [ -n "$1" ] || return 0
    printf %s "$1" | tr -d '[:space:]' | tr '[:upper:]' '[:lower:]'
}
# Set here, never inherited: an OFF in the hook's environment must not
# decide anything (as in stop-wake.sh).
OFF=""
case "$(setting "${PSEUDOLIFE_AGENT_COORDINATION:-}")" in ''|1|true|yes|on) ;; *) OFF=1 ;; esac
if [ "${PSEUDOLIFE_CODEX_HOOK:-}" = 1 ] ||
        { [ -n "${PLUGIN_ROOT:-}" ] && [ "${PLUGIN_ROOT}" = "${CLAUDE_PLUGIN_ROOT:-}" ]; }; then
    OFF=1
fi
if [ -n "$OFF" ] || [ "${CLAUDECODE:-}" != "1" ]; then
    # Drain the payload with a builtin: a cheap exit.
    while IFS= read -r _; do :; done
    exit 0
fi
exec 2>/dev/null

INPUT=$(cat)
# Only top-level keys count: preceded by { or , (plus whitespace), never by
# a backslash, which is how the same characters look inside an escaped
# string such as SubagentStop's last_assistant_message.
field() {  # $1 = key
    printf '%s' "$INPUT" | grep -o '[{,][[:space:]]*"'"$1"'"[[:space:]]*:[[:space:]]*"[^"\\]*"' |
        head -1 | sed 's/.*:[[:space:]]*"\([^"]*\)"$/\1/'
}
SID=$(field session_id)
CHILD=$(field agent_id)
KIND=$(field agent_type)
# Character sets are spelled out, never ranges: macOS's bash 3.2 matches
# a range by locale collation (tests/test_hook_glob_ranges.py).
case "$SID" in ''|*[!ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-]*) exit 0 ;; esac
[ "${#SID}" -le 128 ] || exit 0
case "$CHILD" in ''|*[!ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-]*) exit 0 ;; esac
[ "${#CHILD}" -le 64 ] || exit 0
# A type the daemon would refuse is left out: the entry is still listed.
case "$KIND" in *[!ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._:-]*) KIND="" ;; esac
[ "${#KIND}" -le 64 ] || KIND=""
# Claude Code sets CLAUDE_CODE_SESSION_ID in a hook's environment to the
# payload's session_id; anything else is not this session's hook.
[ "${CLAUDE_CODE_SESSION_ID:-}" = "$SID" ] || exit 0

DIGEST_DIR="${PSEUDOLIFE_DIGEST_DIR:-${HOME:-${USERPROFILE:-~}}/.pseudolife-mcp/digests}"
[ -d "$DIGEST_DIR" ] || exit 0
KEY=$(printf '%s' "$SID" | { sha256sum 2>/dev/null || shasum -a 256 2>/dev/null; } | cut -c1-64)
case "${CLAUDE_PID:-}" in
    ''|*[!0123456789]*) ;;
    *)  HOST="$DIGEST_DIR/claude-$CLAUDE_PID.host"
        if [ -f "$HOST" ] && [ ! -L "$HOST" ]; then
            RECORDED="" CONFIRMED=""
            { IFS= read -r RECORDED; IFS= read -r CONFIRMED; } < "$HOST"
            case "$RECORDED$CONFIRMED" in
                *[!0123456789abcdef]*) ;;
                *) [ "${#RECORDED}" -eq 64 ] && [ "$CONFIRMED" = "$KEY" ] && KEY=$RECORDED ;;
            esac
        fi ;;
esac
[ "${#KEY}" -eq 64 ] || exit 0
AGENT_FILE="$DIGEST_DIR/$KEY.agent"
[ -f "$AGENT_FILE" ] && [ ! -L "$AGENT_FILE" ] || exit 0
AGENT=""
IFS= read -r AGENT < "$AGENT_FILE"
AGENT=${AGENT%$'\r'}
case "$AGENT" in ''|*[!0123456789abcdef]*) exit 0 ;; esac
[ "${#AGENT}" -eq 32 ] || exit 0

# <key>.sub-<agent_id>, from start to stop: while one is live the shim holds
# its tool-result mail hint, which a subagent's call would otherwise spend
# for the parent (the parent's prompt and Stop hooks then stay quiet about
# mail it never saw). Before the request, so a down daemon still leaves it;
# never written through a link.
MARKER="$DIGEST_DIR/$KEY.sub-$CHILD"
if [ "$EVENT" = start ]; then
    [ -L "$MARKER" ] || : > "$MARKER"
else
    rm -f "$MARKER"
fi

# A bearer file the hook may read: a regular, owner-only, single-link file
# of bounded size under no symlinked directory. The same check as
# stop-wake.sh and coordination-start.sh.
# Whether the folders above the private file "$1" pass the native client's
# link rule (rust/shim/src/private_path.rs, the one implementation): a link
# is followed only when no other account can change it. Asked only when a
# folder above the file is a link; only the client's exact marker line
# counts, so a missing, older or non-native client leaves the file refused.
private_path_trusted() {
    local file="$1" launcher answer first nl='
'
    case "$OSTYPE" in
        msys*|mingw*|cygwin*)
            launcher=${PSEUDOLIFE_SHIM_LAUNCHER:-}
            [ -n "$launcher" ] || [ -z "${LOCALAPPDATA:-}" ] ||
                launcher="$(cygpath -u "$LOCALAPPDATA")/pseudolife-mcp/bin/pseudolife-mcp.exe"
            [ -z "$launcher" ] || launcher=$(cygpath -u "$launcher") || return 1
            file=$(cygpath -w "$file") || return 1 ;;
        *)
            launcher=${PSEUDOLIFE_SHIM_LAUNCHER:-${XDG_DATA_HOME:-$HOME/.local/share}/pseudolife-mcp/bin/pseudolife-mcp} ;;
    esac
    # Character sets are spelled out, never ranges (tests/test_hook_glob_ranges.py).
    case "$file" in
        /*|[ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz]:\\*|\\\\*) ;;
        *)
            printf '%s\n' "pseudolife-mcp: not reading $file: a folder above it is a link, and a relative path cannot be checked; fix: name the file by its absolute path." >&2
            return 1 ;;
    esac
    if [ -z "$launcher" ] || [ ! -f "$launcher" ] || [ ! -x "$launcher" ]; then
        printf '%s\n' "pseudolife-mcp: not reading $file: a folder above it is a symlink or junction, and no native pseudolife-mcp client is installed to check whether another account can change it; fix: install the native client (rerun the installer)." >&2
        return 1
    fi
    answer=$("$launcher" private-path-check "$file" </dev/null 2>&1)
    # On purpose, stderr is folded into the answer: only this exact line with
    # exit 0 counts, so a warning the client prints on a good run turns it
    # into a refusal (fails closed) rather than being ignored.
    case $?:$answer in
        "0:pseudolife-private-path: trusted") return 0 ;;
        "1:pseudolife-private-path: refused: "*)
            # The client named the link, the cause and the fix.
            printf '%s\n' "${answer#pseudolife-private-path: refused: }" >&2
            return 1 ;;
    esac
    # Installed but no verdict (an older client, a busy runtime, a refused
    # runtime folder): relay its own first line, and its fix when it has one.
    first=${answer%%"$nl"*}
    case $first in
        *"fix:"*)
            printf '%s\n' "pseudolife-mcp: not reading $file: the native client at $launcher could not answer: $first" >&2 ;;
        *)
            printf '%s\n' "pseudolife-mcp: not reading $file: a folder above it is a link, and the native client at $launcher could not answer (${first:-no output}); fix: update the native client (rerun the installer)." >&2 ;;
    esac
    return 1
}

private_regular() {
    local path="$1" maximum="$2" current parent meta linked=""
    case "$OSTYPE" in msys*|mingw*|cygwin*)
        path=$(cygpath -u "$path") || return 1 ;;
    esac
    [ -f "$path" ] && [ ! -L "$path" ] || return 1
    current=$(dirname "$path")
    while [ "$current" != "." ] && [ "$current" != "/" ]; do
        [ ! -L "$current" ] || linked=1
        parent=$(dirname "$current")
        [ "$parent" != "$current" ] || break
        current="$parent"
    done
    meta=$(stat -c '%u %a %h' "$path" 2>/dev/null ||
           stat -f '%u %Lp %l' "$path" 2>/dev/null) || return 1
    set -- $meta
    # Git Bash modes do not describe an NTFS DACL. Keep the regular-file,
    # single-link and size checks, then apply lifecycle.ps1's native ACL rules.
    case "$OSTYPE" in msys*|mingw*|cygwin*)
        [ "${3:-0}" = 1 ] || return 1
        [ "$(wc -c < "$path" 2>/dev/null || echo $((maximum + 1)))" -le "$maximum" ] || return 1
        PSEUDOLIFE_PRIVATE_FILE="$(cygpath -w "$path")" powershell.exe -NoProfile -NonInteractive -Command '
            $ErrorActionPreference = "Stop"
            try {
                # Git Bash can hide this module by converting PSModulePath.
                Import-Module "$PSHOME/Modules/Microsoft.PowerShell.Security/Microsoft.PowerShell.Security.psd1"
                $item = Get-Item -LiteralPath $env:PSEUDOLIFE_PRIVATE_FILE -Force
                if ($item.PSIsContainer -or $item.Length -lt 1 -or
                    ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { exit 1 }
                # A reparse point above it is for the native client to judge
                # (exit 3): links no other account can change are followed,
                # and a cloud-files placeholder is no link at all.
                $linked = $false
                $parent = $item.Directory
                while ($parent) {
                    if ($parent.Attributes -band [IO.FileAttributes]::ReparsePoint) { $linked = $true }
                    $parent = $parent.Parent
                }
                $acl = Get-Acl -LiteralPath $item.FullName
                $owner = ([Security.Principal.NTAccount]$acl.Owner).Translate(
                    [Security.Principal.SecurityIdentifier]).Value
                $current = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
                $allowed = @($acl.Access | Where-Object AccessControlType -eq Allow)
                if (-not $acl.AreAccessRulesProtected -or $owner -ne $current -or -not $allowed) { exit 1 }
                foreach ($rule in $allowed) {
                    $sid = $rule.IdentityReference.Translate(
                        [Security.Principal.SecurityIdentifier]).Value
                    if ($sid -notin $owner, "S-1-3-4") { exit 1 }
                }
                if ($linked) { exit 3 }
                exit 0
            } catch { exit 1 }
        ' </dev/null >/dev/null 2>&1
        case $? in
            0) [ -z "$linked" ] || private_path_trusted "$path" ;;
            3) private_path_trusted "$path" ;;
            *) return 1 ;;
        esac
        return $?
        ;;
    esac
    [ -z "$linked" ] || private_path_trusted "$path" || return 1
    case "${2:-}" in *00) ;; *) return 1 ;; esac
    [ "${1:-x}" = "$(id -u)" ] && [ "${3:-0}" = 1 ] || return 1
    [ "$(wc -c < "$path" 2>/dev/null || echo $((maximum + 1)))" -le "$maximum" ]
}

# Prints the token in the file "$1" when it may go to the daemon address "$2",
# and fails otherwise. A token file that Pseudolife stores for a bank lies
# beside `pseudolife-bank-address`, which holds that bank's address in one
# line. Without that file the token is printed as it is, except in a folder
# `banks/<20 hexadecimal digits>`, where it has to be. This says yes alone
# only when every byte of that file is the address in use, in the spelling
# Pseudolife stores, and one line end. Everything else (another address or
# spelling, a damaged file) the native client answers
# (rust/shim/src/bank_store.rs, the one implementation), and only its exact
# line counts, so a missing or older client lets nothing out. The shell goes
# into the folder and opens the token file first. Where the address file lies
# there, it is compared whole, in one reading, and the token is printed from
# the file that was open before, so the two are one folder's.
token_for_address() (
    file=$1 url=$2 beside=pseudolife-bank-address
    launcher="" answer=""
    case "$OSTYPE" in
        msys*|mingw*|cygwin*) name=${file##*[/\\]} ;;
        *) name=${file##*/} ;;
    esac
    folder=${file%"$name"}
    # -P: a `..` after a link means here what it means to cat.
    CDPATH='' cd -P -- "${folder:-.}" >/dev/null 2>&1 || exit 1
    inside=./$name
    # On Windows a shell stands in a folder's name, not in the folder; the open
    # file keeps Windows from renaming it.
    exec 3<&-
    plain=""
    [ ! -f "$inside" ] || { plain=1; exec 3< "$inside"; } 2>/dev/null
    if [ ! -e "$beside" ] && [ ! -L "$beside" ]; then
        # In a folder that Pseudolife made for a bank, that file was lost. The
        # path keeps the capitals it was given in, which some systems ignore.
        hex='[0123456789abcdefABCDEF]' hex=$hex$hex$hex$hex$hex
        case "$PWD" in
            */[Bb][Aa][Nn][Kk][Ss]/$hex$hex$hex$hex)
                printf '%s\n' "pseudolife-mcp: not sending the token in $file: $beside beside it, which names the address it is for, is missing; fix: on the bank's computer run \`pseudolife-mcp invite <name>\`, then here \`pseudolife-mcp connect <address> --read-code\`." >&2
                exit 1 ;;
        esac
        # The file that was open during the look, not one by its name now.
        if [ -n "$plain" ]; then { cat <&3; } 2>/dev/null; else cat "$inside"; fi
        exit
    fi
    # The stored spelling of the address in use, or nothing where that takes
    # more than adding the port.
    authority=${url#*://}
    case "$authority" in
        *:*[0123456789]) wanted=$url ;;
        *:*) wanted="" ;;
        *)  case "$url" in https://*) wanted=$url:443 ;; *) wanted=$url:80 ;; esac ;;
    esac
    case "$wanted" in
        *[!abcdefghijklmnopqrstuvwxyz0123456789./:-]*|*:0*) wanted="" ;;
    esac
    host=${authority%:*}
    case "$host" in
        *[!0123456789.]*)  # a name, unless it ends in a number
            case "${host##*.}" in [0123456789]*) wanted="" ;; esac ;;
        *.*.*.*.*|0[0123456789]*|*.0[0123456789]*) wanted="" ;;
        *.*.*.*) ;;
        *) wanted="" ;;
    esac
    if [ -n "$wanted" ] && [ -f "$beside" ] && [ ! -L "$beside" ]; then
        for end in $'\n' $'\r\n' ''; do
            if printf '%s%s' "$wanted" "$end" | cmp -s - "$beside"; then
                cat <&3
                exit
            fi
        done
    fi
    case "$OSTYPE" in
        msys*|mingw*|cygwin*)
            launcher=${PSEUDOLIFE_SHIM_LAUNCHER:-}
            [ -n "$launcher" ] || [ -z "${LOCALAPPDATA:-}" ] ||
                launcher="$(cygpath -u "$LOCALAPPDATA")/pseudolife-mcp/bin/pseudolife-mcp.exe"
            [ -z "$launcher" ] || launcher=$(cygpath -u "$launcher") || exit 1 ;;
        *)
            launcher=${PSEUDOLIFE_SHIM_LAUNCHER:-${XDG_DATA_HOME:-$HOME/.local/share}/pseudolife-mcp/bin/pseudolife-mcp} ;;
    esac
    if [ -n "$launcher" ] && [ -f "$launcher" ] && [ -x "$launcher" ]; then
        answer=$("$launcher" token-address-check "$url" "$inside" "$file" </dev/null 2>/dev/null)
        case $?:$answer in
            "0:pseudolife-token-address: same")
                cat <&3
                exit ;;
            "1:pseudolife-token-address: refused: "*)
                # The client named the addresses and the fix.
                printf '%s\n' "pseudolife-mcp: ${answer#pseudolife-token-address: refused: }" >&2
                exit 1 ;;
        esac
    fi
    # Only an address is shown: anything more could hold a password.
    case "${url#*://}" in *[@/?#]*) url="the address in use" ;; esac
    printf '%s\n' "pseudolife-mcp: not sending the token in $file to $url: $beside beside it does not hold that address, and no native client answered whether it means the same one; fix: update the native client (rerun the installer)." >&2
    exit 1
)

# A bank on this computer is asked without the proxy that the environment or
# the user's .curlrc names, which cannot reach it. $1: the bank's address, for
# the requests that follow; any other address keeps the user's own settings.
loopback_is_direct() {
    local host=${1#*://}
    unset -f curl
    case "$host" in \[*) host="${host%%]*}]" ;; *) host=${host%%:*} ;; esac
    case "$host" in
        127.*[!0123456789.]*) return ;;
        127.*|[Ll][Oo][Cc][Aa][Ll][Hh][Oo][Ss][Tt]|"[::1]"|"[0:0:0:0:0:0:0:1]") ;;
        "[::"[Ff][Ff][Ff][Ff]":127."*|"[::"[Ff][Ff][Ff][Ff]":7"[Ff]??":"*) ;;
        *) return ;;
    esac
    curl() { command curl --noproxy '*' "$@"; }
}

# Claude Code's daemon, read the way the other hooks read it: a bare http(s)
# origin, and PSEUDOLIFE_MCP_TOKEN or a private PSEUDOLIFE_MCP_TOKEN_FILE.
URL=${PSEUDOLIFE_MCP_DAEMON_URL:-http://127.0.0.1:8765}
URL=${URL%/}
case "$URL" in http://*|https://*) ;; *) exit 0 ;; esac
case "$URL" in *\?*|*\#*|*@*) exit 0 ;; esac
REST=${URL#*://}
case "$REST" in ''|*/*) exit 0 ;; esac
loopback_is_direct "$URL"
TOKEN="${PSEUDOLIFE_MCP_TOKEN:-}"
if [ -n "${PSEUDOLIFE_MCP_TOKEN_FILE:-}" ]; then
    private_regular "$PSEUDOLIFE_MCP_TOKEN_FILE" 4096 || exit 0
    TOKEN=$(token_for_address "$PSEUDOLIFE_MCP_TOKEN_FILE" "$URL") || exit 0
    TOKEN=${TOKEN//[$'\r\n']/}
    case "$TOKEN" in ''|*[[:space:]]*) exit 0 ;; esac
fi
AUTH=()
[ -n "$TOKEN" ] && AUTH=(-H "Authorization: Bearer $TOKEN")
# -L with no redirects allowed makes a 3xx a failure, so the bearer never
# follows one. Two seconds at most, inside the hook's five.
curl -L -sf -X POST --max-redirs 0 --connect-timeout 1 --max-time 2 "${AUTH[@]}" \
    "$URL/api/hook/subagent?agent=$AGENT&event=$EVENT&child=$CHILD&type=$KIND" \
    >/dev/null 2>&1 </dev/null
exit 0
