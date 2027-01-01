#!/usr/bin/env bash
# pg_dump the Pseudolife-MCP database to data/backups/ with 7-day rotation,
# plus a tar of the daemon state volume (config.yaml, the deep dream's graph
# snapshots, a custom hook-instructions.md, the record of the last backup and
# any files from before schema v57). Facts and documents are in the bank, so
# the dump carries them.
# Bash port of ops/backup.ps1 for Linux/macOS hosts.
#
#   ops/backup.sh                  # dump into <repo>/data/backups
#   ops/backup.sh --keep-days 30
#   ops/backup.sh --keep-days 0   # remove every backup a day old or more (on macOS: every earlier one)
#   ops/backup.sh --mirror-keep 2  # cap the mirror at the newest 2 per kind
#   ops/backup.sh --accept-row-drop  # rotate despite a held row-count gate
#   ops/backup.sh --no-rotate      # remove nothing older, here or on the mirror
#
# Runs pg_dump INSIDE the container (no local postgres client needed).
# Each dump gets a pseudolife_manifest-<stamp>.json of its per-table row
# counts; a copy goes into the daemon, where /health reports it as
# last_backup. Row-count gate (see ops/backup.ps1): when entries, facts or
# lessons fell by more than --max-row-drop-percent (default 25) against the
# last manifest that was not itself held, the new dump is kept and nothing
# older is deleted, locally or on the mirror, until --accept-row-drop.
# Off-disk mirror: point --mirror-dir (or PSEUDOLIFE_BACKUP_MIRROR) at a
# folder on ANOTHER disk / synced share. Mirror failure warns, never throws —
# the primary backup already succeeded and deploys must not abort because a
# mirror drive is unplugged. --mirror-keep (or PSEUDOLIFE_BACKUP_MIRROR_KEEP)
# caps the mirror at the newest N files by filename stamp — cloud-synced
# folders have untrustworthy mtimes and metered space; 0 = age-based. This
# run's complete copy always stays: beside N dumps with a tag in their name,
# which sort above it, the mirror holds one more than N.
set -euo pipefail

CONTAINER="pseudolife-mcp-postgres"
DAEMON_CONTAINER="pseudolife-mcp-daemon"
DB="pseudolife_memory"
DB_USER="pseudolife"
OUT_DIR=""
KEEP_DAYS=7
MIRROR_DIR="${PSEUDOLIFE_BACKUP_MIRROR:-}"
MIRROR_KEEP="${PSEUDOLIFE_BACKUP_MIRROR_KEEP:-0}"
MAX_ROW_DROP_PERCENT=25
ACCEPT_ROW_DROP=0
NO_ROTATE=0

# One word of a command that a person can paste into a shell.
shell_word() {
    case "$1" in
        ''|*[!A-Za-z0-9_./:@%+=,-]*) printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")" ;;
        *) printf '%s' "$1" ;;
    esac
}

# The container, database and login options that differ from the defaults, as
# a printed command must repeat them to reach the same bank.
target_options() {
    [ "$CONTAINER" = pseudolife-mcp-postgres ] || printf ' --container %s' "$(shell_word "$CONTAINER")"
    [ "$DAEMON_CONTAINER" = pseudolife-mcp-daemon ] || printf ' --daemon-container %s' "$(shell_word "$DAEMON_CONTAINER")"
    [ "$DB" = pseudolife_memory ] || printf ' --db %s' "$(shell_word "$DB")"
    [ "$DB_USER" = pseudolife ] || printf ' --user %s' "$(shell_word "$DB_USER")"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --container)   CONTAINER="$2"; shift 2 ;;
        --daemon-container) DAEMON_CONTAINER="$2"; shift 2 ;;
        --db)          DB="$2"; shift 2 ;;
        --user)        DB_USER="$2"; shift 2 ;;
        --out-dir)     OUT_DIR="$2"; shift 2 ;;
        --keep-days)   KEEP_DAYS="$2"; shift 2 ;;
        --mirror-dir)  MIRROR_DIR="$2"; shift 2 ;;
        --mirror-keep) MIRROR_KEEP="$2"; shift 2 ;;
        --max-row-drop-percent) MAX_ROW_DROP_PERCENT="$2"; shift 2 ;;
        --accept-row-drop) ACCEPT_ROW_DROP=1; shift ;;
        --no-rotate)   NO_ROTATE=1; shift ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done
