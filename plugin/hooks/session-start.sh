#!/usr/bin/env bash
# Pseudolife-MCP SessionStart hook — stdout becomes session context.
# Serves the memory-loop instructions + briefing from the running daemon;
# must never break a session start (always exits 0). With `memory-policy` it
# serves the separate memory-policy output, and with `memory-changes`
# (sourced by user-prompt-submit.sh) the per-turn memory-change note.
#
# Runs under Git Bash on Windows and bash/sh everywhere else. curl, plus
# native PowerShell for Windows ACL checks; no pip, node or Python needed.
# Every file this hook writes beside the digest is private (0600), as the
# shim's own state is: the native shim refuses markers others can write.
umask 077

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
        # Three Windows runs (2026-09-28), including Git Bash launch:
        # 0.344-0.375 s each; native ACL parity justifies this cost.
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
# Whether the saved connection holds an address and a login for it that can both
# be read. It was saved as a whole, so it then counts before every variable that
# Codex inherited. Anything else is for the checks below.
saved_pair() {
    local token
    [ -n "$1" ] && [ -n "$2" ] && private_regular "$2" 4096 || return 1
    token=$(token_for_address "$2" "${1%/}" 2>/dev/null) || return 1
    case "${token%$'\r'}" in ''|*[[:space:]]*) return 1 ;; esac
}
# Reads the address and the token file of the saved connection from the file in
# one read. False when it is not as `connect`, `update` and the installers write
# it.
read_connection() {
    local first version url file last more=""
    {
        IFS= read -r first && IFS= read -r version && IFS= read -r url &&
            IFS= read -r file && IFS= read -r last &&
            ! IFS= read -r more && [ -z "$more" ]
    } < "$1" || return 1
    [ "$first$version$last" = '{  "version": 1,}' ] || return 1
    URL_B64=$(printf '%s\n' "$url" |
        sed -n 's/^  "daemon_url": "\([A-Za-z0-9+\/=]*\)",$/\1/p')
    TOKEN_FILE_B64=$(printf '%s\n' "$file" |
        sed -n 's/^  "token_file": "\([A-Za-z0-9+\/=]*\)"$/\1/p')
}
decode_connection_value() {
    if value=$(printf '%s' "$1" | base64 --decode 2>/dev/null); then
        printf '%s' "$value"
    else
        printf '%s' "$1" | base64 -D 2>/dev/null
    fi
}

CONNECTION_HOME="${CODEX_HOME:-${HOME}/.codex}"
CONNECTION="${CONNECTION_HOME}/pseudolife/connection.json"
MANAGED_URL=""
MANAGED_TOKEN_FILE=""
MANAGED_CONNECTION=""
CONNECTION_ERROR=""
CODEX_HOOK_CONTEXT=""
if [ "${PSEUDOLIFE_CODEX_HOOK:-}" = 1 ] ||
        { [ -n "${PLUGIN_ROOT:-}" ] &&
          [ "${PLUGIN_ROOT}" = "${CLAUDE_PLUGIN_ROOT:-}" ]; }; then
    CODEX_HOOK_CONTEXT=1
fi
if [ -n "$CODEX_HOOK_CONTEXT" ] && [ -e "$CONNECTION" ]; then
    if ! private_regular "$CONNECTION" 16384 || ! read_connection "$CONNECTION"; then
        CONNECTION_ERROR=1
    else
        MANAGED_URL=$(decode_connection_value "$URL_B64")
        MANAGED_TOKEN_FILE=$(decode_connection_value "$TOKEN_FILE_B64")
        [ -n "$MANAGED_URL" ] || CONNECTION_ERROR=1
        [ -n "$CONNECTION_ERROR" ] || MANAGED_CONNECTION=1
    fi
fi

MANAGED_TOKENLESS=""
SAVED_PAIR=""
if [ -n "$MANAGED_CONNECTION" ] && [ -z "$MANAGED_TOKEN_FILE" ]; then
    MANAGED_TOKENLESS=1
    EXPLICIT_URL=""
    TOKEN_FILE=""
