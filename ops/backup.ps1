#Requires -Version 7
# pg_dump the Pseudolife-MCP database to data\backups\ with 7-day rotation,
# plus a tar of the daemon state volume (config.yaml, the deep dream's graph
# snapshots, a custom hook-instructions.md, the record of the last backup and
# any files from before schema v57). Facts and documents are in the bank, so
# the dump carries them.
#
#   ops\backup.ps1                 # dump into <repo>\data\backups
#   ops\backup.ps1 -KeepDays 30
#   ops\backup.ps1 -KeepDays 0    # remove every earlier backup, keep this one
#   ops\backup.ps1 -MirrorKeep 2   # cap the mirror at the newest 2 per kind
#   ops\backup.ps1 -AcceptRowDrop  # rotate despite a held row-count gate
#
# Runs pg_dump INSIDE the container (no local postgres client needed).
# Each dump gets a pseudolife_manifest-<stamp>.json of its per-table row
# counts; a copy goes into the daemon, where /health reports it as
# last_backup.
param(
    [string]$Container = "pseudolife-mcp-postgres",
    [string]$DaemonContainer = "pseudolife-mcp-daemon",
    [string]$Db = "pseudolife_memory",
    [string]$User = "pseudolife",
    [string]$OutDir = "",
    $KeepDays = 7, # a fraction is a part of a day
    # Off-disk mirror (2026-07-02 review P2): backups on the same physical
    # disk as the bank die with it. Point this (or the env var) at a folder
    # on ANOTHER disk / synced share. Mirror failure warns, never throws —
    # the primary backup already succeeded and deploys must not abort
    # because a mirror drive is unplugged.
    [string]$MirrorDir = $env:PSEUDOLIFE_BACKUP_MIRROR,
    # Keep the newest N files per kind on the MIRROR, by filename stamp, and
    # this run's complete copy even beside N dumps with a tag in their name,
    # which sort above it (the mirror then holds one more than N) — the
    # mirror is typically a cloud-synced folder (Google Drive etc.) where
    # mtimes are untrustworthy and space is metered. 0 = the primary's
    # age-based KeepDays rotation (the pre-knob behavior).
    $MirrorKeep = $(
        if ($env:PSEUDOLIFE_BACKUP_MIRROR_KEEP) { $env:PSEUDOLIFE_BACKUP_MIRROR_KEEP } else { 0 }),
    # Row-count gate (2026-09-23 review): rotation used to promote any
    # complete dump, however empty, so a logical wipe followed by MirrorKeep
    # backups rotated every good copy off the mirror. When entries, facts or
    # lessons fell by more than this percentage against the last manifest
    # that was not itself held, the new dump is kept and nothing older is
    # deleted, locally or on the mirror. The legitimate drops seen so far
    # are in other tables (dream_run_slots 642 -> 526, 09-20..09-23), so a
    # quarter of a gated table is far outside normal churn.
    [ValidateRange(0, 100)][int]$MaxRowDropPercent = 25,
    # Acknowledge an intended drop: rotate anyway, and make this run the new
    # baseline. Without it the hold is sticky, run after run.
    [switch]$AcceptRowDrop,
    # Remove nothing older, here or on the mirror: a restore's safety backup
    # must not remove what it restores.
    [switch]$NoRotate
)

$ErrorActionPreference = "Stop"
# Read here, not by typed parameters, so that a fraction and an empty value
# arrive as they were given.
$days = if ("$KeepDays".Trim()) { $KeepDays -as [double] }
if (-not ($null -ne $days -and $days -ge 0)) { throw "-KeepDays must be a number of days, 0 or more, got '$KeepDays'" }
$KeepDays = $days
# Further back than dates go, no file is old enough.
$cutoff = try { (Get-Date).AddDays(-$KeepDays) } catch { [datetime]::MinValue }
$count = if ("$MirrorKeep".Trim()) { $MirrorKeep -as [double] }
if (-not ($null -ne $count -and $count -ge 0 -and $count -le 10000 -and $count -eq [math]::Floor($count))) {
    throw "-MirrorKeep (or PSEUDOLIFE_BACKUP_MIRROR_KEEP) must be a whole number from 0 to 10000, got '$MirrorKeep'"
}
$MirrorKeep = [int]$count
$repo = Split-Path -Parent $PSScriptRoot

