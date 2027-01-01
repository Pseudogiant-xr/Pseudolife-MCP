#!/usr/bin/env bash
# Restore a Pseudolife-MCP pg_dump backup (the inverse of ops/backup.sh).
# Bash port of ops/restore.ps1 for Linux/macOS hosts.
#
#   ops/restore.sh                        # REHEARSAL (default, safe):
#                                         #   newest backup -> scratch db,
#                                         #   row-count report, drop scratch.
#   ops/restore.sh --backup-file <path>   # rehearse a specific backup
#   ops/restore.sh --apply                # REAL RESTORE into the live db:
#                                         #   safety-dump current bank first,
#                                         #   stop daemon, drop+recreate db,
#                                         #   restore, start daemon, health.
#   ops/restore.sh --apply --state-archive <pseudolife_state-*.tgz>
#                                         # ALSO replace the daemon state
#                                         # volume (config.yaml, graph
#                                         # snapshots, pre-v57 files) from a
#                                         # backup.sh state tar. Opt-in: a
#                                         # DB-only restore must not clobber
#                                         # current state.
#   ops/restore.sh --apply --no-start ... # REAL RESTORE, but leave the
#                                         # daemon stopped afterwards
#                                         # (pseudolife-mcp move checks the
#                                         # restored bank before its first
#                                         # start).
#
# The rehearsal NEVER touches the live database — it exists so the restore
# path is a rehearsed procedure, not a hope.
set -euo pipefail

BACKUP_FILE=""
STATE_ARCHIVE=""
CONTAINER="pseudolife-mcp-postgres"
DAEMON_CONTAINER="pseudolife-mcp-daemon"
DB="pseudolife_memory"
DB_USER="pseudolife"
APPLY=0
NO_START=0

while [ $# -gt 0 ]; do
    case "$1" in
        --backup-file)      BACKUP_FILE="$2"; shift 2 ;;
        --state-archive)    STATE_ARCHIVE="$2"; shift 2 ;;
        --container)        CONTAINER="$2"; shift 2 ;;
        --daemon-container) DAEMON_CONTAINER="$2"; shift 2 ;;
        --db)               DB="$2"; shift 2 ;;
        --user)             DB_USER="$2"; shift 2 ;;
        --apply)            APPLY=1; shift ;;
        --no-start)         NO_START=1; shift ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

if [ "$NO_START" -eq 1 ] && [ "$APPLY" -eq 0 ]; then
    echo "--no-start applies to a real restore (--apply); a rehearsal never starts or stops the daemon" >&2
    exit 2
fi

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

repo="$(cd "$(dirname "$0")/.." && pwd)"

# 1. Resolve + validate the backup artifact. With no file named, take the
# newest dump the row-count gate did not hold (see ops/restore.ps1 for why);
# --backup-file is the override, and a dump with no manifest is taken as
# before.
if [ -z "$BACKUP_FILE" ]; then
    found=0
    while IFS= read -r f; do
        [ -n "$f" ] || continue
        found=1
        m="$(dirname "$f")/pseudolife_manifest-$(basename "$f" | sed 's/^pseudolife_memory-\(.*\)\.sql\.gz$/\1/').json"
        if [ -f "$m" ] && grep -q '"rotation": *"held"' "$m"; then
            echo "==> Skipping $(basename "$f"): the row-count gate held it (its entries, facts or lessons fell sharply). Pass --backup-file to restore it anyway."
            continue
        fi
        BACKUP_FILE="$f"
        break
    done < <(ls -1t "$repo/data/backups"/pseudolife_memory-*.sql.gz 2>/dev/null || true)
    [ "$found" -eq 1 ] || { echo "no backups found under data/backups" >&2; exit 1; }
    [ -n "$BACKUP_FILE" ] || { echo "every backup under data/backups is held by the row-count gate; pass --backup-file <path> to restore one anyway" >&2; exit 1; }
fi
[ -s "$BACKUP_FILE" ] || { echo "backup artifact missing or empty: $BACKUP_FILE" >&2; exit 1; }
echo "==> Backup: $BACKUP_FILE ($(( $(wc -c < "$BACKUP_FILE") / 1024 )) KB)"