elif [ -n "$MANAGED_CONNECTION" ] &&
        [ -n "${PSEUDOLIFE_MCP_DAEMON_URL:-}${PSEUDOLIFE_MCP_TOKEN_FILE:-}" ] &&
        saved_pair "$MANAGED_URL" "$MANAGED_TOKEN_FILE"; then
    SAVED_PAIR=1
    EXPLICIT_URL=""
    TOKEN_FILE=$MANAGED_TOKEN_FILE
else
    EXPLICIT_URL="${PSEUDOLIFE_MCP_DAEMON_URL:-}"
    TOKEN_FILE="${PSEUDOLIFE_MCP_TOKEN_FILE:-$MANAGED_TOKEN_FILE}"
fi
if [ -n "$EXPLICIT_URL" ] && [ -n "$MANAGED_URL" ] &&
        [ "${EXPLICIT_URL%/}" != "${MANAGED_URL%/}" ]; then
    CONNECTION_ERROR=1
fi
if [ -z "$MANAGED_TOKENLESS$SAVED_PAIR" ] && [ -n "$MANAGED_URL" ] &&
        [ -n "${PSEUDOLIFE_MCP_TOKEN_FILE:-}" ] &&
        { [ -z "$EXPLICIT_URL" ] ||
          [ "${EXPLICIT_URL%/}" != "${MANAGED_URL%/}" ]; }; then
    CONNECTION_ERROR=1
fi
URL="${EXPLICIT_URL:-${MANAGED_URL:-http://127.0.0.1:8765}}"
URL="${URL%/}"
case "$URL" in
    http://*|https://*) ;;
    *) CONNECTION_ERROR=1 ;;