# One word of a command that a person can paste into PowerShell, and the
# container, database and login options that differ from the defaults, as a
# printed command must repeat them to reach the same bank.
function Format-ShellWord([string]$Word) { "'" + ($Word -replace "['\u2018\u2019\u201a\u201b]", '$0$0') + "'" }
function Get-TargetOptions {
    $options = ""
    if ($Container -ne "pseudolife-mcp-postgres") { $options += " -Container $(Format-ShellWord $Container)" }
    if ($DaemonContainer -ne "pseudolife-mcp-daemon") { $options += " -DaemonContainer $(Format-ShellWord $DaemonContainer)" }
    if ($Db -cne "pseudolife_memory") { $options += " -Db $(Format-ShellWord $Db)" }
    if ($User -cne "pseudolife") { $options += " -User $(Format-ShellWord $User)" }
    $options
}
if (-not $OutDir) { $OutDir = Join-Path $repo "data\backups" }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$out = Join-Path $OutDir "pseudolife_memory-$stamp.sql.gz"
# This run's own files, which no rotation below may remove: -KeepDays 0 makes
# them old enough, and a tagged mirror dump sorts above their stamp.
$own = "*-$stamp.*"

# PostgreSQL writes this as the last line of every plain-format dump.
$dumpMarker = "PostgreSQL database dump complete"

function Read-Dump([string]$Path) {
    # Checked on the HOST artifact, after the copy out of the container, so
    # one test covers three failure modes: the gzip decompresses, pg_dump
    # ran to completion, and `docker cp` did not truncate it. The stream
    # cannot be seeked, so it is read through once, line by line, in
    # constant memory. The same pass counts each table's COPY rows for the
    # manifest: plain-format COPY data holds one row per line (embedded
    # newlines are escaped), ending at a line that is exactly "\.".
    # The marker only counts outside COPY data, where a stored memory that
    # happens to quote it cannot pass for the end of the dump. pg_dump
    # writes it last, so a dump cut off inside COPY data never reaches it.
    $tables = [ordered]@{}
    $complete = $false
    try {
        $fs = [System.IO.File]::OpenRead($Path)
        try {
            $gz = [System.IO.Compression.GZipStream]::new(
                $fs, [System.IO.Compression.CompressionMode]::Decompress)
            try {
                $reader = [System.IO.StreamReader]::new($gz)
                $table = $null
                $rows = 0
                while ($null -ne ($line = $reader.ReadLine())) {
                    if ($null -ne $table) {
                        if ($line -ceq '\.') { $tables[$table] = $rows; $table = $null }
                        else { $rows++ }
                    } elseif ($line -cmatch '^COPY (\S+) .*FROM stdin;$') {
                        $table = $Matches[1]
                        $rows = 0
                    } elseif ($line -ceq "-- $dumpMarker") {
                        $complete = $true
                    }
                }
            } finally { $gz.Dispose() }
        } finally { $fs.Dispose() }
    } catch {
        # A corrupt gzip (the other shape of a killed dump) is not complete.
        Write-Warning "could not read back the dump artifact: $_"
        $complete = $false
    }
    return @{ Complete = $complete; Tables = $tables }
}