if [ -n "$STATE_ARCHIVE" ]; then
    [ -s "$STATE_ARCHIVE" ] || { echo "state archive missing or empty: $STATE_ARCHIVE" >&2; exit 1; }
    echo "==> State archive: $STATE_ARCHIVE ($(( $(wc -c < "$STATE_ARCHIVE") / 1024 )) KB)"
    # Read it to its end the way a real restore unpacks it, before anything
    # changes: by then /data has been emptied. tar accepts an archive cut
    # between two files, and an empty one, so its listing must also name a
    # file and close with the end marker (GNU tar's -R prints it). The path
    # goes in as $1, never as part of the command, so any file name works.
    img="$(docker inspect -f '{{.Config.Image}}' "$DAEMON_CONTAINER")" \
        || { echo "cannot inspect $DAEMON_CONTAINER, whose image reads the state archive. Nothing was changed." >&2; exit 1; }
    dir="$(cd "$(dirname "$STATE_ARCHIVE")" && pwd)"
    name="${STATE_ARCHIVE##*/}"
    if ! docker run --rm --entrypoint sh -v "$dir:/pl_backup:ro" "$img" \
        -c 'tar tzf "$1" > /dev/null && tar tzRf "$1" | awk "END { exit !(NR > 1 && /Block of NULs/) }"' \
        _ "/pl_backup/$name"; then
        echo "cannot read the state archive $STATE_ARCHIVE to its end in the daemon's image: it is damaged, or the container may not read it. Pass an intact archive, or leave out --state-archive to restore the database alone. Nothing was changed." >&2
        exit 1
    fi
    echo "==> State archive OK: complete and readable."
else
    newest_state="$(ls -1t "$repo/data/backups"/pseudolife_state-*.tgz 2>/dev/null | head -1 || true)"
    if [ -n "$newest_state" ]; then
        echo "==> Note: state archives exist (newest: $(basename "$newest_state")); pass --state-archive to restore the daemon's config.yaml and graph snapshots (and any files from before schema v57) too."
    fi
fi

stamp="$(date +%Y%m%d-%H%M%S)"
tmp="/tmp/pl_restore-$stamp-$$.sql.gz"
# Streamed in as the container's own user, not `docker cp`: that creates a
# root-owned file, which the non-root PostgreSQL container (uid 999) can
# neither read (the backup is private) nor remove from sticky /tmp.
cleanup() { docker exec "$CONTAINER" rm -f "$tmp" >/dev/null 2>&1 || true; }
trap cleanup EXIT
# A stream that ends early still lets cat exit 0, so the same command checks
# the byte count: a short copy fails here, before anything is dropped.
sent="$(wc -c < "$BACKUP_FILE" | tr -d '[:space:]')"
if ! docker exec -i "$CONTAINER" sh -c 'umask 077 && cat > "$1" && [ "$(wc -c < "$1")" -eq "$2" ]' _ "$tmp" "$sent" < "$BACKUP_FILE"; then
    echo "could not copy the whole backup into $CONTAINER; check that it is running and has free space in /tmp. Nothing was restored." >&2
    exit 1
fi

# Unpacks the copied dump into a command in the container and returns that
# command's status, or 90 when gunzip could not read the file to its end and
# 91 when it was stopped or could not run, or the copy is gone. The
# container's sh has no pipefail: a plain pipeline returns the last command's
# status alone, so psql would take a cut dump for a whole one (#2720).
# gunzip's 2 is a warning about bytes after a whole archive.
unpack_into() { # $1 = the command, which reads the SQL on its stdin
    docker exec "$CONTAINER" sh -c "code=\$({ { gunzip -c $tmp; echo \$? >&3; } | $1 > /dev/null; } 3>&1); status=\$?; case \$code in 0|2) exit \$status ;; 1) test -r $tmp && exit 90; exit 91 ;; *) exit 91 ;; esac"
}

# The whole copy is read once before anything changes: it must unpack to its
# end and hold pg_dump's last line outside the tables' data, where a stored
# memory may quote it (as ops/backup.sh checks a new dump). A line may end in
# CR LF, which psql accepts too.
dump_awk='copy { if (/^\\\.\r?$/) copy = 0; next } /^COPY [^ ]+ .*FROM stdin;\r?$/ { copy = 1 } /^-- PostgreSQL database dump complete\r?$/ { whole = 1 } END { exit whole ? 0 : 3 }'
echo "==> Checking that the backup is whole..."
checked=0
unpack_into "LC_ALL=C awk '$dump_awk'" || checked=$?
unchanged="Nothing was restored and nothing was changed."
another="Pass another copy of this backup, or an older one, with --backup-file <path>."
case "$checked" in
    0) echo "==> Backup OK: complete and readable." ;;
    90) echo "the backup $BACKUP_FILE is damaged, cut off or could not be read: it does not unpack to its end (see gzip's message above). $unchanged If gzip names an input/output error, run this again first. $another" >&2; exit 1 ;;
    3) echo "the backup $BACKUP_FILE is not a whole database dump: it unpacks, but the last line that pg_dump writes is missing. $unchanged $another" >&2; exit 1 ;;
    *) echo "could not check the backup $BACKUP_FILE inside $CONTAINER (exit $checked, see the message above); this says nothing about the file. $unchanged Check that the container is running, then run this again." >&2; exit 1 ;;
