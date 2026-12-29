#!/usr/bin/env bash
# Local, change-only coordination alert. Never calls the daemon.
# Every file this hook writes beside the digest is private (0600), as the
# shim's own state is: the native shim refuses markers others can write.
umask 077
# Codex desktop can start hooks without HOME in the environment.
DIGEST_DIR="${PSEUDOLIFE_DIGEST_DIR:-${HOME:-${USERPROFILE:-~}}/.pseudolife-mcp/digests}"
# The installed client does it all (rust/shim/src/cli/plugin_prompt.rs). Exit
# code 0 is its whole answer; any other means that it left stdin unread.
case "${OSTYPE:-}" in
    # Git Bash on Windows: the installers put it under %LOCALAPPDATA%.
    msys*|mingw*|cygwin*) CLIENT=${PSEUDOLIFE_SHIM_LAUNCHER:-${LOCALAPPDATA:+$LOCALAPPDATA/pseudolife-mcp/bin/pseudolife-mcp.exe}} ;;
    *) CLIENT=${PSEUDOLIFE_SHIM_LAUNCHER:-${XDG_DATA_HOME:-${HOME:-${USERPROFILE:-~}}/.local/share}/pseudolife-mcp/bin/pseudolife-mcp} ;;
esac
# Its folder changes with every installed client. A client older than this
# mode exits 2, and is asked again only after such a change; without the
# digests' folder, where that is remembered, no client is asked.
DECLINED="$DIGEST_DIR/plugin-prompt.declined"
if [ -d "$DIGEST_DIR" ] && [ -f "$CLIENT" ] && [ -s "$CLIENT" ] && [ -x "$CLIENT" ] &&
        [ ! "$DECLINED" -nt "${CLIENT%[/\\]*}" ]; then
    # The client is told the folder: its own default is the Windows profile's,
    # which HOME may not be. In a group, because bash itself reports a client
    # that crashes. A failure in a list does not end this script under `set -e`.
    { PSEUDOLIFE_DIGEST_DIR="$DIGEST_DIR" "$CLIENT" plugin-prompt board; } 2>/dev/null && exit 0
    [ $? != 2 ] || { : > "$DECLINED"; } 2>/dev/null || :
fi
# The same work for a client that is older.
INPUT=$(cat 2>/dev/null)
# The payload also carries the user's prompt, which may quote the literal
# "session_id" — and Codex serialises the prompt field before session_id.
# Only a top-level key counts: preceded by { or , (plus whitespace), never
# by a backslash, which is how the same characters look inside the escaped
# prompt string. Then accept only an id-shaped value.
SID=$(printf '%s' "$INPUT" | grep -o '[{,][[:space:]]*"session_id"[[:space:]]*:[[:space:]]*"[^"\\]*"' 2>/dev/null |
      head -1 | sed 's/.*:[[:space:]]*"\([^"]*\)"$/\1/')