Write-Host "Dumping $Db from container $Container -> $out"
# Dump + compress INSIDE the container, then copy the artifact out. This
# avoids piping binary through PowerShell entirely — `Set-Content -Encoding
# Byte` was removed in PowerShell 7, and `>` redirection mangles bytes as
# UTF-16. -Fc would be smaller but plain+gzip is trivially restorable with
# psql.
#
# pg_dump writes the gzip ITSELF (-Z9, plain format) rather than being piped
# into a separate gzip: the container's POSIX sh has no `pipefail`, so a
# pipeline hands `docker exec` the LAST command's status, and a pg_dump that
# died partway still produced a non-empty, perfectly valid gzip of a
# truncated dump — which passed the only other guard here, a zero-length
# check. One process means the status really is pg_dump's, and (unlike
# dumping to a temp file first) it costs no uncompressed scratch space
# inside the container.
$tmp = "/tmp/pl_backup-$stamp.sql.gz"
docker exec $Container sh -c "pg_dump -U $User -d $Db -Z9 > $tmp"
if ($LASTEXITCODE -ne 0) { throw "pg_dump failed inside container $Container" }
# Land on a .part name and promote only once the artifact verifies: a
# rejected dump must never sit in the backup folder looking like the newest
# good backup (restore.ps1 and the rotation below both glob *.sql.gz).
$part = "$out.part"
docker cp "${Container}:$tmp" $part
docker exec $Container rm -f $tmp
if (-not (Test-Path $part) -or (Get-Item $part).Length -eq 0) {
    throw "backup artifact missing or empty: $part"
}
$dump = Read-Dump $part
if (-not $dump.Complete) {
    # Kept, not deleted: a truncated dump is the evidence for whatever went
    # wrong, and the previous good backups sit untouched beside it.
    throw ("backup is INCOMPLETE - the dump is truncated ('$dumpMarker' " +
           "missing). Nothing was promoted; the rejected artifact is at $part")
}
Move-Item -LiteralPath $part -Destination $out -Force