esac
AUTHORITY="${URL#*://}"; AUTHORITY="${AUTHORITY%%/*}"
case "$AUTHORITY" in ""|*@*) CONNECTION_ERROR=1 ;; esac
case "$URL" in *\?*|*\#*) CONNECTION_ERROR=1 ;; esac
URL_REST="${URL#*://}"
case "$URL_REST" in */*) CONNECTION_ERROR=1 ;; esac
loopback_is_direct "$URL"

TOKEN=""
if [ -z "$MANAGED_TOKENLESS" ]; then TOKEN="${PSEUDOLIFE_MCP_TOKEN:-}"; fi
if [ -n "$TOKEN_FILE" ]; then
    TOKEN=""
    if ! private_regular "$TOKEN_FILE" 4096 || ! TOKEN=$(token_for_address "$TOKEN_FILE" "$URL"); then
        CONNECTION_ERROR=1
    else
        # A file saved with a CRLF line end (Notepad, Set-Content) ends in CR.
        TOKEN=${TOKEN%$'\r'}
        # grep reads lines, so a newline inside the token is checked apart.
        if [ -z "$TOKEN" ] || [ "$TOKEN" != "${TOKEN//$'\n'/}" ] || printf '%s' "$TOKEN" | LC_ALL=C grep -q '[[:space:]]'; then
            CONNECTION_ERROR=1
        fi
    fi
fi

AUTH=()
if [ -z "$CONNECTION_ERROR" ] && [ -n "$TOKEN" ]; then
    AUTH=(-H "Authorization: Bearer $TOKEN")
fi

# Claude Code delivers hook input as JSON on stdin (session_id is a
# documented common field). curl+sed only — no jq/python on the host.
INPUT=$(cat 2>/dev/null || true)
SID=$(printf '%s' "$INPUT" | sed -n 's/.*"session_id"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -1)
SRC=$(printf '%s' "$INPUT" | sed -n 's/.*"source"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -1)
[ -n "$SRC" ] || SRC=$(printf '%s' "$INPUT" | sed -n 's/.*"session_start_reason"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -1)
# Both go into query strings: only an id-shaped value counts, with the
# character set coordination-prompt.sh uses (spelled out, never a range:
# tests/test_hook_glob_ranges.py).
case "$SID" in *[!ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-]*) SID="" ;; esac
[ "${#SID}" -le 128 ] || SID=""
case "$SRC" in *[!ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-]*) SRC="" ;; esac
[ "${#SRC}" -le 64 ] || SRC=""
# The per-turn memory-change note (user-prompt-submit.sh sources this script
# with `memory-changes`): one request per turn, printing only when memory
# changed since this session's last note (new lessons, other sessions'
# status notes). The cursor lives in <digest dir>/<sha256(session id)>.mark
# and is saved only after printing, so a request that failed or timed out
# asks for the same window next turn. Silent on every failure: the
# SessionStart hook reports a down daemon or a bad credential.
if [ "${1:-}" = memory-changes ]; then
    [ -z "$CONNECTION_ERROR" ] || exit 0
    # The payload also carries the user's prompt, which may quote
    # "session_id": only a top-level key counts, as in coordination-prompt.sh.
    SID=$(printf '%s' "$INPUT" | grep -o '[{,][[:space:]]*"session_id"[[:space:]]*:[[:space:]]*"[^"\\]*"' 2>/dev/null |
          head -1 | sed 's/.*:[[:space:]]*"\([^"]*\)"$/\1/')
    # Character sets are spelled out, never ranges: macOS's bash 3.2 matches
    # a range by locale collation, where a-f takes upper case and 0-9 takes
    # digits such as the superscript two (tests/test_hook_glob_ranges.py).
    case "$SID" in ''|*[!ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-]*) exit 0 ;; esac
    [ "${#SID}" -le 128 ] || exit 0
    MARK_DIR="${PSEUDOLIFE_DIGEST_DIR:-${HOME:-${USERPROFILE:-~}}/.pseudolife-mcp/digests}"
    KEY=$(printf '%s' "$SID" | { sha256sum 2>/dev/null || shasum -a 256 2>/dev/null; } | cut -c1-64)
    case "$KEY" in *[!0123456789abcdef]*) exit 0 ;; esac
    [ "${#KEY}" -eq 64 ] || exit 0
    MARK="$MARK_DIR/$KEY.mark"
    SINCE=""
    if [ -f "$MARK" ] && [ ! -L "$MARK" ]; then
        IFS= read -r SINCE 2>/dev/null < "$MARK"
    fi
    SINCE=${SINCE%$'\r'}
    case "$SINCE" in ''|*[!0123456789.]*) SINCE="" ;; esac
    [ "${#SINCE}" -le 22 ] || SINCE=""
    # The session's board address (<key>.agent, which the shim writes beside
    # its digest): the daemon appends the maintainer's conductor's one-line
    # reminder to this same answer, and nothing for any other session. The
    # shim keys its files by its launch id, so a Claude Code hook follows the
    # process record while line 2 confirms it for this session, as
    # coordination-prompt.sh does; the cursor above stays this session's own.
    AGENT_KEY=$KEY
    if [ -z "$CODEX_HOOK_CONTEXT" ]; then
        case "${CLAUDE_PID:-}" in
            ''|*[!0123456789]*) ;;
            *)
                RECORD="$MARK_DIR/claude-$CLAUDE_PID.host"
                if [ "${CLAUDE_CODE_SESSION_ID:-}" = "$SID" ] &&
                        [ -f "$RECORD" ] && [ ! -L "$RECORD" ]; then
                    SHIM="" FOR=""
                    { IFS= read -r SHIM; IFS= read -r FOR; } 2>/dev/null < "$RECORD"
                    case "$SHIM" in ''|*[!0123456789abcdef]*) SHIM="" ;; esac
                    [ "${#SHIM}" -eq 64 ] && [ "$FOR" = "$KEY" ] && AGENT_KEY=$SHIM
                fi
                ;;
        esac
    fi
    AGENT_ID=""
    AGENT_FILE="$MARK_DIR/$AGENT_KEY.agent"
    if [ -f "$AGENT_FILE" ] && [ ! -L "$AGENT_FILE" ]; then
        IFS= read -r AGENT_ID 2>/dev/null < "$AGENT_FILE"
        AGENT_ID=${AGENT_ID%$'\r'}
        case "$AGENT_ID" in *[!0123456789abcdef]*) AGENT_ID="" ;; esac
        [ "${#AGENT_ID}" -eq 32 ] || AGENT_ID=""
    fi
    # One attempt, no retry: at most about 2 s of the 5 s hook budget.
    BODY=$(curl -L --max-redirs 0 -sf --connect-timeout 1 --max-time 2 \
        "${AUTH[@]}" "${URL}/api/hook/memory-changes?session_id=${SID}${SINCE:+&since=${SINCE}}${AGENT_ID:+&agent=${AGENT_ID}}" \
        2>/dev/null) || exit 0
    TOKEN=${BODY%%$'\n'*}
    case "$TOKEN" in ''|*[!0123456789.]*) exit 0 ;; esac
    [ "${#TOKEN}" -le 22 ] || exit 0
    NOTE=""
    case "$BODY" in *$'\n'*) NOTE=${BODY#*$'\n'} ;; esac
    if [ ! -d "$MARK_DIR" ]; then
        mkdir -p "$MARK_DIR" 2>/dev/null && chmod 700 "$MARK_DIR" 2>/dev/null
    fi
    # A cursor that cannot be saved would repeat the same note every turn:
    # stay silent instead.
    [ -d "$MARK_DIR" ] && [ -w "$MARK_DIR" ] && [ ! -L "$MARK" ] || exit 0
    [ ! -e "$MARK" ] || [ -w "$MARK" ] || exit 0
    if [ ! -f "$MARK" ]; then
        # A session's first note: marks of sessions gone a month go too.
        find "$MARK_DIR" -maxdepth 1 -type f -name '*.mark' -mtime +30 -delete 2>/dev/null
    fi
    [ -z "$NOTE" ] || printf '%s\n' "$NOTE"
    printf '%s\n' "$TOKEN" 2>/dev/null > "$MARK"
    exit 0
fi
# The separate memory-policy hook (hooks.json runs this script again with
# `memory-policy`): the full memory-loop block when the daemon's
# memory_policy variant is full_separate_hook, otherwise an empty body and
# no context. A hook output of its own, so the block never shares the
# briefing's budget. Silent on any failure: the main hook reports an
# unreachable daemon.
if [ "${1:-}" = memory-policy ]; then
    [ -z "$CONNECTION_ERROR" ] || exit 0
    PQS=""
    [ -n "$SID" ] && PQS="?session_id=${SID}&source=${SRC}"
    curl -L --max-redirs 0 -sf --max-time 5 --retry 1 --retry-delay 1 \
        "${AUTH[@]}" "${URL}/api/hook/memory-policy${PQS}" || true
    exit 0
fi
# The plugin release this hook runs from, read beside the script so the
# daemon can open the briefing with a notice when the two differ (a cached
# plugin moves only on an update; the daemon on every deploy). It lives in
# release.json, not the manifest: Claude Code names its cache folder by the
# manifest version, and the plugin carries none there so that each update
# installs beside the copy running sessions use. A copy without release.json
# beside it (Codex's content-addressed hooks) sends nothing. Only a
# version-shaped value goes on the wire.
PLUGIN_VERSION=$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([0-9A-Za-z.+-]*\)".*/\1/p' \
    "${CLAUDE_PLUGIN_ROOT:-$(dirname "$0")/..}/release.json" 2>/dev/null | head -1)
