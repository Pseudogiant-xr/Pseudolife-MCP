#Requires -Version 7
# Restore a Pseudolife-MCP pg_dump backup (the inverse of ops\backup.ps1).
#
#   ops\restore.ps1                          # REHEARSAL (default, safe):
#                                            #   newest backup -> scratch db,
#                                            #   row-count report, drop scratch.
#   ops\restore.ps1 -BackupFile <path>       # rehearse a specific backup
#   ops\restore.ps1 -Apply                   # REAL RESTORE into the live db:
#                                            #   safety-dump current bank first,
#                                            #   stop daemon, drop+recreate db,
#                                            #   restore, start daemon, health.
#   ops\restore.ps1 -Apply -StateArchive <pseudolife_state-*.tgz>
#                                            # ALSO replace the daemon state
#                                            # volume (cortex/graph snapshots,
#                                            # pre-v57 documents) from a
#                                            # backup.ps1 state tar. Opt-in:
#                                            # a DB-only restore must not
#                                            # clobber current state.
#   ops\restore.ps1 -Apply -NoStart ...      # REAL RESTORE, but leave the
#                                            # daemon stopped afterwards
#                                            # (pseudolife-mcp move checks
#                                            # the restored bank before its
#                                            # first start).
#
# The rehearsal NEVER touches the live database — it exists so the restore
# path is a rehearsed procedure, not a hope (2026-07-02 review P2: the only
# restore guidance in the repo was a code comment).
param(
    [string]$BackupFile = "",
    [string]$StateArchive = "",
    [string]$Container = "pseudolife-mcp-postgres",
    [string]$DaemonContainer = "pseudolife-mcp-daemon",
    [string]$Db = "pseudolife_memory",
    [string]$User = "pseudolife",
    [switch]$Apply,
    [switch]$NoStart
)

$ErrorActionPreference = "Stop"
if ($NoStart -and -not $Apply) {
    throw "-NoStart applies to a real restore (-Apply); a rehearsal never starts or stops the daemon"
}
$repo = Split-Path -Parent $PSScriptRoot