# Row-count gate: compare against the newest usable manifest that was not
# itself held, in the out-dir OR the mirror. Skipping held runs keeps the
# hold on until -AcceptRowDrop; otherwise the next backup would compare the
# wiped bank with itself and rotation would resume. Searching the mirror
# covers a deploy from a fresh worktree, whose empty out-dir has no history
# but which prunes the same shared mirror.
#
# A manifest is usable only if it parses and carries a count for every gated
# table: an empty or count-less one registers no drop at all, so trusting it
# would wave a wipe through, and the "ok" manifest that run wrote would
# become every later run's baseline. For the same reason the gate fails
# CLOSED when history existed that it could not use (all manifests unusable,
# or a folder it could not list: an offline share may hold the only history
# of a fresh worktree). Dumps written before manifests existed are history
# too: with no manifest anywhere, the newest complete stamp-named dump is
# read as the baseline, so the first run after an upgrade cannot mark an
# already-wiped bank "ok". Only a truly empty history rotates without one.
$gatedTables = "public.entries", "public.facts", "public.lessons"
$manifestOut = Join-Path $OutDir "pseudolife_manifest-$stamp.json"
$outName = Split-Path $out -Leaf
function Test-UsableManifest($m) {
    if ($m -isnot [pscustomobject] -or $m.tables -isnot [pscustomobject]) { return $false }
    if ($m.rotation -notin "ok", "accepted", "held") { return $false }
    foreach ($t in $gatedTables) {
        $v = $m.tables.PSObject.Properties[$t]
        if (-not $v -or -not ($v.Value -is [long] -or $v.Value -is [int])) { return $false }
    }
    return $true
}
$searchDirs = @($OutDir)
if ($MirrorDir -and (Test-Path -LiteralPath $MirrorDir)) { $searchDirs += $MirrorDir }
$candidates = @()
$legacyDumps = @()
$listFailures = @()
$orphans = 0
foreach ($d in $searchDirs) {
    try {
        $files = @(Get-ChildItem -LiteralPath $d -File)
    } catch {
        Write-Warning "could not list $d for backup manifests: $_"
        $listFailures += $d
        continue
    }
    $manifests = @($files | Where-Object { $_.Name -like "pseudolife_manifest-*.json" })
    if ($d -ne $OutDir) {
        # On the mirror a manifest can stand without its dump, after a copy
        # that failed or during one. It is history then, but no baseline.
        $paired = @($manifests | Where-Object {
                $files.Name -contains ($_.Name -replace '^pseudolife_manifest-(.*)\.json$', 'pseudolife_memory-$1.sql.gz') })
        $orphans += $manifests.Count - $paired.Count
        $manifests = $paired
    }
    $candidates += $manifests
    # Stamp-shaped names only: a tagged artifact (a migration cutover dump)
    # sorts above every date stamp and is not a routine backup.
    $legacyDumps += @($files | Where-Object {
            $_.Name -match '^pseudolife_memory-\d{8}-\d{6}\.sql\.gz$' -and $_.Name -ne $outName })
}
$baseline = $null
$unusable = @()
foreach ($m in ($candidates | Sort-Object Name -Descending)) {
    $parsed = $null
    try { $parsed = Get-Content -LiteralPath $m.FullName -Raw | ConvertFrom-Json } catch { }
    if (-not (Test-UsableManifest $parsed)) { $unusable += $m.Name; continue }
    if ($parsed.rotation -eq "held") { continue }
    $baseline = @{ Name = $m.Name; Data = $parsed; Dir = $m.DirectoryName }
    break
}
if ($candidates.Count -eq 0) {
    # Out-dir first for a name present in both folders (-Stable keeps it).
    foreach ($ld in ($legacyDumps | Sort-Object Name -Descending -Stable)) {
        $scan = Read-Dump $ld.FullName
        $legacy = [pscustomobject]@{
            rotation = "ok"; dump = $ld.Name; tables = [pscustomobject]$scan.Tables }
        if (-not $scan.Complete -or -not (Test-UsableManifest $legacy)) {
            $unusable += $ld.Name; continue
        }
        $baseline = @{ Name = $ld.Name; Data = $legacy; Dir = $ld.DirectoryName }
        break
    }
}
if ($unusable) { Write-Warning ("skipped unusable backup baseline(s): " + ($unusable -join ", ")) }
$history = $orphans + $candidates.Count + $(if ($candidates.Count -eq 0) { $legacyDumps.Count } else { 0 })
$blind = (-not $baseline) -and ($history -gt 0 -or $listFailures.Count -gt 0)
$drops = @()
if ($baseline) {
    foreach ($t in $gatedTables) {
        $before = [long]$baseline.Data.tables.PSObject.Properties[$t].Value
        # A gated table missing from the dump is a drop to zero.
        $after = if ($dump.Tables.Contains($t)) { [long]$dump.Tables[$t] } else { 0 }
        if ($before -gt 0 -and ($before - $after) * 100 -gt $before * $MaxRowDropPercent) {
            $pct = [math]::Floor(($before - $after) * 100 / $before)
            $drops += "$t $before -> $after (-$pct%)"
        }
    }
}
$rotation = if (-not $drops -and -not $blind) { "ok" } elseif ($AcceptRowDrop) { "accepted" } else { "held" }
$note = ""
$restoreHint = ""
if ($drops) {
    $goodDump = $baseline.Data.dump
    $note = ("fell by more than $MaxRowDropPercent% since $($baseline.Name): " +
             ($drops -join "; ") + "; last good dump: $goodDump")
    # restore.ps1 skips held dumps when no file is named; naming the last
    # good one is still the unambiguous way back. Only the rehearsal is named
    # here: the earlier backup may be of another database than this one, and
    # a rehearsal that passes prints the command that replaces the bank.
    $restoreHint = ("`nTo go back to the last good backup, first try it. This changes nothing in the bank, " +
                    "and when it passes, it prints the command that replaces the bank:`n" +
                    "    & $(Format-ShellWord (Join-Path $PSScriptRoot "restore.ps1")) " +
                    "-BackupFile $(Format-ShellWord (Join-Path $baseline.Dir $goodDump))$(Get-TargetOptions)")
} elseif ($blind) {
    $note = "no usable baseline among $history earlier backup record(s)"
    foreach ($d in $listFailures) { $note += "; could not list $d" }
}
[ordered]@{
    dump       = Split-Path $out -Leaf
    created_at = (Get-Date).ToUniversalTime().ToString(
        "yyyy-MM-dd'T'HH:mm:ss'Z'", [Globalization.CultureInfo]::InvariantCulture)
    rotation   = $rotation
    baseline   = if ($baseline) { $baseline.Name } else { $null }
    note       = $note
    tables     = $dump.Tables
} | ConvertTo-Json -Depth 3 | Set-Content -LiteralPath $manifestOut -Encoding utf8NoBOM
if ($rotation -eq "held") {
    Write-Warning ("ROW-COUNT GATE: $note. Rotation and mirror pruning are HELD: " +
        "nothing older is deleted and the new dump is kept. If this " +
        "is intended, re-run with -AcceptRowDrop; until then every backup holds.$restoreHint")
} elseif ($rotation -eq "accepted") {
    Write-Warning ("ROW-COUNT GATE: $note. Accepted (-AcceptRowDrop): rotating, " +
        "and this backup is the new baseline.")
}