case "$MIRROR_KEEP" in
    ''|*[!0-9]*) echo "--mirror-keep must be a non-negative integer" >&2; exit 2 ;;
esac
# As a decimal, also with leading zeros; ten digits are more than any mirror holds.
if [[ $MIRROR_KEEP =~ ^0*([0-9]{0,9})$ ]]; then MIRROR_KEEP=$((10#0${BASH_REMATCH[1]})); else MIRROR_KEEP=999999999; fi
# Asked of the find that will use it, before anything is written.
if [[ $KEEP_DAYS =~ ^[[:space:]]*- ]] || ! find / -maxdepth 0 -mtime +"$KEEP_DAYS" > /dev/null 2>&1; then
    echo "--keep-days must be a number of days (on macOS a whole number), 0 or more, got '$KEEP_DAYS'" >&2; exit 2
fi
case "$MAX_ROW_DROP_PERCENT" in
    ''|*[!0-9]*) echo "--max-row-drop-percent must be an integer 0-100" >&2; exit 2 ;;
esac
[ "$MAX_ROW_DROP_PERCENT" -le 100 ] \
    || { echo "--max-row-drop-percent must be an integer 0-100" >&2; exit 2; }

repo="$(cd "$(dirname "$0")/.." && pwd)"
[ -n "$OUT_DIR" ] || OUT_DIR="$repo/data/backups"
mkdir -p "$OUT_DIR"

stamp="$(date +%Y%m%d-%H%M%S)"
out="$OUT_DIR/pseudolife_memory-$stamp.sql.gz"
# This run's own files, which no rotation below may remove: a tagged mirror
# dump sorts above their stamp.
own="*-$stamp.*"

echo "Dumping $DB from container $CONTAINER -> $out"
# Dump + compress INSIDE the container, then copy the artifact out (mirrors
# the .ps1: no binary piping through the host shell). -Fc would be smaller
# but plain+gzip is trivially restorable with psql.
#
# pg_dump writes the gzip ITSELF (-Z9, plain format) rather than being piped
# into a separate gzip: the container's POSIX sh has no `pipefail`, so a
# pipeline hands `docker exec` the LAST command's status, and a pg_dump that
# died partway still produced a non-empty, perfectly valid gzip of a
# truncated dump — which passed the only other guard here, a zero-length
# check. One process means the status really is pg_dump's, and (unlike
# dumping to a temp file first) it costs no uncompressed scratch space
# inside the container.
tmp="/tmp/pl_backup-$stamp.sql.gz"
if ! docker exec "$CONTAINER" sh -c "pg_dump -U $DB_USER -d $DB -Z9 > $tmp"; then
    echo "pg_dump failed inside container $CONTAINER" >&2
    exit 1
fi
# Land on a .part name and promote only once the artifact verifies: a
# rejected dump must never sit in the backup folder looking like the newest
# good backup (restore.sh and the rotation below both glob *.sql.gz).
part="$out.part"
docker cp "$CONTAINER:$tmp" "$part"
docker exec "$CONTAINER" rm -f "$tmp"
if [ ! -s "$part" ]; then
    echo "backup artifact missing or empty: $part" >&2
    exit 1
fi
# PostgreSQL's own end-of-dump marker, read back from the HOST artifact, so
# one test covers three failure modes: the gzip decompresses, pg_dump ran to
# completion, and `docker cp` did not truncate it. The same pass counts each
# table's COPY rows for the manifest: plain-format COPY data holds one row
# per line (embedded newlines are escaped), ending at a line that is exactly
# "\.". The marker only counts outside COPY data, where a stored memory that
# happens to quote it cannot pass for the end of the dump; pg_dump writes it
# last, so a dump cut off inside COPY data never reaches it. Output: one
# "table <name> <rows>" line per table, then "complete" last if it was.
# A gzip that fails on the artifact leaves no scan at all, whatever it had
# written by then: a damaged byte can still let the last line through.
dump_scan_awk='
    table != "" { if ($0 == "\\.") { print "table", table, rows; table = "" } else rows++; next }
    /^COPY [^ ]+ .*FROM stdin;$/ { table = $2; rows = 0; next }
    $0 == "-- PostgreSQL database dump complete" { complete = 1 }
    END { if (complete) print "complete" }
'
scan_count() { # $1 = a scan's output, $2 = table; prints nothing if absent
    printf '%s\n' "$1" | awk -v t="$2" '$1 == "table" && $2 == t { print $3 }'
}
dump_scan="$(gzip -dc "$part" 2>/dev/null | awk "$dump_scan_awk")" || dump_scan=""
if [ "${dump_scan##*$'\n'}" != "complete" ]; then
    # Kept, not deleted: a truncated dump is the evidence for whatever
    # went wrong, and the previous good backups sit untouched beside it.
    echo "backup is INCOMPLETE - the dump is truncated or damaged (it does not unpack whole, or its end-of-dump marker is missing). Nothing was promoted; the rejected artifact is at $part" >&2
    exit 1
fi
mv "$part" "$out"

# Row-count gate: compare against the newest usable manifest that was not
# itself held, in the out-dir OR the mirror. A manifest is usable only with
# a count for every gated table, and the gate fails CLOSED when history
# existed that it could not use. With no manifest anywhere, the newest
# complete stamp-named dump is the baseline (the first run after an
# upgrade). See ops/backup.ps1 for why each rule. Manifests are read with
# grep, not a JSON parser: both scripts write "key": value pairs this
# tolerates.
gated_tables="public.entries public.facts public.lessons"
manifest_out="$OUT_DIR/pseudolife_manifest-$stamp.json"
manifest_rotation() { # $1 = manifest file
    grep -o -m1 '"rotation": *"[a-z]*"' "$1" | sed 's/.*"\([a-z]*\)"$/\1/' || true
}
manifest_count() { # $1 = manifest file, $2 = table; prints nothing if absent
    grep -o -m1 "\"$2\": *[0-9][0-9]*" "$1" | grep -o '[0-9]*$' || true
}
manifest_usable() { # $1 = manifest file
    case "$(manifest_rotation "$1")" in ok|accepted|held) ;; *) return 1 ;; esac
    for t in $gated_tables; do
        [ -n "$(manifest_count "$1" "$t")" ] || return 1
    done
}
candidates=""
legacy=""
list_failures=""
orphans=0
# Stamp-shaped names only: a tagged artifact (a migration cutover dump)
# sorts above every date stamp and is not a routine backup.
legacy_re='^pseudolife_memory-[0-9]{8}-[0-9]{6}\.sql\.gz$'
for d in "$OUT_DIR" ${MIRROR_DIR:+"$MIRROR_DIR"}; do
    [ -d "$d" ] || continue
    if ! ls -1 "$d" >/dev/null 2>&1; then
        echo "WARNING: could not list $d for backup manifests" >&2
        list_failures="$list_failures; could not list $d"
        continue
    fi
    for f in "$d"/pseudolife_manifest-*.json; do
        # On the mirror a manifest can stand without its dump, after a copy that
        # failed or during one. It is history then, but no baseline.
        n="${f##*/pseudolife_manifest-}"
        if [ "$d" != "$OUT_DIR" ] && [ -f "$f" ] && [ ! -f "$d/pseudolife_memory-${n%.json}.sql.gz" ]; then
            orphans=$((orphans + 1)); continue
        fi
        if [ -f "$f" ]; then candidates="$candidates$(basename "$f")"$'\t'"$f"$'\n'; fi
    done
    for f in "$d"/pseudolife_memory-*.sql.gz; do
        n="$(basename "$f")"
        if [ -f "$f" ] && [ "$n" != "$(basename "$out")" ] && [[ $n =~ $legacy_re ]]; then
            legacy="$legacy$n"$'\t'"$f"$'\n'
        fi
    done