# 1. Resolve + validate the backup artifact. With no file named, take the
# newest dump the row-count gate did not hold: ops\backup.ps1 marks a dump
# whose entries, facts or lessons fell sharply "held" in its manifest, and
# after a wipe that is exactly the newest one (restoring it puts the wipe
# back, and the rehearsal passes because both sides are wiped). Naming the
# file is the override; a dump with no manifest (older than the gate) is
# taken as before.
if (-not $BackupFile) {
    $dumps = @(Get-ChildItem (Join-Path $repo "data" "backups") -Filter "pseudolife_memory-*.sql.gz" |
        Sort-Object LastWriteTime -Descending)
    if (-not $dumps) { throw "no backups found under data\backups" }
    foreach ($d in $dumps) {
        $manifest = Join-Path $d.DirectoryName `
            ($d.Name -replace '^pseudolife_memory-(.*)\.sql\.gz$', 'pseudolife_manifest-$1.json')
        $rotation = $null
        if (Test-Path -LiteralPath $manifest) {
            try { $rotation = (Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json).rotation } catch { }
        }
        if ($rotation -eq "held") {
            Write-Host ("==> Skipping $($d.Name): the row-count gate held it (its entries, " +
                "facts or lessons fell sharply). Pass -BackupFile to restore it anyway.")
            continue
        }
        $BackupFile = $d.FullName
        break
    }
    if (-not $BackupFile) {
        throw ("every backup under data\backups is held by the row-count gate; " +
               "pass -BackupFile <path> to restore one anyway")
    }
}
if (-not (Test-Path $BackupFile) -or (Get-Item $BackupFile).Length -eq 0) {
    throw "backup artifact missing or empty: $BackupFile"
}
Write-Host "==> Backup: $BackupFile ($([math]::Round((Get-Item $BackupFile).Length/1KB)) KB)"

if ($StateArchive) {
    if (-not (Test-Path $StateArchive) -or (Get-Item $StateArchive).Length -eq 0) {
        throw "state archive missing or empty: $StateArchive"
    }
    Write-Host "==> State archive: $StateArchive ($([math]::Round((Get-Item $StateArchive).Length/1KB)) KB)"
} else {
    $newestState = Get-ChildItem (Join-Path $repo "data\backups") -Filter "pseudolife_state-*.tgz" -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($newestState) {
        Write-Host "==> Note: state archives exist (newest: $($newestState.Name)); pass -StateArchive to restore the cortex/graph snapshots (and pre-v57 documents) too."
    }
}

$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
# Staged in a directory the container's own user creates: `docker cp`
# writes a root-owned file, which the non-root PostgreSQL container (uid 999)
# could not remove from sticky /tmp. The read check runs before anything
# destructive, because a private source file arrives unreadable to it.
$stage = "/tmp/pl_restore-$stamp"
$tmp = "$stage/bank.sql.gz"
docker exec $Container mkdir -m 700 $stage
if ($LASTEXITCODE -ne 0) { throw "could not stage the backup in $Container; check that it is running and has free space in /tmp. Nothing was restored." }
docker cp $BackupFile "${Container}:$tmp"
if ($LASTEXITCODE -ne 0) { docker exec $Container rm -rf -- $stage *> $null; throw "docker cp into $Container failed. Nothing was restored." }
docker exec $Container test -r $tmp
if ($LASTEXITCODE -ne 0) {
    docker exec $Container rm -rf -- $stage *> $null
    throw "the PostgreSQL container's user cannot read the copied backup (a private file copied from a Linux or macOS host); restore it with pseudolife-mcp restore or ops/restore.sh, which stream it in. Nothing was restored."
}

$tables = @("entries", "facts", "world_facts", "lessons", "entities", "edges", "episodes")

function Get-Counts([string]$database) {
    $counts = [ordered]@{}
    foreach ($t in $tables) {
        $c = docker exec $Container psql -tA -U $User -d $database -c "SELECT count(*) FROM $t" 2>$null
        $counts[$t] = if ($LASTEXITCODE -eq 0) { [int]$c } else { -1 }
    }
    return $counts
}

try {
    if (-not $Apply) {
        # ── REHEARSAL: restore into a scratch db, compare, drop ──────────
        $scratch = "pseudolife_restore_rehearsal"
        Write-Host "==> Rehearsal: restoring into scratch db '$scratch' (live bank untouched)"
        docker exec $Container psql -q -U $User -d postgres -c "DROP DATABASE IF EXISTS $scratch"
        docker exec $Container psql -q -U $User -d postgres -c "CREATE DATABASE $scratch"
        # The scratch copy holds the whole bank and a plain CREATE DATABASE
        # is open to PUBLIC: close it before the replay, as a real restore
        # closes the bank, or the test login (`pseudolife-mcp test-login
        # create`) could read it while the rehearsal runs.
        docker exec $Container psql -q -U $User -d postgres -c "REVOKE CONNECT ON DATABASE $scratch FROM PUBLIC"
        if ($LASTEXITCODE -ne 0) {
            docker exec $Container psql -q -U $User -d postgres -c "DROP DATABASE IF EXISTS $scratch" *> $null
            throw "could not revoke CONNECT on the scratch db from PUBLIC; not restoring the bank into a database any login could open"
        }
        docker exec $Container sh -c "gunzip -c $tmp | psql -q -v ON_ERROR_STOP=1 -U $User -d $scratch > /dev/null"
        if ($LASTEXITCODE -ne 0) { throw "restore into scratch db FAILED - the backup may be unusable" }

        $live = Get-Counts $Db
        $restored = Get-Counts $scratch
        Write-Host ("{0,-14} {1,10} {2,10}" -f "table", "live", "restored")
        # Materiality threshold for the partial-loss check below. A dump is
        # always OLDER than the live bank, so restored < live is normal drift
        # — but losing most of a table is not drift. 0.5 is deliberately
        # loose, and the check only applies from 20 live rows up, because a
        # ratio over single-digit counts says nothing: 4 episodes vs 1 is
        # three sessions since the dump, not corruption.
        #
        # It is NOT drift-proof, and deliberately so: rehearsing a
        # deliberately old artifact (-BackupFile, a DR drill against the
        # mirror copy) against a table that has more than DOUBLED since it
        # was taken trips this. The alarm text says so, because a rehearsal
        # that stays quiet about a halved table is the failure this whole
        # check exists to stop; a loud, self-explaining false alarm is the
        # cheaper mistake.
        $partialRatio = 0.5
        $partialMinRows = 20
        $alarms = @()
        foreach ($t in $tables) {
            Write-Host ("{0,-14} {1,10} {2,10}" -f $t, $live[$t], $restored[$t])
            # Alarm only when the LIVE bank has rows the backup lost — an
            # absolute-zero check false-fails on a young bank (no dreams run
            # yet = legitimately 0 facts) and teaches users to distrust a
            # perfectly good backup. Every counted table is checked, not just
            # entries/facts: those two are the first and largest sections of
            # the dump, so a truncated artifact keeps them and loses every
            # lesson, episode, entity, edge and world fact behind them — and
            # that rehearsed "PASSED" until 2026-08-25.
            if ($live[$t] -lt 0 -or $restored[$t] -lt 0) {
                # -1 is Get-Counts' "the query failed" sentinel. Silence here
                # would be the original defect wearing a different hat: a
                # PASSED verdict for a comparison that never ran.
                $alarms += "$t (live=$($live[$t]) restored=$($restored[$t]): the row count failed, so nothing was compared)"
            }
            elseif ($live[$t] -gt 0 -and $restored[$t] -eq 0) {
                $alarms += "$t (live=$($live[$t]) restored=$($restored[$t]): the whole table is gone)"
            }
            elseif ($live[$t] -ge $partialMinRows -and
                    $restored[$t] -lt [math]::Floor($live[$t] * $partialRatio)) {
                $alarms += "$t (live=$($live[$t]) restored=$($restored[$t]): more than half the rows are missing)"
            }
        }
        docker exec $Container psql -q -U $User -d postgres -c "DROP DATABASE $scratch"
        if ($alarms.Count -gt 0) {
            throw ("the restored copy does not match the live bank: " +
                   ($alarms -join "; ") +
                   " - investigate before trusting this backup. (Rehearsing a deliberately OLD artifact? A table that more than doubled since the dump trips the 'more than half' check legitimately.)")
        }

        if ($StateArchive) {
            # Integrity-check the state tar (listing decompresses everything).
            Write-Host "==> Rehearsing state archive (list-only, nothing written)..."
            $stateTmp = "/tmp/pl_state_rehearse.tgz"
            docker cp $StateArchive "${DaemonContainer}:$stateTmp"
            if ($LASTEXITCODE -ne 0) { throw "docker cp into $DaemonContainer failed - is the daemon container present?" }
            $n = docker exec $DaemonContainer sh -c "tar tzf $stateTmp | wc -l"
            $tarOk = $LASTEXITCODE -eq 0
            docker exec $DaemonContainer rm -f $stateTmp
            if (-not $tarOk) { throw "state archive is unreadable - investigate before trusting it" }
            Write-Host "==> State archive OK ($($n.Trim()) entries)."
        }
        Write-Host "==> Rehearsal PASSED: the backup restores cleanly. (Counts differ from live only by writes since the dump.)"
    }
    else {
        # ── REAL RESTORE ─────────────────────────────────────────────────
        Write-Warning "REAL RESTORE: this REPLACES the live bank '$Db' with $BackupFile"
        if ($StateArchive) {
            # Read to its end the way it is unpacked below, before anything
            # changes: by then /data has been emptied. tar accepts an archive
            # cut between two files, and an empty one, so the closing zero
            # blocks must be there too.
            $img = docker inspect -f '{{.Config.Image}}' $DaemonContainer
            if ($LASTEXITCODE -ne 0) { throw "cannot inspect $DaemonContainer, whose image reads the state archive. Nothing was changed." }
            $dir = (Get-Item $StateArchive).DirectoryName
            $name = Split-Path $StateArchive -Leaf
            docker run --rm --entrypoint sh -v "${dir}:/pl_backup:ro" $img -c "tar tzf /pl_backup/$name > /dev/null && gzip -dc /pl_backup/$name | tail -c 1024 | cmp -s -n 1024 - /dev/zero"
            if ($LASTEXITCODE -ne 0) {
                throw "cannot read the state archive $StateArchive to its end in the daemon's image; pass an intact archive the container may read, or leave out -StateArchive to restore the database alone. Nothing was changed."
            }
        }
        Write-Host "==> Safety-dumping the current bank first..."
        & (Join-Path $PSScriptRoot "backup.ps1") -Container $Container -Db $Db -User $User `
            -DaemonContainer $DaemonContainer -NoRotate

        Write-Host "==> Stopping the daemon..."
        docker stop $DaemonContainer | Out-Null

        Write-Host "==> Dropping + recreating $Db..."
        # Evict leftover sessions first: DROP DATABASE fails outright while
        # ANY client is connected (a psql window left open, a Console tab, a
        # daemon connection that outlived `docker stop`). Both calls used to
        # run with their exit status ignored, so a blocked drop surfaced two
        # steps later as "restore failed mid-way" against the OLD database —
        # alarming, and about the wrong thing. pg_backend_pid() excludes this
        # very session; nothing outside the target database is touched.
        docker exec $Container psql -q -U $User -d postgres -c "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '$Db' AND pid <> pg_backend_pid()" *> $null
        docker exec $Container psql -q -U $User -d postgres -c "DROP DATABASE IF EXISTS $Db"
        if ($LASTEXITCODE -ne 0) {
            throw "DROP DATABASE $Db failed (something is still connected to it). The live bank is UNTOUCHED; restart the daemon with 'docker start $DaemonContainer' when you are done investigating."
        }
        docker exec $Container psql -q -U $User -d postgres -c "CREATE DATABASE $Db"
        if ($LASTEXITCODE -ne 0) {
            throw "CREATE DATABASE $Db failed after the drop - the bank no longer exists in Postgres. Re-run this restore (the dump is still at $BackupFile) before starting the daemon."
        }
        # A plain dump carries no database ACL, so the new database is open to
        # PUBLIC again: close it before the replay, as `pseudolife-mcp
        # test-login create` does, so the test login cannot open it. The
        # daemon connects as the owner, who keeps CONNECT. A failure only
        # warns: the replay matters more, and re-running `test-login create`
        # closes it.
        docker exec $Container psql -q -U $User -d postgres -c "REVOKE CONNECT ON DATABASE $Db FROM PUBLIC"
        if ($LASTEXITCODE -ne 0) {
            Write-Warning "could not revoke CONNECT on $Db from PUBLIC; after the restore, run 'pseudolife-mcp test-login create' to close it again."
        }
        docker exec $Container sh -c "gunzip -c $tmp | psql -q -v ON_ERROR_STOP=1 -U $User -d $Db > /dev/null"
        if ($LASTEXITCODE -ne 0) { throw "RESTORE FAILED mid-way; daemon left stopped. The pre-restore safety dump is in data\backups." }

        if ($StateArchive) {
            # Replace /data (the state volume) while the daemon is stopped.
            # Runs the daemon's own image (already local, has tar) with
            # --volumes-from, so no volume-name resolution or image pull is
            # needed. The safety backup above already tarred the current state.
            Write-Host "==> Restoring the state volume from $StateArchive..."
            docker run --rm --entrypoint sh --volumes-from $DaemonContainer `
                -v "${dir}:/pl_backup:ro" $img `
                -c "find /data -mindepth 1 -delete && tar xzf /pl_backup/$name -C /data"
            if ($LASTEXITCODE -ne 0) { throw "STATE RESTORE FAILED; daemon left stopped. The pre-restore safety state tar is in data\backups." }
        }

        if ($NoStart) {
            Write-Host "==> Restore complete; the daemon was left stopped (-NoStart). Start it with 'docker start $DaemonContainer' (or ops\update.ps1) once the restored bank has been checked."
            return
        }

        Write-Host "==> Restarting the daemon..."
        docker start $DaemonContainer | Out-Null
        $h = $null
        for ($i = 0; $i -lt 30; $i++) {
            try {
                $h = Invoke-RestMethod -Uri "http://127.0.0.1:8765/health" -TimeoutSec 3
                if ($h.status -eq "ok") { break }
            } catch { Start-Sleep -Milliseconds 1500 }
            $h = $null
        }
        if (-not $h) { throw "daemon did not report healthy after restore - check docker logs $DaemonContainer" }
        Write-Host "==> Restore complete. /health: status=$($h.status) schema=$($h.schema) db=$($h.db)"
    }
}
finally {
    docker exec $Container rm -rf -- $stage
}