# State volume (see the header; a restored pre-v57 dump needs the files from
# before v57 for its one-time import), tarred from inside the daemon
# container — the only place those live. Warn, never throw: the DB dump
# above is the critical artifact and deploys must not abort because the
# daemon happens to be stopped (the skip is loud).
$stateOut = Join-Path $OutDir "pseudolife_state-$stamp.tgz"
$stateTmp = "/tmp/pl_state-$stamp.tgz"
$copied = $false
try {
    try {
        docker exec $DaemonContainer sh -c "tar czf $stateTmp -C /data ."
        if ($LASTEXITCODE -ne 0) { throw "tar failed inside container $DaemonContainer" }
        docker cp "${DaemonContainer}:$stateTmp" "$stateOut.part"
        if ($LASTEXITCODE -ne 0) { throw "docker cp from $DaemonContainer failed" }
    } finally {
        try { docker exec $DaemonContainer rm -f $stateTmp *> $null } catch { }
    }
    if (-not (Test-Path -LiteralPath "$stateOut.part") -or (Get-Item -LiteralPath "$stateOut.part").Length -eq 0) {
        throw "state artifact missing or empty: $stateOut.part"
    }
    $copied = $true
    # Its name only once it is whole, as for the dump: the mirror, a restore
    # and the rotation go by the name.
    Move-Item -LiteralPath "$stateOut.part" -Destination $stateOut -Force
    Write-Host "State volume -> $stateOut"
} catch {
    $reason = "$_"
    # A piece would only fill the disk; one that cannot be removed ages out.
    if (-not $copied) { Remove-Item -LiteralPath "$stateOut.part" -Force -ErrorAction SilentlyContinue }
    Write-Warning "STATE VOLUME NOT BACKED UP (config.yaml, graph snapshots and any files from before schema v57 live there): $reason. Is the daemon running, and is there room for the archive in $OutDir and in the container? The older state archives are kept until a run makes a new one."
}

