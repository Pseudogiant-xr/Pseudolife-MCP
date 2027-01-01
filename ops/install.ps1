#Requires -Version 7
# ^ Windows PowerShell 5.1 (powershell.exe) writes UTF-8 WITH a BOM, which
#   garbles the first key of ops/.env and can break settings.json parsing —
#   run this under pwsh 7+ (winget install Microsoft.PowerShell).
# Prompt, rerun and refusal behaviour follow docs/dev/install-ux.md; read it
# before changing what this script asks or prints.
# The Pseudolife-MCP installer. It runs ops\install-native.ps1, the native
# client's installer, with these same parameters: its parameter block is
# this one, and "the header" below is that script's header, which
# documents them.
param(
    # The modes, and the deprecated spellings the extractor modes block maps.
    # >>> extractor catalogue: validate set >>>
    [ValidateSet("", "sidecar", "claude-only", "claude-fallback", "openai-only",
                 "openai-fallback", "endpoint", "endpoint-fallback",
                 "sonnet-only", "sonnet-fallback", "codex-only", "codex-fallback")]
    # <<< extractor catalogue: validate set <<<
    [string]$Extractor = "",
    # Checked by the extractor modes block: an endpoint mode takes any name.
    [string]$Model = "",
    [string]$ExtractorUrl = "",
    # Comma/space-separated provider list (claude|claude-desktop|codex|gemini|
    # generic, plus the both/all aliases) — validated by Get-ProviderList, not
    # ValidateSet, which cannot express a list.
    [string]$Client = "",
    # Explicit ownership avoids duplicating hooks from an installed Codex plugin.
    [ValidateSet("auto", "manual", "plugin", "skip")]
    [string]$CodexHooks = "auto",
    # yes is explicit consent to PseudoLife hook execution and an auto fallback,
    # and lets later updates approve the hooks again for each release they install.
    [ValidateSet("ask", "yes", "no")]
    [string]$CodexHookTrust = "ask",
    [ValidateSet("", "append", "skip")]
    [string]$ClaudeMd = "",
    [ValidateSet("", "append", "skip", "auto")]
    [string]$Instructions = "",
    [string]$AgentsFile = "",
    # 0 = auto: 8082 for the Claude shim modes, 8086 for the Codex ones.
    [int]$ShimPort = 0,
    [ValidateSet("shim", "http")]
    [string]$Transport = "shim",
    # Install the Claude Code plugin (hooks + commands) when claude is a client.
    [ValidateSet("auto", "skip")]
    [string]$ClaudePlugin = "auto",
    # With the plugin installed, remove the hooks an earlier install wrote to
    # ~/.claude/settings.json; ask prompts, and unattended runs keep them.
    [ValidateSet("ask", "remove", "keep")]
    [string]$ClaudeLegacyHooks = "ask",
    [switch]$Yes,
    [switch]$NoArt,
    # Refused: it asked for an install without a bearer token, and the daemon needs one.
    [switch]$NoToken,
    # Client-only install against a daemon running elsewhere (see the header).
    [string]$DaemonUrl = "",
    [string]$TokenFile = "",
    [switch]$ClientOnly,
    [switch]$ReadToken,
    [string]$PairingCode = "",
    # Client-only: the daily client update task (see the header).
    [string]$ClientUpdateSchedule = "ask",
    # Refused: the tunnel was retired.
    [switch]$Tunnel,
    # Also give the test suite its own Postgres login (see the header).
    [switch]$TestLogin,
    # The Docker daemon engine (see the header).
    [ValidateSet("", "rust", "python")]
    [string]$Engine = ""
)
# >>> client engine >>>
# This installer installs the native client: ops\install-native.ps1, with
# these same parameters. The Python client is retired (maintainer ruling,
# 1 December 2026), so PSEUDOLIFE_SHIM_ENGINE=python is refused, and so is a
# Python choice an earlier install recorded in ~\.pseudolife-mcp\client-engine
# unless PSEUDOLIFE_SHIM_ENGINE=native moves the machine (the native
# installer then removes the record). Each refusal changes nothing. The
# variable is read case-sensitively, as pseudolife-mcp update reads it.
# The record lives in the home Python's Path.home() names too (USERPROFILE on
# Windows), and says python when its text, trimmed, is exactly that.
$clientEngineHome = if ($IsWindows -and $env:USERPROFILE) { $env:USERPROFILE } else { $HOME }
$clientEngineRecord = Join-Path (Join-Path $clientEngineHome ".pseudolife-mcp") "client-engine"
$clientEngine = "$env:PSEUDOLIFE_SHIM_ENGINE"
if ($clientEngine -ceq "") {
    $recorded = $null
    try { $recorded = ([System.IO.File]::ReadAllText($clientEngineRecord)).Trim() } catch { $recorded = $null }
    if ($recorded -ceq "python") {
        [Console]::Error.WriteLine("This machine recorded a Python client choice in $clientEngineRecord; the Python client is retired. To move this machine to the native client, rerun with `$env:PSEUDOLIFE_SHIM_ENGINE = 'native' (the record is removed then). Nothing was changed.")
        exit 2
    }
} elseif ($clientEngine -ceq "python") {
    [Console]::Error.WriteLine("PSEUDOLIFE_SHIM_ENGINE=python is retired: the Python client gets no more releases, so this installer installs only the native client. Remove it (Remove-Item Env:PSEUDOLIFE_SHIM_ENGINE, or set it to native) and rerun. Nothing was changed.")
    exit 2
} elseif ($clientEngine -cne "native") {
    [Console]::Error.WriteLine("PSEUDOLIFE_SHIM_ENGINE=$clientEngine is not a client this installer installs: use native (the native client), or unset it. Nothing was changed.")
    exit 2
}
# Exit as the native installer would run by itself: 0 when it ends normally
# (its last native command's code is not its result), its own code when it
# exits with one, 1 when it stops on an error.
$nativeInstaller = Join-Path $PSScriptRoot "install-native.ps1"
if (-not (Test-Path -LiteralPath $nativeInstaller -PathType Leaf)) {
    [Console]::Error.WriteLine("This checkout has no $nativeInstaller, which installs the native client (it predates the native installer): update the checkout (git pull) and rerun. Nothing was changed.")
    exit 2
}
$global:LASTEXITCODE = 0
$global:pseudolifeInstallerRefused = $true
$failedStatus = 0
try {
    & $nativeInstaller @PSBoundParameters
    if (-not $?) { $failedStatus = if ($LASTEXITCODE) { $LASTEXITCODE } else { 1 } }
} catch {
    Write-Error -ErrorRecord $_ -ErrorAction Continue
    $failedStatus = 1
}
# A failure before the first change is a refusal, whatever stopped it.
if ($failedStatus -eq 1 -and $global:pseudolifeInstallerRefused) { $failedStatus = 2 }
# A refusal after one is a failure.
elseif ($failedStatus -eq 2 -and -not $global:pseudolifeInstallerRefused) { $failedStatus = 1 }
exit $failedStatus
# <<< client engine <<<