esac

tables="entries facts world_facts lessons entities edges episodes"

count_rows() { # $1 = database, $2 = table; prints -1 when the query fails
    docker exec "$CONTAINER" psql -tA -U "$DB_USER" -d "$1" \
        -c "SELECT count(*) FROM $2" 2>/dev/null || echo "-1"
}

if [ "$APPLY" -eq 0 ]; then
    # ── REHEARSAL: restore into a scratch db, compare, drop ──────────────
    scratch="pseudolife_restore_rehearsal"
    echo "==> Rehearsal: restoring into scratch db '$scratch' (live bank untouched)"
    docker exec "$CONTAINER" psql -q -U "$DB_USER" -d postgres -c "DROP DATABASE IF EXISTS $scratch"
    docker exec "$CONTAINER" psql -q -U "$DB_USER" -d postgres -c "CREATE DATABASE $scratch"
    # The scratch copy holds the whole bank and a plain CREATE DATABASE is
    # open to PUBLIC: close it before the replay, as a real restore closes
    # the bank, or the test login (`pseudolife-mcp test-login create`) could
    # read it while the rehearsal runs.
    if ! docker exec "$CONTAINER" psql -q -U "$DB_USER" -d postgres -c "REVOKE CONNECT ON DATABASE $scratch FROM PUBLIC"; then
        echo "could not revoke CONNECT on the scratch db from PUBLIC; not restoring the bank into a database any login could open" >&2
        docker exec "$CONTAINER" psql -q -U "$DB_USER" -d postgres -c "DROP DATABASE IF EXISTS $scratch" >/dev/null 2>&1 || true
        exit 1
    fi
    if ! unpack_into "psql -q -v ON_ERROR_STOP=1 -U $DB_USER -d $scratch"; then
        echo "restore into scratch db FAILED - the backup may be unusable" >&2
        exit 1
    fi

    printf '%-14s %10s %10s\n' "table" "live" "restored"
    # Materiality threshold for the partial-loss check below. A dump is
    # always OLDER than the live bank, so restored < live is normal drift —
    # but losing most of a table is not drift. 50% is deliberately loose, and
    # the check only applies from 20 live rows up, because a ratio over
    # single-digit counts says nothing: 4 episodes vs 1 is three sessions
    # since the dump, not corruption.
    #
    # It is NOT drift-proof, and deliberately so: rehearsing a deliberately
    # old artifact (--backup-file, a DR drill against the mirror copy)
    # against a table that has more than DOUBLED since it was taken trips
    # this. The alarm text says so, because a rehearsal that stays quiet
    # about a halved table is the failure this whole check exists to stop; a
    # loud, self-explaining false alarm is the cheaper mistake.
    partial_min_rows=20
    alarms=""
    for t in $tables; do
        live="$(count_rows "$DB" "$t")"
        restored="$(count_rows "$scratch" "$t")"
        printf '%-14s %10s %10s\n' "$t" "$live" "$restored"
        # Alarm only when the LIVE bank has rows the backup lost — an
        # absolute-zero check false-fails on a young bank (no dreams run
        # yet = legitimately 0 facts) and teaches users to distrust a
        # perfectly good backup. Every counted table is checked, not just
        # entries/facts: those two are the first and largest sections of the
        # dump, so a truncated artifact keeps them and loses every lesson,
        # episode, entity, edge and world fact behind them — and that
        # rehearsed "PASSED" until 2026-08-25.
        if [ "$live" -lt 0 ] || [ "$restored" -lt 0 ]; then
            # -1 is count_rows' "the query failed" sentinel. Silence here
            # would be the original defect wearing a different hat: a PASSED
            # verdict for a comparison that never ran.
            alarms="$alarms $t (live=$live restored=$restored: the row count failed, so nothing was compared);"
        elif [ "$live" -gt 0 ] && [ "$restored" -eq 0 ]; then
            alarms="$alarms $t (live=$live restored=$restored: the whole table is gone);"
        elif [ "$live" -ge "$partial_min_rows" ] && [ "$restored" -lt "$((live / 2))" ]; then
            alarms="$alarms $t (live=$live restored=$restored: more than half the rows are missing);"
        fi
    done
    docker exec "$CONTAINER" psql -q -U "$DB_USER" -d postgres -c "DROP DATABASE $scratch"
    if [ -n "$alarms" ]; then
        echo "the restored copy does not match the live bank:$alarms investigate before trusting this backup. (Rehearsing a deliberately OLD artifact? A table that more than doubled since the dump trips the 'more than half' check legitimately.)" >&2
        exit 1
    fi

    echo "==> Rehearsal PASSED: the backup restores cleanly. (Counts differ from live only by writes since the dump.) The live bank is unchanged."
    real="bash $(shell_word "$0") --apply --backup-file $(shell_word "$BACKUP_FILE")"
    [ -z "$STATE_ARCHIVE" ] || real="$real --state-archive $(shell_word "$STATE_ARCHIVE")"
    echo "==> To replace the database '$DB' with this backup, run the command below. Everything stored since the backup was made is then gone from it; the restore first saves the present bank to data/backups."
    echo "    $real$(target_options)"