# Rotation. Rejected .part artifacts age out on the same window: they are
# kept as evidence (see the completeness check above), but a dump that keeps
# failing must not pile up full-size files forever on a machine that is
# already having a bad day. Listed explicitly because the Windows filter
# `*.sql.gz` does NOT match `*.sql.gz.part` — which is also why a rejected
# artifact cannot masquerade as a backup. A held row-count gate skips it all,
# and so does -NoRotate.
# A run that made no state tar removes none, here and on the mirror, so the
# last one stays whatever its age.
$keepStates = if (Test-Path -LiteralPath $stateOut) { "" } else { "pseudolife_state-*.tgz" }
if ($rotation -ne "held" -and -not $NoRotate) {
    try {
        $stuck = $null
        foreach ($pat in "pseudolife_memory-*.sql.gz", "pseudolife_memory-*.sql.gz.part",
                         "pseudolife_state-*.tgz", "pseudolife_state-*.tgz.part", "pseudolife_manifest-*.json") {
            Get-ChildItem $OutDir -Filter $pat |
                Where-Object { $_.Name -notlike $own -and $_.Name -notlike $keepStates -and $_.LastWriteTime -lt $cutoff } |
                ForEach-Object {
                    try {
                        if ($_.PSIsContainer) { throw "$($_.FullName) is a folder" } # Remove-Item could ask
                        Remove-Item -LiteralPath $_.FullName -Force
                    } catch { $stuck = "$_" }
                }
        }
        if ($stuck) { throw $stuck }
    } catch {
        Write-Warning "could not remove older backups from ${OutDir}: $_"
    }
}