# A digest of the hook scripts beside this one, so the daemon can tell
# a cached plugin at its own version apart from its own hooks (the version
# only moves with a release). Same function as pseudolife_memory.plugin_hooks
# and lifecycle.ps1: SHA-256 over `name NUL bytes NUL`, CRLF read as LF.
hooks_digest() {  # $1 = directory
    local name
    for name in lifecycle.ps1 session-start.sh user-prompt-submit.sh coordination-start.sh coordination-prompt.sh session-end.sh stop-wake.sh subagent-board-guard.sh subagent-board.sh; do
        [ -f "$1/$name" ] || return 1
    done
    for name in lifecycle.ps1 session-start.sh user-prompt-submit.sh coordination-start.sh coordination-prompt.sh session-end.sh stop-wake.sh subagent-board-guard.sh subagent-board.sh; do
        printf '%s\0' "$name"; tr -d '\r' < "$1/$name"; printf '\0'
    done | { sha256sum 2>/dev/null || shasum -a 256 2>/dev/null; } | cut -c1-64
}
PLUGIN_HOOKS_DIGEST=$(hooks_digest "$(dirname "$0")" 2>/dev/null) || PLUGIN_HOOKS_DIGEST=""
case "$PLUGIN_HOOKS_DIGEST" in
    *[!0123456789abcdef]*) PLUGIN_HOOKS_DIGEST="" ;;