else
    # ── REAL RESTORE ─────────────────────────────────────────────────────
    echo "WARNING: REAL RESTORE: this REPLACES the live bank '$DB' with $BACKUP_FILE" >&2
    echo "==> Safety-dumping the current bank first..."
    "$(dirname "$0")/backup.sh" --container "$CONTAINER" --db "$DB" --user "$DB_USER" \
        --daemon-container "$DAEMON_CONTAINER" --no-rotate

    echo "==> Stopping the daemon..."
    if ! docker stop "$DAEMON_CONTAINER" >/dev/null; then
        echo "Could not confirm that $DAEMON_CONTAINER stopped. The bank is unchanged. Run 'docker stop $DAEMON_CONTAINER'. Once it succeeds, retry with the same options and use --backup-file to select this dump: $BACKUP_FILE" >&2
        exit 1
    fi

    if [ -n "$STATE_ARCHIVE" ]; then
        # Keep this copy outside the daily rotation of pseudolife_state-*.tgz.
        # The daily backup can skip /data. Before replacing it, save the
        # stopped volume read-only and check the actual file on the host.
        # A fresh file keeps a previous attempt from standing in for this one.
        if ! part="$(mktemp "$repo/data/backups/pseudolife_safety_state-$stamp-XXXXXXXX")" ||
            ! docker run --rm --network none --user 0 --log-driver none --entrypoint sh \
                --volumes-from "$DAEMON_CONTAINER:ro" -v "$part:/pl_state" "$img" \
                -c 'tar czf /pl_state -C /data . && gzip -t /pl_state && tar tzf /pl_state > /dev/null' ||
            [ ! -s "$part" ] || ! mv "$part" "$part.tgz"; then
            [ -z "$part" ] || rm -f "$part" || true
            echo "Could not save the current state. The bank was not replaced and the daemon is stopped. Check Docker's access to data/backups and free space there. Retry with the same options and use --backup-file to select this dump: $BACKUP_FILE" >&2
            exit 1
        fi
        echo "==> Safety state archive: $part.tgz"
    fi

    echo "==> Dropping + recreating $DB..."
    # Evict leftover sessions first: DROP DATABASE fails outright while ANY
    # client is connected (a psql window left open, a Console tab, a daemon
    # connection that outlived `docker stop`). A blocked drop used to surface
    # two steps later as "restore failed mid-way" against the OLD database —
    # alarming, and about the wrong thing. pg_backend_pid() excludes this very
    # session; nothing outside the target database is touched.
    docker exec "$CONTAINER" psql -q -U "$DB_USER" -d postgres \
        -c "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '$DB' AND pid <> pg_backend_pid()" >/dev/null 2>&1 || true
    if ! docker exec "$CONTAINER" psql -q -U "$DB_USER" -d postgres -c "DROP DATABASE IF EXISTS $DB"; then
        echo "DROP DATABASE $DB failed (something is still connected to it). The live bank is UNTOUCHED; restart the daemon with 'docker start $DAEMON_CONTAINER' when you are done investigating." >&2
        exit 1
    fi
    if ! docker exec "$CONTAINER" psql -q -U "$DB_USER" -d postgres -c "CREATE DATABASE $DB"; then
        echo "CREATE DATABASE $DB failed after the drop - the bank no longer exists in Postgres. Re-run this restore (the dump is still at $BACKUP_FILE) before starting the daemon." >&2
        exit 1
    fi
    # A plain dump carries no database ACL, so the new database is open to
    # PUBLIC again: close it before the replay, as `pseudolife-mcp test-login
    # create` does, so the test login cannot open it. The daemon connects as
    # the owner, who keeps CONNECT. A failure only warns: the replay matters
    # more, and re-running `test-login create` closes it.
    if ! docker exec "$CONTAINER" psql -q -U "$DB_USER" -d postgres -c "REVOKE CONNECT ON DATABASE $DB FROM PUBLIC"; then
        echo "WARNING: could not revoke CONNECT on $DB from PUBLIC; after the restore, run 'pseudolife-mcp test-login create' to close it again." >&2
    fi
    if ! unpack_into "psql -q -v ON_ERROR_STOP=1 -U $DB_USER -d $DB"; then
        echo "RESTORE FAILED mid-way: $DB now holds only a part of the backup, and the daemon was left stopped. To bring back the bank as it was when this restore started, run this script again with --apply --backup-file <the safety dump>, with the same container, database and user options, and with --no-start if you used it. The line 'Dumping ...' above names the safety dump. If an earlier restore had failed before this one, take the safety dump of that run instead." >&2
        exit 1
    fi

    document_notice=""
    if [ -n "$STATE_ARCHIVE" ]; then
        # Replace /data (the state volume) while the daemon is stopped.
        # Runs the daemon's own image (already local, has tar) with
        # --volumes-from, so no volume-name resolution or image pull is
        # needed.
        echo "==> Restoring the state volume from $STATE_ARCHIVE..."
        if ! docker run --rm --entrypoint sh --volumes-from "$DAEMON_CONTAINER" \
            -v "$dir:/pl_backup:ro" "$img" \
            -c 'find /data -mindepth 1 -delete && tar xzf "$1" -C /data' _ "/pl_backup/$name"; then
            echo "STATE RESTORE FAILED; daemon left stopped. The previous state is in $part.tgz." >&2
            exit 1
        fi

        # The Python importer leaves the file behind. Only its marker confirms
        # the import. Check before startup, but never block access to notes.
        document_notice="WARNING: Could not check whether this backup has documents awaiting import. See docs/guide/configuration.md#recover-documents-from-an-old-backup."
        if store=$(docker run --rm --network none --user 0 --entrypoint sh --volumes-from "$DAEMON_CONTAINER:ro" "$img" \
            -c 'test -d /data || exit 1; if [ -f /data/chromadb/chroma.sqlite3 ]; then echo present; else echo absent; fi' 2>/dev/null); then
            if [ "$store" = absent ]; then
                document_notice=""
            elif [ "$store" = present ] && imported=$(docker exec "$CONTAINER" timeout -k 2 10 psql -XAt -U "$DB_USER" -d "$DB" \
                -c "SELECT EXISTS (SELECT 1 FROM meta WHERE key = 'reference_chroma_import' AND value::jsonb->>'status' = 'done')" 2>/dev/null); then
                case "$imported" in
                    t) document_notice="" ;;
                    f) document_notice="WARNING: Your notes are back. Documents in this backup's old store are not readable yet. Nothing was lost. Keep the original dump and state archive. See docs/guide/configuration.md#recover-documents-from-an-old-backup." ;;
                esac
            fi
        fi
    fi

    if [ "$NO_START" -eq 1 ]; then
        echo "==> Restore complete; the daemon was left stopped (--no-start). Start it with 'docker start $DAEMON_CONTAINER' once the restored bank has been checked."
        [ -z "$document_notice" ] || echo "$document_notice"
        exit 0
    fi

    echo "==> Restarting the daemon..."
    docker start "$DAEMON_CONTAINER" >/dev/null
    healthy=""
    for _ in $(seq 1 30); do
        if curl --noproxy '*' -fsS --max-time 3 http://127.0.0.1:8765/health 2>/dev/null \
            | grep -q '"status"[[:space:]]*:[[:space:]]*"ok"'; then
            healthy=1
            break
        fi
        sleep 1.5
    done
    if [ -z "$healthy" ]; then
        echo "daemon did not report healthy after restore - check docker logs $DAEMON_CONTAINER" >&2
        exit 1
    fi
    echo "==> Restore complete. /health reports ok."
    [ -z "$document_notice" ] || echo "$document_notice"
fi