done
baseline=""
baseline_scan=""
unusable=""
while IFS=$'\t' read -r name f; do
    [ -n "$f" ] || continue
    if ! manifest_usable "$f"; then unusable="${unusable:+$unusable, }$name"; continue; fi
    [ "$(manifest_rotation "$f")" = held ] && continue
    baseline="$f"
    break
done < <(printf '%s' "$candidates" | sort -r)
n_candidates="$(printf '%s' "$candidates" | grep -c . || true)"
n_history="$n_candidates"
if [ "$n_candidates" -eq 0 ]; then
    n_history="$(printf '%s' "$legacy" | grep -c . || true)"
    # Out-dir first for a name present in both folders (-s keeps it).
    while IFS=$'\t' read -r name f; do
        [ -n "$f" ] || continue
        scan="$(gzip -dc "$f" 2>/dev/null | awk "$dump_scan_awk" || true)"
        usable=1
        [ "${scan##*$'\n'}" = complete ] || usable=0
        for t in $gated_tables; do
            [ -n "$(scan_count "$scan" "$t")" ] || usable=0
        done
        if [ "$usable" -eq 1 ]; then baseline="$f"; baseline_scan="$scan"; break; fi
        unusable="${unusable:+$unusable, }$name"
    done < <(printf '%s' "$legacy" | sort -t $'\t' -k1,1 -r -s)