esac
[ "${#PLUGIN_HOOKS_DIGEST}" -eq 64 ] || PLUGIN_HOOKS_DIGEST=""
QS=""
[ -n "$SID" ] && QS="?session_id=${SID}&source=${SRC}"
if [ -n "$PLUGIN_VERSION" ]; then
    # `+` (a local version label) would decode to a space server-side.
    QS="${QS:-?}${QS:+&}plugin_version=${PLUGIN_VERSION//+/%2B}"
fi
if [ -n "$PLUGIN_HOOKS_DIGEST" ]; then
    QS="${QS:-?}${QS:+&}plugin_hooks_digest=${PLUGIN_HOOKS_DIGEST}"
fi
# The session's project, by name only, so the daemon can show the lessons
# that fit it (issue #1515): in a repository, the origin remote's repository
# name when the origin is a remote URL (a scheme URL other than file://, or
# scp-form host:path), else the main checkout's folder name (a worktree
# gives its main checkout's); outside one, this folder's name. Never a path,
# and nothing from the home folder or a filesystem root, nor a repository
# rooted at either (dotfiles at home). Same rule as lifecycle.ps1 and the
# native client's `briefing` (rust/shim/src/cli/project_name.rs).
LETTERS=ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz
unnamed_dir() {
    local here home
    case "$1" in
        /|/[$LETTERS]|/[$LETTERS]/) return 0 ;;
    esac
    here=$(cd "$1" 2>/dev/null && pwd -P) || here=$1
    home=$(cd "${HOME:-/}" 2>/dev/null && pwd -P) || home=${HOME:-/}
    [ "$here" = / ] || [ "$here" = "$home" ]
}
# The path part of a remote URL: after the authority of a scheme:// URL
# (any scheme but file), or after the colon of host:path (a colon before any
# slash, a host of two or more characters so a drive letter is not one, no
# backslash). Nothing for a local path, whose folder may be the user's.
remote_path() {
    local url=$1 scheme rest host
    case "$url" in
        *://*)
            scheme=${url%%://*}
            case "$scheme" in
                ''|[!$LETTERS]*|*[!${LETTERS}0123456789+.-]*|[Ff][Ii][Ll][Ee]) return 0 ;;
            esac
            rest=${url#*://}
            case "$rest" in */*) printf '%s' "${rest#*/}" ;; esac
            ;;
        *:*)
            host=${url%%:*}
            case "$host" in */*) return 0 ;; esac
            case "$url" in *\\*) return 0 ;; esac
            [ "${#host}" -gt 1 ] && printf '%s' "${url#*:}"
            ;;
    esac
    return 0
}
project_name() {
    local dir="$PWD" url path common checkout name
    unnamed_dir "$dir" && return 0
    # --git-common-dir prints a path relative to $dir, or an absolute one.
    if common=$(git -C "$dir" rev-parse --git-common-dir 2>/dev/null) &&
       [ -n "$common" ] && checkout=$(cd "$dir" && cd "$common" 2>/dev/null && pwd -P); then
        case "${checkout##*/}" in
            .git) checkout=${checkout%/*} ;;
        esac
        # A repository rooted at home or a root names nothing, whatever its
        # origin says.
        [ -n "$checkout" ] || return 0
        unnamed_dir "$checkout" && return 0
        url=$(git -C "$dir" config --get remote.origin.url 2>/dev/null) || url=""
        path=$(remote_path "$url")
        while [ "${path%/}" != "$path" ]; do path=${path%/}; done
        path=${path%.git}
        name=${path##*/}
        name=${name##*\\}
        if [ -z "$name" ]; then
            name=${checkout##*/}
            name=${name%.git}
        fi
    else
        name=${dir##*/}
    fi
    case "$name" in *[[:cntrl:]]*) return 0 ;; esac
    [ -n "$name" ] && [ "${#name}" -le 100 ] || return 0
    printf '%s' "$name"
}
url_encode() {
    local LC_ALL=C s="$1" out="" c i
    for ((i = 0; i < ${#s}; i++)); do
        c=${s:i:1}
        case "$c" in
            [ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._~-]) out+=$c ;;
            *) out+=%$(printf '%s' "$c" | od -An -tx1 | tr -d ' \n' | tr abcdef ABCDEF) ;;
        esac
    done
    printf '%s' "$out"
}
PROJECT=$(project_name 2>/dev/null) || PROJECT=""
if [ -n "$PROJECT" ]; then
    QS="${QS:-?}${QS:+&}project=$(url_encode "$PROJECT")"
fi
# The shim launcher (pseudolife_memory/runtimes.py), when PATH does not find
# it: the installers do not put its directory on PATH, so the served update
# notices name it by its path instead of a bare `pseudolife-mcp`. The daemon
# shape-checks it before it reaches the model's context.
# Git Bash on Windows (Claude Code runs the .sh hooks there) finds it under
# %LOCALAPPDATA%, as private_path_trusted() above does, and names it by its
# drive path with forward slashes (cygpath -m), which runs as typed in both
# Git Bash and PowerShell; backslashes would be stripped by Git Bash.
SHOWN_LAUNCHER=""
case "${OSTYPE:-}" in
    msys*|mingw*|cygwin*)
        LAUNCHER=${PSEUDOLIFE_SHIM_LAUNCHER:-}
        [ -n "$LAUNCHER" ] || [ -z "${LOCALAPPDATA:-}" ] ||
            LAUNCHER="$LOCALAPPDATA/pseudolife-mcp/bin/pseudolife-mcp.exe"
        [ -z "$LAUNCHER" ] || LAUNCHER=$(cygpath -u "$LAUNCHER" 2>/dev/null) || LAUNCHER=""
        [ -z "$LAUNCHER" ] || SHOWN_LAUNCHER=$(cygpath -m "$LAUNCHER" 2>/dev/null) || LAUNCHER="" ;;
    *)
        LAUNCHER="${PSEUDOLIFE_SHIM_LAUNCHER:-${XDG_DATA_HOME:-$HOME/.local/share}/pseudolife-mcp/bin/pseudolife-mcp}"
        SHOWN_LAUNCHER=$LAUNCHER ;;
