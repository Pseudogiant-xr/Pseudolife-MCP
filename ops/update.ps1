#Requires -Version 7
# Prompt, rerun and refusal behaviour follow docs/dev/install-ux.md; read it
# before changing what this script asks or prints.
# Safely update ONLY the Pseudolife-MCP daemon to the current checkout code.
#
#   ops\update.ps1                 # backup -> tag rollback -> daemon-only rebuild -> health
#   ops\update.ps1 -Native         # accepted, changes nothing (always native)
#   ops\update.ps1 -Tag pre-x      # name the rollback image tag suffix
#   ops\update.ps1 -NoBackup       # skip the pg_dump (NOT recommended)
#   ops\update.ps1 -KeepRollbacks 5  # rollback tags to retain (default 2)
#   ops\update.ps1 -KeepCacheHours 24 # build cache to retain, hours (default 168)
#   ops\update.ps1 -NoCachePrune     # skip build-cache retention entirely
#   ops\update.ps1 -HealthRetries 30 -HealthDelayMs 1500  # health-wait budget
#   ops\update.ps1 -ForceRollbackTag # tag the rollback even when the version
#                                    # tag is not the running daemon's image
#   ops\update.ps1 -All              # after the daemon: shim, plugin cache,
#                                    # Codex hooks
#   ops\update.ps1 -AllowDirty       # deploy a tree with uncommitted or
#                                    # untracked files (stamped dirty=true),
#                                    # or one git cannot describe (unknown)
#   ops\update.ps1 -NoTestLogin      # do not create the test suite's own
#                                    # Postgres login (made when it is
#                                    # missing and the bundled Postgres
#                                    # runs here: a contributor's host)
#   ops\update.ps1 -ClientsOnly      # not here: -All moves the clients with the daemon; pseudolife-mcp update --clients-only for a release
#
# The deploy itself is the installed native client's
# `pseudolife-mcp update --checkout <this checkout>` (checkout mode); this
# script only maps its flags. The Python updater is retired (maintainer
# ruling, 1 December 2026): without a native client that runs checkout
# deploys the script refuses, naming ops\install.ps1, and changes nothing. It
# rebuilds + recreates ONLY the daemon container (`--no-deps`), so Postgres
# and the extractor are never touched; the bank lives in EXTERNAL volumes
# and nothing here ever runs `down -v`. Run after `git pull`; local edits
# must be committed first (or deployed with -AllowDirty).
param(
    [switch]$Native,
    [ValidateSet("python", "rust")][string]$Engine,
    [switch]$Shadow,
    [string]$Tag = "",
    [switch]$NoBackup,
    [switch]$ForceRollbackTag,
    [int]$KeepRollbacks = 2,
    [int]$KeepCacheHours = 168,
    [switch]$NoCachePrune,
    [int]$HealthRetries = 30,
    [int]$HealthDelayMs = 1500,
    [switch]$All,
    [switch]$AllowDirty,
    [switch]$NoTestLogin,
    [switch]$ClientsOnly
)

$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot

# A release-mode option of `pseudolife-mcp update`; this script deploys the checkout.
if ($ClientsOnly) {
    [Console]::Error.WriteLine("-ClientsOnly is a release-mode option; a checkout deploy builds what the tree holds (-All moves this checkout's clients with the daemon; pseudolife-mcp update --clients-only installs the newest release's clients alone)")
    exit 2
}

$updateArgs = @("--checkout", $repo, "--keep-rollbacks", "$KeepRollbacks", "--keep-cache-hours", "$KeepCacheHours",
                "--health-retries", "$HealthRetries", "--health-delay-ms", "$HealthDelayMs")
if ($Tag) { $updateArgs += @("--rollback-tag", $Tag) }
if ($Engine) { $updateArgs += @("--engine", $Engine) }
if ($Shadow) { $updateArgs += "--shadow" }
if ($NoBackup) { $updateArgs += "--no-backup" }
if ($ForceRollbackTag) { $updateArgs += "--force-rollback-tag" }
if ($NoCachePrune) { $updateArgs += "--no-cache-prune" }
if ($All) { $updateArgs += "--all" }
if ($AllowDirty) { $updateArgs += "--allow-dirty" }
if ($NoTestLogin) { $updateArgs += "--no-test-login" }

$nativeCli = $env:PSEUDOLIFE_NATIVE_CLI
if (-not $nativeCli) { $nativeCli = $env:PSEUDOLIFE_SHIM_LAUNCHER }
if (-not $nativeCli) {
    # Where the installer on this OS puts the stable launcher.
    if ($IsWindows -or ($null -eq $IsWindows)) {
        $localData = if ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { Join-Path $HOME 'AppData/Local' }
        $nativeCli = Join-Path $localData 'pseudolife-mcp/bin/pseudolife-mcp.exe'
    } else {
        $dataHome = if ($env:XDG_DATA_HOME) { $env:XDG_DATA_HOME } else { Join-Path $HOME '.local/share' }
        $nativeCli = Join-Path $dataHome 'pseudolife-mcp/bin/pseudolife-mcp'
    }
}
if ($args.Count -gt 0) {
    [Console]::Error.WriteLine('unknown update argument; use the documented update parameters; nothing was changed')
    exit 2
}
# The installed native client runs the deploy. An installed runtime alone
# does not prove it implements checkout deploys, so it must answer the
# capability line first.
if (-not (Test-Path -LiteralPath $nativeCli -PathType Leaf)) {
    [Console]::Error.WriteLine("The native pseudolife-mcp client, which runs checkout deploys, is not installed at ${nativeCli}: run ops\install.ps1, or set PSEUDOLIFE_NATIVE_CLI to it. Nothing was changed.")
    exit 1
}
$nativeHelp = 'pseudolife-mcp native-update-v1'
$verifiedNative = $false
try {
    $helpOutput = & $nativeCli update --native-capability 2>$null
    $verifiedNative = $LASTEXITCODE -eq 0 -and ($helpOutput -join "`n") -ceq $nativeHelp
} catch { $verifiedNative = $false }
if (-not $verifiedNative) {
    [Console]::Error.WriteLine("The native pseudolife-mcp client at $nativeCli does not run checkout deploys (it does not answer update --native-capability with $nativeHelp): rerun ops\install.ps1 to update it, or set PSEUDOLIFE_NATIVE_CLI to one that does. Nothing was changed.")
    exit 1
}
& $nativeCli update @updateArgs
exit $LASTEXITCODE