fi
n_history=$((n_history + orphans))
[ -z "$unusable" ] || echo "WARNING: skipped unusable backup baseline(s): $unusable" >&2
baseline_count() { # $1 = table
    if [ -n "$baseline_scan" ]; then scan_count "$baseline_scan" "$1"
    else manifest_count "$baseline" "$1"; fi
}
blind=0
if [ -z "$baseline" ] && { [ "$n_history" -gt 0 ] || [ -n "$list_failures" ]; }; then
    blind=1
fi
drops=""
if [ -n "$baseline" ]; then
    for t in $gated_tables; do
        before="$(baseline_count "$t")"
        # A gated table missing from the dump is a drop to zero.
        after="$(printf '%s\n' "$dump_scan" \
            | awk -v t="$t" '$1 == "table" && $2 == t { n = $3 } END { print n + 0 }')"
        if [ "$before" -gt 0 ] \
            && [ $(( (before - after) * 100 )) -gt $(( before * MAX_ROW_DROP_PERCENT )) ]; then
            drops="${drops:+$drops; }$t $before -> $after (-$(( (before - after) * 100 / before ))%)"
        fi
    done
fi
if [ -z "$drops" ] && [ "$blind" -eq 0 ]; then rotation=ok
elif [ "$ACCEPT_ROW_DROP" -eq 1 ]; then rotation=accepted
else rotation=held; fi
note=""
restore_hint=""
baseline_json=null
if [ -n "$baseline" ]; then baseline_json="\"$(basename "$baseline")\""; fi
if [ -n "$drops" ]; then
    if [ -n "$baseline_scan" ]; then
        good_dump="$(basename "$baseline")"
    else
        good_dump="$(grep -o -m1 '"dump": *"[^"]*"' "$baseline" | sed 's/.*"\([^"]*\)"$/\1/' || true)"
    fi
    note="fell by more than $MAX_ROW_DROP_PERCENT% since $(basename "$baseline"): $drops; last good dump: $good_dump"
    # restore.sh skips held dumps when no file is named; naming the last
    # good one is still the unambiguous way back. Only the rehearsal is named
    # here: the earlier backup may be of another database than this one, and
    # a rehearsal that passes prints the command that replaces the bank.
    restore_hint="
To go back to the last good backup, first try it. This changes nothing in the bank, and when it passes, it prints the command that replaces the bank:
    bash $(shell_word "$(dirname "$0")/restore.sh") --backup-file $(shell_word "$(dirname "$baseline")/$good_dump")$(target_options)"
elif [ "$blind" -eq 1 ]; then
    note="no usable baseline among $n_history earlier backup record(s)$list_failures"
fi
{
    printf '{\n'
    printf '  "dump": "%s",\n' "$(basename "$out")"
    printf '  "created_at": "%s",\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    printf '  "rotation": "%s",\n' "$rotation"
    printf '  "baseline": %s,\n' "$baseline_json"
    printf '  "note": "%s",\n' "$note"
    printf '  "tables": {\n'
    printf '%s\n' "$dump_scan" | awk '$1 == "table" {
        printf "%s    \"%s\": %s", sep, $2, $3; sep = ",\n" } END { if (sep != "") printf "\n" }'
    printf '  }\n}\n'
} > "$manifest_out"
if [ "$rotation" = held ]; then
    echo "WARNING: ROW-COUNT GATE: $note. Rotation and mirror pruning are HELD: nothing older is deleted and the new dump is kept. If this is intended, re-run with --accept-row-drop; until then every backup holds.$restore_hint" >&2
elif [ "$rotation" = accepted ]; then
    echo "WARNING: ROW-COUNT GATE: $note. Accepted (--accept-row-drop): rotating, and this backup is the new baseline." >&2
fi

# State volume (see the header; a restored pre-v57 dump needs the files from
# before v57 for its one-time import), tarred from inside the daemon
# container — the only place those live. Warn, never fail: the DB dump
# above is the critical artifact and deploys must not abort because the
# daemon happens to be stopped (the skip is loud).
state_out="$OUT_DIR/pseudolife_state-$stamp.tgz"
state_tmp="/tmp/pl_state-$stamp.tgz"
copied=0
state_tmp_gone() { docker exec "$DAEMON_CONTAINER" rm -f "$state_tmp" > /dev/null 2>&1 || true; }
trap state_tmp_gone EXIT # also when the run is cancelled meanwhile
if docker exec "$DAEMON_CONTAINER" sh -c "tar czf $state_tmp -C /data ." \
    && docker cp "$DAEMON_CONTAINER:$state_tmp" "$state_out.part"; then copied=1; fi