esac
if [ -n "$LAUNCHER" ] && [ -f "$LAUNCHER" ]; then
    FOUND=$(command -v pseudolife-mcp 2>/dev/null || true)
    if [ -z "$FOUND" ] || ! [ "$FOUND" -ef "$LAUNCHER" ]; then
        ENCODED=$(printf '%s' "$SHOWN_LAUNCHER" | sed -e 's/%/%25/g' -e 's/ /%20/g' -e 's/+/%2B/g' \
            -e 's/&/%26/g' -e 's/#/%23/g' -e 's/\\/%5C/g' -e 's/\[/%5B/g' -e 's/\]/%5D/g')
        QS="${QS:-?}${QS:+&}launcher=${ENCODED}"
    fi
fi
# One retry bridges the daemon's short maintenance stalls (CMS autosave
# ~1.5s, dream-sweep tick; measured 2026-09-01 against a 1,123-entry bank)
# that can hold the service lock past a single attempt's timeout — a
# healthy daemon must not read as down. Plain --retry already treats a
# timeout as transient (--retry-all-errors would break curl < 7.71 at
# option parsing, killing the hook outright on older LTS hosts). Worst
# case 5+1+5=11s, inside the hook's 15s budget in hooks.json (guard-tested
# in tests/test_plugin_packaging.py). Registration is idempotent per
# session_id, so a retry after a half-completed first attempt is safe.
if [ -n "$CONNECTION_ERROR" ]; then
    echo "Pseudolife-MCP: session briefing unavailable because the managed connection or credential file is invalid."
    exit 0
fi
curl -L --max-redirs 0 -sf --max-time 5 --retry 1 --retry-delay 1 \
    "${AUTH[@]}" "${URL}/api/hook/session-start${QS}" || \
    echo "Pseudolife-MCP: the memory daemon did not answer the session-start hook. Try memory_stats before treating memory as offline; then check the configured daemon and credential files."

exit 0