# Character sets are spelled out, never ranges: macOS's bash 3.2 matches
# a range by locale collation, where a-f takes upper case and 0-9 takes
# digits such as the superscript two (tests/test_hook_glob_ranges.py).
case "$SID" in ''|*[!ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-]*) SID="" ;; esac
[ "${#SID}" -le 128 ] || SID=""
if [ -n "$SID" ] && [ -d "$DIGEST_DIR" ]; then
    # A pipeline's status is its last command's, so the fallback lives
    # inside the group, not after it.
    KEY=$(printf '%s' "$SID" | { sha256sum 2>/dev/null || shasum -a 256 2>/dev/null; } | cut -c1-64)
    # A generic turn stamp is not queue consumption. The local helper checks
    # the complete system-generated prompt against this thread's nonce.
    PENDING="$DIGEST_DIR/$KEY.bell-pending"
    if [ -f "$PENDING" ] && [ ! -L "$PENDING" ]; then
        case "${OSTYPE:-}" in
            msys*|mingw*|cygwin*)
                # Git Bash on Windows: the installers put it under %LOCALAPPDATA%.
                LAUNCHER=${PSEUDOLIFE_SHIM_LAUNCHER:-}
                [ -n "$LAUNCHER" ] || [ -z "${LOCALAPPDATA:-}" ] ||
                    LAUNCHER="$LOCALAPPDATA/pseudolife-mcp/bin/pseudolife-mcp.exe"
                [ -z "$LAUNCHER" ] || LAUNCHER=$(cygpath -u "$LAUNCHER" 2>/dev/null) || LAUNCHER="" ;;
            *)
                LAUNCHER="${PSEUDOLIFE_SHIM_LAUNCHER:-${XDG_DATA_HOME:-${HOME:-${USERPROFILE:-~}}/.local/share}/pseudolife-mcp/bin/pseudolife-mcp}" ;;
        esac
        if [ -n "$LAUNCHER" ] && [ -f "$LAUNCHER" ]; then
            printf '%s' "$INPUT" | "$LAUNCHER" doorbell-prompt-seen >/dev/null 2>&1 || true
        elif command -v pseudolife-mcp >/dev/null 2>&1; then
            printf '%s' "$INPUT" | pseudolife-mcp doorbell-prompt-seen >/dev/null 2>&1 || true
        fi
    fi
    # The record is followed only while it is confirmed for this very
    # session (line 2). The env id equals the stdin id only in a hook Claude
    # Code started for this session; a host run from a Claude Bash command
    # inherits both variables from the outer session and must not follow it.
    case "${CLAUDE_PID:-}" in
        ''|*[!0123456789]*) ;;
        *)
            RECORD="$DIGEST_DIR/claude-$CLAUDE_PID.host"
            if [ -n "$KEY" ] && [ "${CLAUDE_CODE_SESSION_ID:-}" = "$SID" ] &&
                    [ -f "$RECORD" ] && [ ! -L "$RECORD" ]; then
                SHIM="" FOR=""
                { IFS= read -r SHIM; IFS= read -r FOR; } 2>/dev/null < "$RECORD"
                case "$SHIM" in ''|*[!0123456789abcdef]*) SHIM="" ;; esac
                if [ "${#SHIM}" -eq 64 ] && [ "$FOR" = "$KEY" ]; then
                    KEY="$SHIM"
                fi
            fi
            ;;
    esac
    FILE="$DIGEST_DIR/$KEY.txt"
    # When this turn began, for the Stop hook's park gate (v49): it asks the
    # daemon whether the session parked since then. Best effort.
    if [ -n "$KEY" ]; then
        printf '%s\n' "$(date +%s)" > "$DIGEST_DIR/$KEY.turn.$$" 2>/dev/null &&
            mv -f "$DIGEST_DIR/$KEY.turn.$$" "$DIGEST_DIR/$KEY.turn" 2>/dev/null ||
            rm -f "$DIGEST_DIR/$KEY.turn.$$" 2>/dev/null
        # The turn's place in order (board wake across hosts, §4.5): one line,
        # a decimal counter this hook alone raises, so the Stop hook's
        # turn-end record and the daemon can order turns without comparing
        # clocks. A missing or malformed counter starts again at 1. The
        # shim's clean close and its 24-hour sweep never delete it, so it
        # keeps rising across a release and resume. Codex runs this script
        # only off Windows and nothing reads its counter: no Codex row is
        # stood down for T3 rings.
        SEQ_FILE="$DIGEST_DIR/$KEY.turn-seq"
        SEQ=""
        if [ -f "$SEQ_FILE" ] && [ ! -L "$SEQ_FILE" ]; then
            IFS= read -r SEQ < "$SEQ_FILE" 2>/dev/null
            SEQ=${SEQ%$'\r'}
        fi
        case "$SEQ" in ''|*[!0123456789]*) SEQ=0 ;; esac
        [ "${#SEQ}" -le 12 ] || SEQ=0
        SEQ=$((10#$SEQ + 1))
        [ "${#SEQ}" -le 12 ] || SEQ=1
        if [ ! -L "$SEQ_FILE" ]; then
            printf '%s\n' "$SEQ" > "$SEQ_FILE.$$" 2>/dev/null &&
                mv -f "$SEQ_FILE.$$" "$SEQ_FILE" 2>/dev/null ||
                rm -f "$SEQ_FILE.$$" 2>/dev/null
        fi
    fi
    if [ -n "$KEY" ] && [ -f "$FILE" ] && [ ! -L "$FILE" ]; then
        SEEN="$DIGEST_DIR/$KEY.seen"
        # One read, one snapshot: the writer replaces the file atomically.
        CONTENT=$(tr -d '\r' < "$FILE")
        WATERMARK=${CONTENT%%$'\n'*}
        LAST=$(cat "$SEEN" 2>/dev/null | tr -d '\r\n ')
        case "$WATERMARK" in ''|*[!0123456789]*) WATERMARK="" ;; esac
        case "$LAST" in ''|*[!0123456789]*) LAST=0 ;; esac
        # SessionStart's flag after a resume, compaction or /clear: print
        # the digest again unless something showed it since (the marker
        # moved past the value the flag names).
        AGAIN=""
        REPRINT="$DIGEST_DIR/$KEY.reprint"
        if [ -f "$REPRINT" ] && [ ! -L "$REPRINT" ]; then
            AT=$(tr -d '\r\n ' 2>/dev/null < "$REPRINT")
            case "$AT" in ''|*[!0123456789]*) AT=$LAST ;; esac
            [ "$LAST" -le "$AT" ] 2>/dev/null && AGAIN=1
        fi
        PRINTED=0
        if [ -n "$WATERMARK" ] && { [ "$WATERMARK" -gt "$LAST" ] || [ -n "$AGAIN" ]; }; then
            BODY=""
            case "$CONTENT" in *$'\n'*) BODY=${CONTENT#*$'\n'} ;; esac
            if [ -n "$BODY" ]; then
                printf '%s\n' "$BODY"
                PRINTED=$(( ${#BODY} + 1 ))
            fi
            [ "$WATERMARK" -gt "$LAST" ] && printf '%s\n' "$WATERMARK" > "$SEEN" 2>/dev/null
        fi
        # Measurement ledger: when, which session, which watermark, bytes added.
        LEDGER="$DIGEST_DIR/ledger.log"
        if [ -f "$LEDGER" ] && [ "$(wc -c < "$LEDGER" 2>/dev/null || echo 0)" -gt 1048576 ]; then
            tail -n 2000 "$LEDGER" > "$LEDGER.tmp" 2>/dev/null && mv "$LEDGER.tmp" "$LEDGER" 2>/dev/null
        fi
        printf '%s\thook\t%s\t%s\t%s\n' "$(date +%s)" "${KEY:0:8}" "${WATERMARK:-0}" "$PRINTED" >> "$LEDGER" 2>/dev/null
    fi
    # The flag asks for one prompt only, digest or not.
    [ -n "$KEY" ] && rm -f "$DIGEST_DIR/$KEY.reprint" 2>/dev/null
fi

exit 0