# Off-disk mirror (opt-in; KeepDays retention, or newest-N per kind with
# -MirrorKeep). A dump's name there is the sign that its set is whole: the
# state tar, the manifest and the dump are copied as .part and checked, and
# only then renamed, the dump last. A run that fails before that changes
# nothing there. A held gate still copies; it only skips the rotation.
if ($MirrorDir) {
    $mirrorSet = @($manifestOut, $out)
    if ((Test-Path -LiteralPath $stateOut) -and (Get-Item -LiteralPath $stateOut).Length -gt 0) { $mirrorSet = @($stateOut) + $mirrorSet }
    function Test-Whole($artifact, $copy) { # whether the copy is there with the artifact's size
        (Test-Path -LiteralPath $copy) -and (Get-Item -LiteralPath $copy).Length -eq (Get-Item -LiteralPath $artifact).Length
    }
    # Not Join-Path, which throws when the drive is gone.
    function Get-MirrorPath($artifact) { [IO.Path]::Combine($MirrorDir, (Split-Path $artifact -Leaf)) }
    $onMirror = $false
    $sameFolder = $false
    try {
        New-Item -ItemType Directory -Force -Path $MirrorDir | Out-Null
        # The backup folder itself, under whatever path, shows the first file at once.
        New-Item -ItemType File -Force -Path "$(Get-MirrorPath $out).part" | Out-Null
        $sameFolder = Test-Path -LiteralPath "$out.part"
        if ($sameFolder) { throw "the mirror is the backup folder itself" }
        if (-not $NoRotate) {
            # What a killed run left: exactly our names, and nobody has written to it for a week by
            # the file's own time.
            $partName = '^pseudolife_(memory-\d{8}-\d{6}\.sql\.gz|state-\d{8}-\d{6}\.tgz|manifest-\d{8}-\d{6}\.json)\.part$'
            try {
                Get-ChildItem -LiteralPath $MirrorDir -Filter "pseudolife_*.part" -File |
                    Where-Object { $_.Name -match $partName -and $_.LastWriteTime -lt (Get-Date).AddDays(-7) } |
                    Remove-Item -Force -ErrorAction SilentlyContinue
            } catch { } # they only take space
        }
        foreach ($a in $mirrorSet) {
            $m = Get-MirrorPath $a
            Copy-Item -LiteralPath $a -Destination "$m.part" -Force
            if (-not (Test-Whole $a "$m.part")) { throw "the copy $m.part is not complete" }
        }
        foreach ($a in $mirrorSet) {
            $m = Get-MirrorPath $a
            # Judged by what is there, not by Move-Item's answer: over a
            # network the reply can get lost. Tried again, because a virus
            # scanner or a sync client can hold a new file for some seconds.
            $renamed = $false
            foreach ($wait in 0, 2, 8) {
                Start-Sleep $wait
                $answer = "no error was reported"
                try { Move-Item -LiteralPath "$m.part" -Destination $m -Force } catch { $answer = "$_" }
                $renamed = (Test-Whole $a $m) -and -not (Test-Path -LiteralPath "$m.part")
                if ($renamed) { break }
            }
            if (-not $renamed) { throw "could not rename $m.part ($answer)" }
            Write-Host "Mirrored to $m"
        }
        $onMirror = $true
    } catch {
        $reason = "$_"
        $mirrorSet | ForEach-Object { Remove-Item -LiteralPath "$(Get-MirrorPath $_).part" -Force -ErrorAction SilentlyContinue }
        if ($sameFolder) {
            Write-Warning "the mirror $MirrorDir is the backup folder itself; nothing was mirrored"
        } else {
            $newest = try {
                (Get-ChildItem -LiteralPath $MirrorDir -Filter "pseudolife_memory-*.sql.gz" |
                    Where-Object { $_.Name -match '^pseudolife_memory-\d{8}-\d{6}\.sql\.gz$' } | Sort-Object Name | Select-Object -Last 1 |
                    # With its size: a broken copy of an older version keeps its name.
                    ForEach-Object { "$($_.Name) ($($_.Length) bytes)" })
            } catch { }
            if (-not $newest) { $newest = "unknown" }
            Write-Warning ("backup mirror failed (primary backup is safe): $reason. This run's files could not be " +
                "confirmed in $MirrorDir. No older backup was removed there; its newest dump is $newest.")
        }
    }
    if ($onMirror -and $rotation -ne "held" -and -not $NoRotate) {
        try {
            $stuck = $null
            foreach ($pat in "pseudolife_memory-*.sql.gz", "pseudolife_state-*.tgz",
                             "pseudolife_manifest-*.json") {
                $older = Get-ChildItem -LiteralPath $MirrorDir -Filter $pat
                $older = if ($MirrorKeep -gt 0) {
                    $older | Sort-Object Name -Descending | Select-Object -Skip $MirrorKeep
                } else {
                    $older | Where-Object { $_.LastWriteTime -lt $cutoff }
                }
                foreach ($f in @($older)) {
                    if ($f.Name -like $own -or $f.Name -like $keepStates) { continue }
                    # A state tar or manifest goes with its dump, never before it,
                    # nor while another run is still copying that dump.
                    $dump = $f.FullName -replace 'pseudolife_[a-z]+-([^\\/]*)\.(tgz|json)$', 'pseudolife_memory-$1.sql.gz'
                    if ($dump -ne $f.FullName -and ((Test-Path -LiteralPath "$dump.part") -or (Test-Path -LiteralPath $dump))) { continue }
                    try {
                        if ($f.PSIsContainer) { throw "$($f.FullName) is a folder" }
                        Remove-Item -LiteralPath $f.FullName -Force
                    } catch { $stuck = "$_" }
                }
            }
            if ($stuck) { throw $stuck }
        } catch {
            Write-Warning "could not remove older backups from the mirror: $_"
        }
    }
}

# Record this backup inside the daemon, where /health reports it as
# last_backup: the host's backup folder is invisible to the container, and
# an age nobody can see is how 2026-09-14..20 went six days without a dump
# unnoticed. Warn, never throw — same reasoning as the state tar.
try {
    docker cp $manifestOut "${DaemonContainer}:/data/last-backup.json"
    if ($LASTEXITCODE -ne 0) { throw "docker cp exited $LASTEXITCODE" }
    Write-Host "Recorded in the daemon (/health last_backup)"
} catch {
    Write-Warning ("could not record the backup in the daemon's /data/last-backup.json " +
        "(/health last_backup will read older than it is): $_")
}

if ($rotation -eq "held") {
    Write-Warning "Backup complete, but rotation is HELD by the row-count gate (see above). Nothing was deleted."
} elseif ($NoRotate) {
    Write-Host "Backup complete in $OutDir. Nothing older was removed (-NoRotate)."
} else {
    Write-Host "Backup complete. Retained last $KeepDays days in $OutDir"
}
