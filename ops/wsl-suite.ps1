# Run this checkout's test suite inside WSL instead of on native Windows.
#
#   pwsh ops/wsl-suite.ps1                      # the full suite (xdist workers
#                                               # sized to WSL's CPUs and memory;
#                                               # PSEUDOLIFE_SUITE_WORKERS=1: one process)
#   pwsh ops/wsl-suite.ps1 -q -n 2              # still the full suite: display
#                                               # options and a worker choice
#   pwsh ops/wsl-suite.ps1 tests/test_suite_lock.py   # anything else goes to pytest
#                                               # unchanged (ops/wsl-suite.sh,
#                                               # plan_run, has the contract)
#   $env:PSEUDOLIFE_SUITE_PROFILE='1'           # also profile the run (the
#                                               # profile stays in WSL's
#                                               # ~/.pseudolife-mcp/suite-profiles)
#   $env:PSEUDOLIFE_SUITE_NATIVE_CLIENT='1'     # also build the native client
#                                               # in WSL and run the tests that
#                                               # need it, as the hosted `test`
#                                               # lane does (Linux only: not the
#                                               # macOS or Windows lanes)
#
# Every run says before pytest starts whether it used the real native client
# (`wsl-suite: real client: yes|no`); off by default here, while
# ops/remote-suite.ps1 turns it on for an integrate/* batch branch. The
# build runs in WSL from the tested copy into one cache per machine that
# only these runs write (PSEUDOLIFE_SUITE_CARGO_TARGET_DIR, a Linux path, else
# WSL's ~/.cache/pseudolife-suite/cargo-target; never a general
# CARGO_TARGET_DIR) and refuses under 8 GB free there; a failed build fails
# the run. ops/wsl-suite.sh, after "PSEUDOLIFE_SUITE_NATIVE_CLIENT=1: build",
# has the rest.
#
# A full suite on native Windows starts Git Bash processes in bursts that
# stalled mouse input on the maintainer's host (tests/suite_lock.py carries
# the 2026-10-02 measurement). Inside WSL the same run never touches the
# Windows console subsystem. ops/wsl-suite.sh does the work on the Linux
# side: a per-checkout uv environment, then pytest; this wrapper converts
# the checkout path and forwards the settings the run needs.
#
# The run tests the checkout's committed HEAD from a copy on the Linux
# filesystem (see ops/wsl-suite.sh for why), so a checkout with uncommitted
# changes to tracked files is refused: commit first, which is also what a
# PR's "tested head" needs. PSEUDOLIFE_WSL_SUITE_SOURCE=worktree tests the
# working tree over /mnt/c instead (git-dependent tests then fail or skip).
#
# The lock a WSL run takes lives in the WSL home and cannot see a Windows
# run's lock, which is why a host that adopts this refuses native Windows
# full runs (PSEUDOLIFE_SUITE_WINDOWS / full-suite.windows). Run with
# `pwsh -File` (as above), every argument reaches ops/wsl-suite.sh unchanged,
# `--` included (called from inside a PowerShell session, PowerShell drops a
# `--`), and that script decides what pytest runs;
# PSEUDOLIFE_WSL_DISTRO picks the distribution (default: WSL's default
# one). The exit code is pytest's.
#
# A host with a second machine configured for full suites
# (~/.pseudolife-mcp/locks/full-suite.remote ssh=, or PSEUDOLIFE_SUITE_REMOTE)
# runs them there, and in WSL here only while its owner has said this PC is
# available (~/.pseudolife-mcp/locks/pc-available; ops/suite-availability.ps1
# has the format), so a FULL run started here directly is refused with the
# command that runs it remotely; targeted runs are untouched (ops/wsl-suite.sh
# refuses the default full run, and tests/conftest.py any arguments that
# still select the whole suite, with the suite lock's own classifier).
# PSEUDOLIFE_SUITE_WHERE=local overrides
# that, and says so; ops/remote-suite.ps1 marks a local run it chose by that
# rule (PSEUDOLIFE_SUITE_CHOSEN=local). With no remote configured nothing
# changes.
#
# The run logs in to the test Postgres with the test login file
# (PSEUDOLIFE_TEST_PG_LOGIN_FILE, else ~/.pseudolife-mcp/test-pg.env, written
# by `pseudolife-mcp test-login create`) when there is one; only without it
# does the checkout's ops/.env, the bank owner's password, go to WSL.

$ErrorActionPreference = 'Stop'
# Refusals exit 2 (usage); Write-Error would throw under Stop and exit 1.
function Fail([string]$message) { [Console]::Error.WriteLine("wsl-suite: $message"); exit 2 }
. (Join-Path $PSScriptRoot 'suite-availability.ps1')