state_tmp_gone
trap - EXIT
if [ "$copied" -eq 0 ] || [ ! -s "$state_out.part" ]; then
    # A piece would only fill the disk; one that cannot be removed ages out.
    copied=0; rm -f "$state_out.part" 2>/dev/null || true
fi
# Its name only once it is whole, as for the dump: the mirror, a restore and
# the rotation go by the name.
if [ "$copied" -eq 1 ] && mv -f "$state_out.part" "$state_out"; then
    echo "State volume -> $state_out"
else
    echo "WARNING: STATE VOLUME NOT BACKED UP (config.yaml, graph snapshots and any files from before schema v57 live there). Is the daemon running, and is there room for the archive in $OUT_DIR and in the container? The older state archives are kept until a run makes a new one." >&2
fi

# Rotation. Rejected .part artifacts age out on the same window: they are
# kept as evidence (see the completeness check above), but a dump that keeps
# failing must not pile up full-size files forever on a machine that is
# already having a bad day. A held row-count gate skips it all, and so does
# --no-rotate: a restore's safety backup must not remove what it restores.
# A run that made no state tar removes none, here and on the mirror, so the
# last one stays whatever its age.
keep_states=""
[ -e "$state_out" ] || keep_states='pseudolife_state-*.tgz'
if [ "$rotation" != held ] && [ "$NO_ROTATE" -eq 0 ]; then
    find "$OUT_DIR" -maxdepth 1 \( -name 'pseudolife_memory-*.sql.gz' -o -name 'pseudolife_memory-*.sql.gz.part' -o -name 'pseudolife_state-*.tgz' -o -name 'pseudolife_state-*.tgz.part' -o -name 'pseudolife_manifest-*.json' \) ! -name "$own" ! -name "$keep_states" -mtime +"$KEEP_DAYS" -exec rm -f {} + \
        || echo "WARNING: could not remove older backups from $OUT_DIR" >&2
fi

# Off-disk mirror (opt-in; --keep-days retention, or newest-N per kind with
# --mirror-keep). A dump's name there is the sign that its set is whole: the
# state tar, the manifest and the dump are copied as .part and checked, and
# only then renamed, the dump last. A run that fails before that changes
# nothing there. A held gate still copies; it only skips the rotation.
if [ -n "$MIRROR_DIR" ]; then
    mirror_set=("$manifest_out" "$out")
    if [ -s "$state_out" ]; then mirror_set=("$state_out" "${mirror_set[@]}"); fi
    whole() { # $1 = artifact path, $2 = name on the mirror; whether it is there with its size
        { [ -f "$MIRROR_DIR/$2" ] && [ "$(wc -c < "$MIRROR_DIR/$2")" -eq "$(wc -c < "$1")" ]; } 2>/dev/null
    }
    renamed() { whole "$1" "$2" && [ ! -e "$MIRROR_DIR/$2.part" ]; }
    clear_old_parts() { # what a killed run left: exactly our names, and nobody has written to it for a week by the file's own time
        local f
        local part_re='^pseudolife_(memory-[0-9]{8}-[0-9]{6}\.sql\.gz|state-[0-9]{8}-[0-9]{6}\.tgz|manifest-[0-9]{8}-[0-9]{6}\.json)\.part$'
        for f in "$MIRROR_DIR"/pseudolife_*.part; do
            if [[ ${f##*/} =~ $part_re ]] && [ -n "$(find "$f" -maxdepth 0 -mtime +6 2>/dev/null)" ]; then
                rm -f "$f" 2>/dev/null || true
            fi
        done
    }
    same_folder=0
    why="" # what stopped this run on the mirror
    mirror_the_set() { # non-zero when the set could not be confirmed on the mirror
        local a n wait
        why="$(mkdir -p "$MIRROR_DIR" 2>&1)" || return 1
        # The backup folder itself, under whatever path, shows the first file at once.
        n="$(basename "$out").part"
        why="$({ true > "$MIRROR_DIR/$n"; } 2>&1)" || return 1
        if [ -e "$OUT_DIR/$n" ]; then same_folder=1; return 1; fi
        if [ "$NO_ROTATE" -eq 0 ]; then clear_old_parts; fi
        for a in "${mirror_set[@]}"; do
            n="$(basename "$a").part"
            why="$(cp "$a" "$MIRROR_DIR/$n" 2>&1)" || return 1
            whole "$a" "$n" || { why="the copy $n is not complete"; return 1; }
        done
        for a in "${mirror_set[@]}"; do
            n="$(basename "$a")"
            # Judged by what is there, not by mv's answer: over a network the
            # reply can get lost. Tried again, because a virus scanner or a
            # sync client can hold a new file for some seconds.
            for wait in 0 2 8; do
                sleep "$wait"
                why="$(mv -f "$MIRROR_DIR/$n.part" "$MIRROR_DIR/$n" 2>&1)" || true
                if renamed "$a" "$n"; then break; fi
            done
            renamed "$a" "$n" || { why="could not rename $n.part${why:+ ($why)}"; return 1; }
            echo "Mirrored to $MIRROR_DIR/$n"
        done
    }
    if mirror_the_set; then
        if [ "$rotation" != held ] && [ "$NO_ROTATE" -eq 0 ]; then
            rotated=1
            for pat in 'pseudolife_memory-*.sql.gz' 'pseudolife_state-*.tgz' 'pseudolife_manifest-*.json'; do
                files=("$MIRROR_DIR"/$pat) # oldest first
                over=$((${#files[@]} - MIRROR_KEEP))
                for f in "${files[@]}"; do
                    if [ "$MIRROR_KEEP" -gt 0 ]; then
                        [ "$over" -gt 0 ] || break
                        over=$((over - 1))
                    else
                        [ -e "$f" ] && [ -n "$(find "$f" -maxdepth 0 -mtime +"$KEEP_DAYS")" ] || continue
                    fi
                    n="${f##*/}"
                    # shellcheck disable=SC2254  # $own and $keep_states are patterns
                    case "$n" in
                        $own | $keep_states) continue ;;
                        pseudolife_memory-*) ;;
                        *)  # A state tar or manifest goes with its dump, never before it,
                            # nor while another run is still copying that dump.
                            n="${n%.tgz}"; n="$MIRROR_DIR/pseudolife_memory-${n#*-}"; n="${n%.json}.sql.gz"
                            if [ -e "$n.part" ] || [ -e "$n" ]; then continue; fi ;;
                    esac
                    rm -f "$f" || rotated=0
                done
            done
            [ "$rotated" -eq 1 ] || echo "WARNING: could not remove older backups from the mirror" >&2
        fi
    else
        for a in "${mirror_set[@]}"; do rm -f "$MIRROR_DIR/$(basename "$a").part" 2>/dev/null || true; done
        if [ "$same_folder" -eq 1 ]; then
            echo "WARNING: the mirror $MIRROR_DIR is the backup folder itself; nothing was mirrored" >&2
        else
            newest="$(ls -1 "$MIRROR_DIR" 2>/dev/null | grep -E "$legacy_re" | sort | tail -n 1 || true)"
            # With its size: a broken copy of an older version keeps its name.
            [ -z "$newest" ] || newest="$newest ($(wc -c < "$MIRROR_DIR/$newest" 2>/dev/null | tr -d ' ' || true) bytes)"
            echo "WARNING: backup mirror failed (primary backup is safe): ${why:-no error was reported}. This run's files could not be confirmed in $MIRROR_DIR. No older backup was removed there; its newest dump is ${newest:-unknown}." >&2
        fi
    fi
fi

# Record this backup inside the daemon, where /health reports it as
# last_backup (see ops/backup.ps1). Warn, never fail — same reasoning as
# the state tar.
if docker cp "$manifest_out" "$DAEMON_CONTAINER:/data/last-backup.json"; then
    echo "Recorded in the daemon (/health last_backup)"
else
    echo "WARNING: could not record the backup in the daemon's /data/last-backup.json (/health last_backup will read older than it is)" >&2
fi

if [ "$rotation" = held ]; then
    echo "WARNING: Backup complete, but rotation is HELD by the row-count gate (see above). Nothing was deleted." >&2
elif [ "$NO_ROTATE" -eq 1 ]; then
    echo "Backup complete in $OUT_DIR. Nothing older was removed (--no-rotate)."
else
    echo "Backup complete. Retained last $KEEP_DAYS days in $OUT_DIR"
fi