$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$distro = @()
if ($env:PSEUDOLIFE_WSL_DISTRO) { $distro = @('-d', $env:PSEUDOLIFE_WSL_DISTRO) }

$linuxRoot = (& wsl.exe @distro -e wslpath -a ($root -replace '\\', '/'))
if ($LASTEXITCODE -ne 0 -or -not $linuxRoot) {
    Fail "could not map $root into WSL (is a distribution installed?)"
}

# What the run reads from the environment: the board mirror's bearer and
# daemon URL (so the run shows on the board as the full-suite lease), and the
# suite's own settings. /p translates a Windows path into a WSL one.
$forward = @(@(
    'PSEUDOLIFE_MCP_TOKEN', 'PSEUDOLIFE_MCP_DAEMON_URL', 'PSEUDOLIFE_AGENT_PROJECT',
    'PSEUDOLIFE_TEST_PG_PASSWORD', 'PSEUDOLIFE_TEST_PG_USER', 'PSEUDOLIFE_TEST_PG_HOST_PORT',
    'PSEUDOLIFE_TEST_DATABASE_URL',
    'PSEUDOLIFE_REQUIRE_TEST_POSTGRES',
    'PSEUDOLIFE_SUITE_LOCK', 'PSEUDOLIFE_SUITE_SLOTS', 'PSEUDOLIFE_TEST_CUDA',
    'PSEUDOLIFE_SUITE_VENV', 'PSEUDOLIFE_SUITE_PYTHON', 'PSEUDOLIFE_SUITE_PRUNE',
    'PSEUDOLIFE_SUITE_PRUNE_DAYS', 'PSEUDOLIFE_SUITE_KEEP', 'PSEUDOLIFE_SUITE_WORKERS',
    'PSEUDOLIFE_SUITE_PROFILE', 'PSEUDOLIFE_SUITE_PROFILE_INTERVAL', 'HF_HUB_OFFLINE',
    'PSEUDOLIFE_SUITE_NATIVE_CLIENT', 'PSEUDOLIFE_SUITE_CARGO_TARGET_DIR'
) | Where-Object { Test-Path "env:$_" })
# The token file only when there is no token value: under /mnt/c it shows
# loose permissions, and the board client refuses a credential file that is
# not owner-only (seen 2026-10-02), so the run would leave the board.
$paths = @()
if (-not $env:PSEUDOLIFE_MCP_TOKEN -and $env:PSEUDOLIFE_MCP_TOKEN_FILE) {
    $paths = @('PSEUDOLIFE_MCP_TOKEN_FILE/p')
}
$copy = @{}
# The board episode of the session that started this run, so the run's
# `lease hold` does not mail that session about its own run (#2390). The
# rule is `lease hold`'s own: PSEUDOLIFE_LEASE_LAUNCHER, else the one host
# session id this process has; with none, or both hosts (CODEX_SESSION_ID
# counts as Codex), nothing goes over and the notice goes to everyone it
# concerns, as before.
# A Claude id names this process's own board row only when the plugin's
# host record for CLAUDE_PID (line 1 the id the hooks take the shim to have registered
# under, line 2 the session they last wrote it for, both hashed) names it
# twice: /clear and /resume move the inherited id away from the row's (#2390).
# Known residual (#2399): after a session start or switch the hooks could
# not prove, the record names the new id twice while this process's row may
# carry another, so a live row carrying that id (the id its shim started
# under, even after its process moved on) is not told; the Stop gate and
# wait-mail share that gap.
function Test-OwnClaudeSession([string]$id) {
    # Any failure (an unmapped drive, an unreadable record) proves nothing:
    # nobody is identified, and the run goes on.
    try {
        $claudePid = "$env:CLAUDE_PID"
        if ($claudePid -notmatch '^[0-9]+$') { return $false }
        $dir = "$env:PSEUDOLIFE_DIGEST_DIR"
        if (-not $dir) { $dir = Join-Path ([Environment]::GetFolderPath('UserProfile')) '.pseudolife-mcp/digests' }
        $record = Join-Path $dir "claude-$claudePid.host"
        $item = Get-Item -LiteralPath $record -Force -ErrorAction SilentlyContinue
        if (-not $item -or $item.PSIsContainer -or $item.LinkType) { return $false }
        $lines = @(Get-Content -LiteralPath $record -TotalCount 2 -ErrorAction SilentlyContinue)
        $sha = [Security.Cryptography.SHA256]::Create()
        $key = -join ($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($id)) | ForEach-Object { $_.ToString('x2') })
        return ($lines.Count -eq 2 -and $lines[0] -ceq $key -and $lines[1] -ceq $key)
    } catch { return $false }
}
$launcher = "$env:PSEUDOLIFE_LEASE_LAUNCHER".Trim()
if (-not $launcher) {
    $claudeSession = "$env:CLAUDE_CODE_SESSION_ID".Trim()
    $codexThread = "$env:CODEX_THREAD_ID".Trim()
    $codexMarker = [bool]$codexThread -or [bool]"$env:CODEX_SESSION_ID".Trim()
    if ($claudeSession -and -not $codexMarker) { if (Test-OwnClaudeSession $claudeSession) { $launcher = $claudeSession } }
    elseif ($codexThread -and -not $claudeSession) { $launcher = $codexThread }
}
if ($launcher) {
    $copy['PSEUDOLIFE_LEASE_LAUNCHER'] = $launcher
    $forward += @('PSEUDOLIFE_LEASE_LAUNCHER')
}
# Whether a full run may use this PC (the header): while
# PSEUDOLIFE_SUITE_PC_UNAVAILABLE carries the reason, ops/wsl-suite.sh refuses
# the default full run and tests/conftest.py any other full one.
$userHome = [Environment]::GetFolderPath('UserProfile')
if ((Get-SuiteRemote $userHome) -and $env:PSEUDOLIFE_SUITE_CHOSEN -eq 'local') {
    # Never silent: set by hand, this skips the availability rule.
    Write-Host ("wsl-suite: PSEUDOLIFE_SUITE_CHOSEN=local: ops/remote-suite.ps1 chose this PC by the " +
        "availability rule, so it is not checked again here (set by hand, it overrides the rule)")
} elseif (Get-SuiteRemote $userHome) {
    $availability = Get-SuiteAvailability $userHome
    if (-not $availability.Available) {
        if ($env:PSEUDOLIFE_SUITE_WHERE -eq 'local') {
            Write-Host ("wsl-suite: PSEUDOLIFE_SUITE_WHERE=local overrides the availability rule: a full run " +
                "goes ahead on this PC although it is not available for full suites ($($availability.Why))")
        } else {
            $copy['PSEUDOLIFE_SUITE_PC_UNAVAILABLE'] = $availability.Why
            $forward += @('PSEUDOLIFE_SUITE_PC_UNAVAILABLE')
        }
    }
}
# The test login (`pseudolife-mcp test-login create`): a Postgres role that
# cannot open the bank, in a file outside the checkout. The run reads it in
# place over /mnt/c, and then needs no ops/.env, which holds the bank owner's
# password beside the daemon's bearer tokens, so that file is not copied.
$login = $env:PSEUDOLIFE_TEST_PG_LOGIN_FILE
if (-not $login) {
    $login = Join-Path ([Environment]::GetFolderPath('UserProfile')) '.pseudolife-mcp/test-pg.env'
}
$hasLogin = Test-Path -LiteralPath $login -PathType Leaf
if ($hasLogin) {
    $copy['PSEUDOLIFE_TEST_PG_LOGIN_FILE'] = (Resolve-Path -LiteralPath $login).Path
    $paths += @('PSEUDOLIFE_TEST_PG_LOGIN_FILE/p')
}
# An enclosing `pseudolife-mcp lease run NAME -- pwsh ops/wsl-suite.ps1`
# holds NAME's board lease until this run ends, so the run's suite lock must
# not wait for it there (it would wait forever). WSL cannot see a Windows
# lock or process, so a lease name goes over (PSEUDOLIFE_LEASES_HELD, through
# WSLENV) only when, as enclosed() in tests/suite_lock.py checks, the pid
# PSEUDOLIFE_LEASES_HELD_PIDS records for it is a live ancestor of this
# script, or its lock file here is held; the WSL side trusts exactly that. A caller's own WSLENV entry for the
# marker is dropped, so nothing else carries it over.
function Get-LeaseLockName([string]$name) {
    # The native client's lease lock file name (rust/shim/src/cli/lease/lock.rs file_name)
    $safe = $name -replace '[^A-Za-z0-9._-]', '_'
    if ($safe -cne $name) {
        $digest = [Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($name))
        $safe += '-' + (-join ($digest[0..3] | ForEach-Object { $_.ToString('x2') }))
    }
    "lease-$safe.lock"
}
function Get-AncestorPids {
    # This process's ancestors from one process listing, stopping at a parent
    # newer than its child (a reused pid); empty when the listing fails.
    $procs = @{}
    try {
        Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId, CreationDate |
            ForEach-Object { $procs[[int]$_.ProcessId] = $_ }
    } catch { return , @() }
    $ancestors = [Collections.Generic.List[int]]::new()
    $current = $procs[[int]$PID]
    while ($current) {
        $parent = $procs[[int]$current.ParentProcessId]
        if (-not $parent -or $parent.CreationDate -gt $current.CreationDate -or
                $ancestors.Contains([int]$parent.ProcessId)) { break }
        $ancestors.Add([int]$parent.ProcessId)
        $current = $parent
    }
    , $ancestors
}
function Test-LeaseLockHeld([string]$path) {
    # os_lock.probe: the holder locks the first byte (msvcrt.locking).
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return $false }
    try {
        $file = [IO.File]::Open($path, 'Open', 'ReadWrite', 'ReadWrite')
    } catch { return $false }
    try { $file.Lock(0, 1); $file.Unlock(0, 1); return $false }
    catch [IO.IOException] { return $true }
    finally { $file.Dispose() }
}
if ($env:PSEUDOLIFE_LEASES_HELD) {
    $leaseDir = $env:PSEUDOLIFE_LEASE_LOCK_DIR
    if (-not $leaseDir) {
        $leaseDir = Join-Path ([Environment]::GetFolderPath('UserProfile')) '.pseudolife-mcp/locks'
    }
    $pids = @{}
    if ($env:PSEUDOLIFE_LEASES_HELD_PIDS) {
        try { $pids = $env:PSEUDOLIFE_LEASES_HELD_PIDS | ConvertFrom-Json -AsHashtable } catch { }
        if ($pids -isnot [hashtable]) { $pids = @{} }
    }
    $ancestors = if ($pids.Count) { Get-AncestorPids } else { @() }
    $heldHere = @($env:PSEUDOLIFE_LEASES_HELD -split ',' | Where-Object {
        $recorded = if ($_) { $pids[$_] } else { $null }
        $_ -and ((($recorded -is [long] -or $recorded -is [int]) -and
            ($ancestors -contains [int]$recorded)) -or
            (Test-LeaseLockHeld (Join-Path $leaseDir (Get-LeaseLockName $_))))
    })
    if ($heldHere.Count) {
        $copy['PSEUDOLIFE_LEASES_HELD'] = $heldHere -join ','
        $forward += @('PSEUDOLIFE_LEASES_HELD')
    }
}
if ($env:PSEUDOLIFE_WSL_SUITE_SOURCE -ne 'worktree') {
    $dirty = git -C $root status --porcelain --untracked-files=no
    if ($LASTEXITCODE -ne 0) { Fail "$root is not a git checkout" }
    if ($dirty) {
        Fail ("$root has uncommitted changes; the run tests the committed HEAD, " +
            "so commit first (or set PSEUDOLIFE_WSL_SUITE_SOURCE=worktree)")
    }
    $copy['PSEUDOLIFE_SUITE_COMMIT'] = (git -C $root rev-parse HEAD)
    $copy['PSEUDOLIFE_SUITE_GIT_COMMON'] = (Resolve-Path (git -C $root rev-parse --path-format=absolute --git-common-dir)).Path
    $copy['PSEUDOLIFE_SUITE_NAME'] = (Split-Path $root -Leaf)
    $paths += @('PSEUDOLIFE_SUITE_GIT_COMMON/p')
    # Without the test login the run falls back to the checkout's ops/.env.
    if (-not $hasLogin) {
        $copy['PSEUDOLIFE_SUITE_ENV_FILE'] = (Join-Path $root 'ops\.env')
        $paths += @('PSEUDOLIFE_SUITE_ENV_FILE/p')
    }
    $forward += @('PSEUDOLIFE_SUITE_COMMIT', 'PSEUDOLIFE_SUITE_NAME')
}
$entries = @($forward) + @($paths)
$saved = $env:WSLENV
$savedCopy = @{}
foreach ($k in $copy.Keys) { $savedCopy[$k] = [Environment]::GetEnvironmentVariable($k) }
if ($saved) {
    # The marker crosses only as checked above, never on the caller's say-so.
    $kept = @($saved -split ':' | Where-Object {
        $_ -and (($_ -split '/', 2)[0] -ne 'PSEUDOLIFE_LEASES_HELD')
    })
    $entries = $kept + $entries
}
try {
    # Restored afterwards: run with `&` or dot-sourced, this script shares the
    # caller's environment, and a later wsl call there must not inherit it.
    $env:WSLENV = $entries -join ':'
    foreach ($k in $copy.Keys) { [Environment]::SetEnvironmentVariable($k, $copy[$k]) }
    & wsl.exe @distro --cd $linuxRoot -e bash ops/wsl-suite.sh @args
    $code = $LASTEXITCODE
} finally {
    $env:WSLENV = $saved
    foreach ($k in $savedCopy.Keys) { [Environment]::SetEnvironmentVariable($k, $savedCopy[$k]) }
}
exit $code
