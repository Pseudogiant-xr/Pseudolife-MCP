#Requires -Version 7
# Native Windows override for Codex. Claude keeps the existing Bash commands.
param([ValidateSet('SessionStart', 'MemoryPolicy', 'UserPromptSubmit', 'CoordinationStart', 'CoordinationPrompt', 'SessionEnd', 'Stop', 'SubagentStop', 'SubagentBoardGuard',
    'SubagentBoardStart', 'SubagentBoardStop', 'StopFailure')][string]$Event)
$ErrorActionPreference = 'Stop'

# The StopFailure entry is Claude Code's re-arm after a turn that ended on an
# API or sign-in error (stop-wake.sh stop-failure, which Claude Code runs on
# every platform). Codex 0.167.0 does not list the event (2026-11-07); one
# that runs this command gets nothing: no park gate after a failed turn.
if ($Event -eq 'StopFailure') {
    try { [void][Console]::In.ReadToEnd() } catch {}
    exit 0
}

# The PreToolUse entry is Claude Code's subagent board guard
# (subagent-board-guard.sh, which Claude Code runs on every platform). Codex
# runs this command instead, and a Codex child has a board address of its
# own, so here the guard allows every call: stdin drained, nothing printed.
if ($Event -eq 'SubagentBoardGuard') {
    try { [void][Console]::In.ReadToEnd() } catch {}
    exit 0
}

# The second SubagentStop entry, and the SubagentStart entry, carry Claude
# Code's subagent liveness hook (subagent-board.sh, schema v50), which Claude
# runs through the bash command. Codex loads the same hooks.json and on
# Windows runs this one: its native subagents have board addresses of their
# own, linked to their parent by the shim, so here there is nothing to do.
# Exit before reading anything: falling through would reach the SessionEnd
# request at the bottom.
if ($Event -in 'SubagentBoardStart', 'SubagentBoardStop') {
    try { [void][Console]::In.ReadToEnd() } catch {}
    exit 0
}

function Write-Context([string]$text) {
    $hookEvent = switch ($Event) {
        'MemoryPolicy' { 'SessionStart' }
        'CoordinationStart' { 'SessionStart' }
        'CoordinationPrompt' { 'UserPromptSubmit' }
        default { $Event }
    }
    @{ hookSpecificOutput = @{ hookEventName = $hookEvent; additionalContext = $text } } |
        # Redirected stdout can inherit an OEM console code page. Escaping
        # Unicode keeps the JSON bytes valid regardless of that encoding.
        ConvertTo-Json -Depth 4 -Compress -EscapeHandling EscapeNonAscii
}

# Per-session coordination digest written by the shim's adapter; the same
# path derivation as user-prompt-submit.sh (SHA-256 of the session id under
# PSEUDOLIFE_DIGEST_DIR, default ~/.pseudolife-mcp/digests).
function Get-DigestDir {
    if ($env:PSEUDOLIFE_DIGEST_DIR) { return $env:PSEUDOLIFE_DIGEST_DIR }
    return Join-Path $HOME '.pseudolife-mcp/digests'
}

# The plugin release this hook runs from (release.json beside the script),
# sent with SessionStart so the daemon can open the briefing with a notice
# when the two differ. Not the manifest: the plugin carries no version there,
# so Claude Code installs each update beside the copy running sessions use.
# '' without release.json or for a non-version value.
function Get-PluginVersion {
    $root = if ($env:CLAUDE_PLUGIN_ROOT) { $env:CLAUDE_PLUGIN_ROOT } else { Join-Path $PSScriptRoot '..' }
    try {
        $release = Get-Content -LiteralPath (Join-Path $root 'release.json') -Raw | ConvertFrom-Json
        $version = [string]$release.version
    } catch { return '' }
    if ($version -match '^[0-9A-Za-z.+-]{1,32}$') { return $version }
    return ''
}

# A digest of the hook scripts beside this one, so the daemon can tell
# a cached plugin at its own version apart from its own hooks (the version
# only moves with a release). Same function as pseudolife_memory.plugin_hooks
# and session-start.sh: SHA-256 over `name NUL bytes NUL`, CRLF read as LF.
function Get-PluginHooksDigest {
    $names = @('lifecycle.ps1', 'session-start.sh', 'user-prompt-submit.sh', 'coordination-start.sh', 'coordination-prompt.sh', 'session-end.sh', 'stop-wake.sh', 'subagent-board-guard.sh', 'subagent-board.sh')
    $stream = New-Object IO.MemoryStream
    try {
        foreach ($name in $names) {
            $path = Join-Path $PSScriptRoot $name
            if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return '' }
            $body = [IO.File]::ReadAllBytes($path)
            $text = [Text.Encoding]::Latin1.GetString($body) -replace "`r`n", "`n"
            $chunk = [Text.Encoding]::UTF8.GetBytes($name) + [byte[]]@(0) + [Text.Encoding]::Latin1.GetBytes($text) + [byte[]]@(0)
            $stream.Write($chunk, 0, $chunk.Length)
        }
        $hash = [Security.Cryptography.SHA256]::Create().ComputeHash($stream.ToArray())
        return ([BitConverter]::ToString($hash) -replace '-', '').ToLowerInvariant()
    } catch { return '' }
}

# The shim launcher (pseudolife_memory/runtimes.py) when it exists and PATH
# does not find it, else ''. The installers do not put its directory on PATH.
function Get-ShimLauncherOffPath {
    try {
        $launcher = if ($env:PSEUDOLIFE_SHIM_LAUNCHER) { $env:PSEUDOLIFE_SHIM_LAUNCHER }
            elseif ($env:OS -eq 'Windows_NT') { Join-Path $env:LOCALAPPDATA 'pseudolife-mcp\bin\pseudolife-mcp.exe' }
            else {
                $data = if ($env:XDG_DATA_HOME) { $env:XDG_DATA_HOME } else { Join-Path $HOME '.local/share' }
                Join-Path $data 'pseudolife-mcp/bin/pseudolife-mcp'
            }
        if (-not (Test-Path -LiteralPath $launcher -PathType Leaf)) { return '' }
        $wanted = (Resolve-Path -LiteralPath $launcher).Path
        $found = Get-Command pseudolife-mcp -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($found) {
            $item = Get-Item -LiteralPath $found.Source
            $target = if ($item.LinkTarget) { [IO.Path]::GetFullPath($item.LinkTarget, $item.DirectoryName) } else { $item.FullName }
            $comparison = if ($env:OS -eq 'Windows_NT') { [StringComparison]::OrdinalIgnoreCase } else { [StringComparison]::Ordinal }
            if ([string]::Equals($target, $wanted, $comparison)) { return '' }
        }
        return $wanted
    } catch { return '' }
}

# The folder a path names, with every junction and symbolic link along it
# followed, as bash's `pwd -P` and the native client's canonicalize resolve
# it, so home compares by the folder it is and not by how it is spelled: a
# home reached through a link would otherwise send the home folder's name,
# which is usually the user's. Each existing component takes its name as
# PowerShell reports it, which on Windows is the long form of an 8.3 short
# name. A component that does not exist is kept as written. A link whose
# target cannot be read, or a loop of links, throws, so the caller sends
# nothing rather than a name it could not check.
function Resolve-PhysicalDir([string]$Path) {
    $full = [IO.Path]::GetFullPath($Path)
    $cur = [IO.Path]::GetPathRoot($full)
    $pending = [Collections.Generic.Stack[string]]::new()
    $push = {
        param([string]$Rest)
        $parts = @($Rest -split '[/\\]' | Where-Object { $_ })
        for ($i = $parts.Count - 1; $i -ge 0; $i--) { $pending.Push($parts[$i]) }
    }
    & $push $full.Substring($cur.Length)
    $hops = 0
    while ($pending.Count) {
        $part = $pending.Pop()
        if ($part -eq '.') { continue }
        if ($part -eq '..') {
            $parent = [IO.Path]::GetDirectoryName($cur)
            if ($parent) { $cur = $parent }
            continue
        }
        $next = [IO.Path]::Combine($cur, $part)
        $item = Get-Item -LiteralPath $next -Force -ErrorAction SilentlyContinue
        if (-not $item) { $cur = $next; continue }
        if ($item.LinkType -notin 'Junction', 'SymbolicLink') {
            $cur = [IO.Path]::Combine($cur, $item.Name)
            continue
        }
        $target = "$(@($item.Target)[0])"
        if (-not $target) { throw "unreadable link target" }
        if (++$hops -gt 40) { throw "too many links" }
        # A device-path target (\??\C:\..., \\?\UNC\server\...) as a
        # plain path.
        if ($target.StartsWith('\??\UNC\') -or $target.StartsWith('\\?\UNC\')) {
            $target = '\\' + $target.Substring(8)
        } elseif ($target.StartsWith('\??\') -or $target.StartsWith('\\?\')) {
            $target = $target.Substring(4)
        }
        # A volume mount point names a volume, not a folder path: keep it.
        if ($target -match '\AVolume\{') { $cur = [IO.Path]::Combine($cur, $item.Name); continue }
        # The target's own components are walked too, so a link inside it
        # is followed and its `..` steps up from where the link led.
        if ([IO.Path]::IsPathFullyQualified($target)) {
            $cur = [IO.Path]::GetPathRoot($target)
            & $push $target.Substring($cur.Length)
        } elseif ($target -match '\A[/\\]') {
            $cur = [IO.Path]::GetPathRoot($cur)
            & $push $target
        } elseif ([IO.Path]::IsPathRooted($target)) {
            # A drive-relative target (C:dir): resolved against its drive.
            $target = [IO.Path]::GetFullPath($target)
            $cur = [IO.Path]::GetPathRoot($target)
            & $push $target.Substring($cur.Length)
        } else {
            & $push $target
        }
    }
    return $cur
}

# The session's project, by name only, so the daemon can show the lessons
# that fit it (issue #1515): in a repository, the origin remote's repository
# name when the origin is a remote URL (a scheme URL other than file://, or
# scp-form host:path), else the main checkout's folder name (a worktree
# gives its main checkout's); outside one, this folder's name. Never a path,
# and '' from the home folder or a filesystem root, or for a repository
# rooted at either (dotfiles at home). Same rule as session-start.sh and the
# native client's `briefing` (rust/shim/src/cli/project_name.rs).
function Test-UnnamedDir([string]$Path) {
    $physical = Resolve-PhysicalDir $Path
    $full = $physical.TrimEnd('/', '\')
    $root = [IO.Path]::GetPathRoot($physical).TrimEnd('/', '\')
    $homeDir = (Resolve-PhysicalDir $HOME).TrimEnd('/', '\')
    $comparison = if ($IsWindows) { [StringComparison]::OrdinalIgnoreCase } else { [StringComparison]::Ordinal }
    return (-not $full -or [string]::Equals($full, $root, $comparison) -or [string]::Equals($full, $homeDir, $comparison))
}

# The path part of a remote URL: after the authority of a scheme:// URL (any
# scheme but file), or after the colon of host:path (a colon before any
# slash, a host of two or more characters so a drive letter is not one, no
# backslash). '' for a local path, whose folder may be the user's.
function Get-RemoteUrlPath([string]$Url) {
    $i = $Url.IndexOf('://')
    if ($i -ge 0) {
        $scheme = $Url.Substring(0, $i)
        if ($scheme -cnotmatch '\A[A-Za-z][A-Za-z0-9+.-]*\z' -or $scheme -ieq 'file') { return '' }
        $rest = $Url.Substring($i + 3)
        $j = $rest.IndexOf('/')
        if ($j -lt 0) { return '' }
        return $rest.Substring($j + 1)
    }
    $k = $Url.IndexOf(':')
    if ($k -le 1) { return '' }
    $hostPart = $Url.Substring(0, $k)
    if ($hostPart.Contains('/') -or $Url.Contains('\')) { return '' }
    return $Url.Substring($k + 1)
}
function Get-SessionProjectName {
    try {
        $dir = (Get-Location -PSProvider FileSystem).ProviderPath
        if (Test-UnnamedDir $dir) { return '' }
        $git = Get-Command git -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        # --git-common-dir prints a path relative to $dir, or an absolute one.
        $common = ''
        if ($git) {
            $common = "$(& $git.Source -C $dir rev-parse --git-common-dir 2>$null)"
            if ($LASTEXITCODE -ne 0) { $common = '' }
        }
        $common = $common.Trim()
        $checkout = ''
        if ($common) { $checkout = [IO.Path]::GetFullPath([IO.Path]::Combine($dir, $common)).TrimEnd('/', '\') }
        if ($checkout -and (Test-Path -LiteralPath $checkout -PathType Container)) {
            if ((Split-Path -Leaf $checkout) -ceq '.git') { $checkout = Split-Path -Parent $checkout }
            # A repository rooted at home or a root names nothing, whatever
            # its origin says.
            if (-not $checkout -or (Test-UnnamedDir $checkout)) { return '' }
            $url = "$(& $git.Source -C $dir config --get remote.origin.url 2>$null)"
            $path = (Get-RemoteUrlPath $url.Trim()).TrimEnd('/')
            if ($path.EndsWith('.git', [StringComparison]::Ordinal)) { $path = $path.Substring(0, $path.Length - 4) }
            $name = ($path -split '[/\\]')[-1]
            if (-not $name) { $name = (Split-Path -Leaf $checkout) -creplace '\.git$', '' }
        } else {
            $name = Split-Path -Leaf $dir.TrimEnd('/', '\')
        }
        # Counted in characters (Unicode scalar values), as the other clients count.
        if (-not $name -or @($name.EnumerateRunes()).Count -gt 100 -or $name -match '[\x00-\x1f\x7f/\\]') { return '' }
        return $name
    } catch { return '' }
}

function Get-DigestKey([string]$SessionId) {
    $bytes = [Text.Encoding]::UTF8.GetBytes($SessionId)
    $hash = [Security.Cryptography.SHA256]::Create().ComputeHash($bytes)
    return ([BitConverter]::ToString($hash) -replace '-', '').ToLowerInvariant()
}

# The thread's board address, which the shim names in <key>.agent beside its
# digest: 32 lower-case hex from a regular file (no reparse point), else ''.
# The hook endpoints take it as agent=<id>, and the daemon appends the
# maintainer's conductor's brief or reminder for a session holding an
# operator-granted conductor:<project> lease (spec 2026-10-14).
function Get-SessionAgent([string]$SessionId) {
    try {
        if ($SessionId -cnotmatch '^[A-Za-z0-9._-]{1,128}\z') { return '' }
        $agentPath = Join-Path (Get-DigestDir) ((Get-DigestKey $SessionId) + '.agent')
        if (-not (Test-Path -LiteralPath $agentPath -PathType Leaf) -or
            ((Get-Item -LiteralPath $agentPath -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) { return '' }
        $agentId = ([IO.File]::ReadAllText($agentPath) -split "`r?`n")[0]
        if ($agentId -cmatch '^[0-9a-f]{32}\z') { return $agentId }
    } catch {}
    return ''
}

# Returns the digest text to print this turn ('' when nothing changed) and
# advances the shared .seen marker; appends one ledger line per call.
function Read-TurnDigest([string]$SessionId) {
    $digestDir = Get-DigestDir
    if (-not $SessionId -or -not (Test-Path -LiteralPath $digestDir -PathType Container)) { return '' }
    $key = Get-DigestKey $SessionId
    $file = Join-Path $digestDir "$key.txt"
    # SessionStart's flag after a resume, compaction or /clear; it asks for
    # one prompt only, digest or not.
    $reprint = Join-Path $digestDir "$key.reprint"
    $flagged = Test-Path -LiteralPath $reprint -PathType Leaf
    [int64]$flaggedAt = -1
    if ($flagged) {
        try {
            [int64]$parsed = 0
            if ([int64]::TryParse([IO.File]::ReadAllText($reprint).Trim(), [ref]$parsed)) { $flaggedAt = $parsed }
        } catch {}
        try { Remove-Item -LiteralPath $reprint -Force } catch {}
    }
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { return '' }
    $seen = Join-Path $digestDir "$key.seen"
    $lines = [IO.File]::ReadAllText($file, [Text.Encoding]::UTF8) -split "`r?`n"
    [int64]$watermark = 0
    [int64]$last = 0
    $valid = [int64]::TryParse($lines[0].Trim(), [ref]$watermark)
    if (Test-Path -LiteralPath $seen -PathType Leaf) {
        [void][int64]::TryParse([IO.File]::ReadAllText($seen).Trim(), [ref]$last)
    }
    # Printed again unless something showed the digest since the flag was
    # set (the marker moved past the value it names).
    $again = $flagged -and ($flaggedAt -lt 0 -or $last -le $flaggedAt)
    $body = ''
    $printed = 0
    if ($valid -and ($watermark -gt $last -or $again)) {
        $body = (($lines | Select-Object -Skip 1) -join "`n").TrimEnd("`n", "`r")
        if ($body) { $printed = $body.Length + 1 }
        if ($watermark -gt $last) { [IO.File]::WriteAllText($seen, "$watermark`n") }
    }
    # The marker is already advanced: a ledger problem (the shim appends to
    # the same file and Windows refuses a concurrent open) must not lose
    # the body, so the ledger is best effort.
    try {
        $ledger = Join-Path $digestDir 'ledger.log'
        if ((Test-Path -LiteralPath $ledger -PathType Leaf) -and (Get-Item -LiteralPath $ledger).Length -gt 1048576) {
            $kept = Get-Content -LiteralPath $ledger -Tail 2000
            [IO.File]::WriteAllText($ledger, (($kept -join "`n") + "`n"))
        }
        $stamp = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
        $shown = if ($valid) { $watermark } else { 0 }
        [IO.File]::AppendAllText($ledger, "$stamp`thook`t$($key.Substring(0, 8))`t$shown`t$printed`n")
    } catch {}
    return $body
}

# Where an install puts the native client ('' when it cannot be told).
function Get-NativeClientPath {
    if ($env:PSEUDOLIFE_SHIM_LAUNCHER) { return $env:PSEUDOLIFE_SHIM_LAUNCHER }
    if ($env:OS -eq 'Windows_NT') { return Join-Path $env:LOCALAPPDATA 'pseudolife-mcp\bin\pseudolife-mcp.exe' }
    $data = if ($env:XDG_DATA_HOME) { $env:XDG_DATA_HOME } else { Join-Path $HOME '.local/share' }
    return Join-Path $data 'pseudolife-mcp/bin/pseudolife-mcp'
}

# A folder above a private file that is a reparse point (a symlink or a
# junction) is followed only when the native client says no other account can
# change it (rust/shim/src/private_path.rs), as the .sh hooks ask it. Only its
# exact verdict line with exit 0 counts, so an older or missing client refuses.
function Assert-PseudolifeAncestors([IO.FileInfo]$Item, [string]$Refusal) {
    $linked = $false
    $parent = $Item.Directory
    while ($parent) {
        if ($parent.Attributes -band [IO.FileAttributes]::ReparsePoint) { $linked = $true; break }
        $parent = $parent.Parent
    }
    if (-not $linked) { return }
    $launcher = Get-NativeClientPath
    if (-not (Test-Path -LiteralPath $launcher -PathType Leaf)) { throw $Refusal }
    $answer = (& $launcher private-path-check $Item.FullName 2>&1 | Out-String).TrimEnd("`r", "`n")
    if ($LASTEXITCODE -ne 0 -or $answer -cne 'pseudolife-private-path: trusted') { throw $Refusal }
}

# Throws unless the token in $File, which messages call $TokenFile, may go to
# the daemon address: the same rule as token_for_address in the .sh hooks. A
# token file that Pseudolife stores for a bank lies beside
# pseudolife-bank-address, which holds that bank's address in one line.
# Without that file (but not in a folder `banks/<20 hexadecimal digits>`, where
# it has to be), or when all of it is the address in use in the spelling
# Pseudolife stores, this decides alone; anything else the native client
# answers (rust/shim/src/bank_store.rs), and only its exact line counts.
function Assert-PseudolifeTokenAddress([string]$File, [string]$TokenFile, [string]$DaemonUrl) {
    $folder = Split-Path -Parent $File
    try {
        $beside = Get-Item -LiteralPath (Join-Path $folder 'pseudolife-bank-address') -Force -ErrorAction Stop
    } catch [Management.Automation.ItemNotFoundException] {
        # In a folder that Pseudolife made for a bank, that file was lost.
        if ($folder -notmatch '[\\/]banks[\\/][0-9a-f]{20}\z') { return }
        throw 'The file that names the address of the configured credential file is missing.'
    } catch {
        throw 'The file that names the address of the configured credential file cannot be read.'
    }
    $stored = ''
    if (-not $beside.PSIsContainer -and $beside.Length -le 1024 -and
        -not ($beside.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        try {
            $stored = [Text.Encoding]::ASCII.GetString(
                [IO.File]::ReadAllBytes($beside.FullName)) -replace '\r?\n\z', ''
        } catch {}
    }
    $authority = $DaemonUrl -replace '\A[A-Za-z]+://', ''
    $wanted = if ($authority -match ':') { $DaemonUrl }
        elseif ($DaemonUrl -match '\Ahttps:') { "${DaemonUrl}:443" } else { "${DaemonUrl}:80" }
    # An IPv4 host has four plain numbers, and a name does not end in one.
    $octet = '(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])'
    $canonical = "\Ahttps?://(($octet\.){3}$octet|([a-z0-9-]+\.)*[a-z-][a-z0-9-]*\.?):[1-9][0-9]*\z"
    if ($stored -ceq $wanted -and $stored -cmatch $canonical) { return }
    $refusal = 'The configured credential file is stored for another daemon address.'
    $launcher = Get-NativeClientPath
    if (-not (Test-Path -LiteralPath $launcher -PathType Leaf)) { throw $refusal }
    $answer = (& $launcher token-address-check $DaemonUrl $File $TokenFile 2>&1 | Out-String).TrimEnd("`r", "`n")
    if ($LASTEXITCODE -ne 0 -or $answer -cne 'pseudolife-token-address: same') { throw $refusal }
}

function Get-PseudolifeToken([string]$TokenFile, [string]$DaemonUrl) {
    if (-not $TokenFile) {
        return [string]$env:PSEUDOLIFE_MCP_TOKEN
    }
    $item = Get-Item -LiteralPath $TokenFile -Force
    if ($item.PSIsContainer -or $item.Length -lt 1 -or $item.Length -gt 4096 -or
        ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $item.LinkType) {
        throw 'The configured credential file is not a private regular file.'
    }
    Assert-PseudolifeAncestors $item 'The configured credential file is below a link the native client did not trust.'
    if ($IsWindows) {
        $acl = Get-Acl -LiteralPath $TokenFile
        $owner = ([Security.Principal.NTAccount]$acl.Owner).Translate(
            [Security.Principal.SecurityIdentifier]).Value
        $current = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        $allowed = @($acl.Access | Where-Object AccessControlType -eq Allow)
        foreach ($rule in $allowed) {
            $sid = $rule.IdentityReference.Translate(
                [Security.Principal.SecurityIdentifier]).Value
            if ($sid -notin $owner, 'S-1-3-4') {
                throw 'The configured credential file is not owner-only.'
            }
        }
        if (-not $acl.AreAccessRulesProtected -or $owner -ne $current -or -not $allowed) {
            throw 'The configured credential file is not owner-only.'
        }
    }
    # The address and the token come from one folder: its path has no link in
    # it, and Windows keeps the folder in place while the token file is open.
    $file = $item.FullName
    try { $file = Join-Path (Resolve-PhysicalDir $item.DirectoryName) $item.Name } catch {}
    $stream = [IO.File]::Open($file, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    try {
        Assert-PseudolifeTokenAddress $file $TokenFile $DaemonUrl
        $token = [IO.StreamReader]::new($stream, [Text.Encoding]::UTF8).ReadToEnd().TrimEnd(
            [char[]]"`r`n")
    } finally { $stream.Dispose() }
    if (-not $token -or $token.Length -gt 4096 -or $token -match '\s') {
        throw 'The configured credential file contains an invalid bearer token.'
    }
    return $token
}

function Get-PseudolifeConnection {
    $codexHome = if ($env:CODEX_HOME) {
        $env:CODEX_HOME
    } else {
        Join-Path ([Environment]::GetFolderPath('UserProfile')) '.codex'
    }
    $path = Join-Path $codexHome 'pseudolife/connection.json'
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return $null }
    $item = Get-Item -LiteralPath $path -Force
    if ($item.Length -lt 2 -or $item.Length -gt 16384 -or
        ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $item.LinkType) {
        throw 'The managed Codex connection file is unsafe.'
    }
    Assert-PseudolifeAncestors $item 'The managed Codex connection file is below a link the native client did not trust.'
    if ($IsWindows) {
        $acl = Get-Acl -LiteralPath $path
        $owner = ([Security.Principal.NTAccount]$acl.Owner).Translate(
            [Security.Principal.SecurityIdentifier]).Value
        $current = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        $allowed = @($acl.Access | Where-Object AccessControlType -eq Allow)
        foreach ($rule in $allowed) {
            $sid = $rule.IdentityReference.Translate(
                [Security.Principal.SecurityIdentifier]).Value
            if ($sid -notin $owner, 'S-1-3-4') {
                throw 'The managed Codex connection file is not owner-only.'
            }
        }
        if (-not $acl.AreAccessRulesProtected -or $owner -ne $current -or -not $allowed) {
            throw 'The managed Codex connection file is not owner-only.'
        }
    }
    $raw = [IO.File]::ReadAllText($path, [Text.Encoding]::UTF8)
    $canonical = '\A\{\r?\n  "version": 1,\r?\n  "daemon_url": "[A-Za-z0-9+/=]+",\r?\n  "token_file": "[A-Za-z0-9+/=]*"\r?\n\}\r?\n?\z'
    if ($raw -notmatch $canonical) {
        throw 'The managed Codex connection file is malformed.'
    }
    $connection = $raw | ConvertFrom-Json
    $properties = @($connection.PSObject.Properties.Name | Sort-Object)
    if (($properties -join ',') -ne 'daemon_url,token_file,version' -or
        $connection.version -ne 1 -or
        $connection.daemon_url -isnot [string] -or
        $connection.token_file -isnot [string]) {
        throw 'The managed Codex connection file is malformed.'
    }
    try {
        $strictUtf8 = [Text.UTF8Encoding]::new($false, $true)
        return [pscustomobject]@{
            daemon_url = $strictUtf8.GetString(
                [Convert]::FromBase64String($connection.daemon_url))
            token_file = $strictUtf8.GetString(
                [Convert]::FromBase64String($connection.token_file))
        }
    } catch {
        throw 'The managed Codex connection file is malformed.'
    }
}

# True only when no daemon listens at a loopback URL, as one connect per
# address tells (issue #2330). Windows retries a refused SYN for about two
# seconds before it reports the refusal, whatever the request timeout says:
# on the second Windows dev VM (12 December 2026, PowerShell 7.6.6) one
# request to a closed 127.0.0.1 port took 2.0-2.1 s, which left
# UserPromptSubmit at 2.9-3.6 s of its 5 s budget and SessionEnd at
# 2.9-3.5 s of its 3 s. The same connect with SYN retransmission off
# (SIO_TCP_INITIAL_RTO, MaxSynRetransmissions =
# TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS) is refused in 1 ms there, and an
# open port accepts in 0-3 ms.
# The host must be positively loopback: an IP literal, or a name the URI
# parser itself classes loopback (localhost) whose every address is one. Any
# other name is never resolved here. The request must go straight to that
# host: when .NET's default proxy, which Invoke-WebRequest uses, does not
# bypass the URL and names a proxy for it (HTTP_PROXY without a matching
# NO_PROXY, the Windows proxy settings), the request goes to the proxy
# instead, so a refusal here says nothing about it. That is asked in the
# order .NET's handler asks it, and only once the host is known to be
# loopback, so a remote name never reaches a proxy script. Each
# address is connected and closed; no byte is sent and no credential is
# involved. Every outcome but a refusal on every address (an accept, no
# answer in time, another error, the option unsupported, anything thrown, a
# proxied request, a platform other than Windows) returns false, and the
# caller makes its request as before.
function Test-LoopbackRefused([string]$RequestUri) {
    if (-not $IsWindows) { return $false }
    # How long the whole probe may take before the hook stops asking and
    # makes its request instead; it only matters when neither an accept nor
    # a refusal comes. On the same VM under 24 busy processes, a whole probe
    # in a fresh PowerShell (socket, option, connect, answer) took 18-48 ms
    # over 40 runs each against an open and a closed port, so this leaves
    # five times the worst seen.
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    $probeMilliseconds = 250
    try {
        $Url = [Uri]::new($RequestUri)
        $literal = $null
        if ([Net.IPAddress]::TryParse($Url.DnsSafeHost, [ref]$literal)) {
            $addresses = @($literal)
        } elseif ($Url.IsLoopback) {
            $addresses = @([Net.Dns]::GetHostAddresses($Url.DnsSafeHost))
        } else { return $false }
        if (-not $addresses) { return $false }
        foreach ($address in $addresses) {
            if (-not [Net.IPAddress]::IsLoopback($address)) { return $false }
        }
        $proxy = [Net.Http.HttpClient]::DefaultProxy
        if ($proxy -and -not $proxy.IsBypassed($Url) -and $null -ne $proxy.GetProxy($Url)) { return $false }
        # SIO_TCP_INITIAL_RTO = _WSAIOW(IOC_VENDOR, 17); its input is
        # TCP_INITIAL_RTO_PARAMETERS { USHORT Rtt = 0xFFFF (unspecified);
        # UCHAR MaxSynRetransmissions = 0xFE (none); one pad byte }.
        $sioTcpInitialRto = [int]0x98000011
        $noSynRetransmissions = [byte[]](0xFF, 0xFF, 0xFE, 0x00)
        foreach ($address in $addresses) {
            $left = $probeMilliseconds - $deadline.ElapsedMilliseconds
            if ($left -le 0) { return $false }
            $socket = [Net.Sockets.Socket]::new($address.AddressFamily,
                [Net.Sockets.SocketType]::Stream, [Net.Sockets.ProtocolType]::Tcp)
            try {
                [void]$socket.IOControl($sioTcpInitialRto, $noSynRetransmissions, $null)
                $connect = $socket.ConnectAsync($address, $Url.Port)
                try { if (-not $connect.Wait([int]$left)) { return $false } } catch {}
                if (-not $connect.IsFaulted) { return $false }
                $cause = $connect.Exception.GetBaseException()
                if ($cause -isnot [Net.Sockets.SocketException] -or
                    $cause.SocketErrorCode -ne [Net.Sockets.SocketError]::ConnectionRefused) { return $false }
            } finally { $socket.Dispose() }
        }
        return $true
    } catch { return $false }
}

# At a prompt the installed client does the whole hook
# (rust/shim/src/cli/plugin_prompt.rs). Exit code 0 is its whole answer; any
# other means that it left stdin unread, and the code below does the same work.
if ($Event -in 'UserPromptSubmit', 'CoordinationPrompt') {
    try {
        $client = if ($env:PSEUDOLIFE_SHIM_LAUNCHER) { $env:PSEUDOLIFE_SHIM_LAUNCHER }
            elseif ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'pseudolife-mcp\bin\pseudolife-mcp.exe' }
        # Its folder changes with every installed client. A client older than
        # this mode exits 2, and is asked again only after such a change; without
        # the digests' folder, where that is remembered, no client is asked.
        $digests = Get-DigestDir
        $ask = $client -and [IO.File]::Exists($client) -and [IO.Directory]::Exists($digests)
        $declined = Join-Path $digests 'plugin-prompt.declined'
        if ($ask -and [IO.File]::Exists($declined)) {
            $ask = [IO.File]::GetLastWriteTimeUtc($declined) -le
                [IO.Directory]::GetLastWriteTimeUtc([IO.Path]::GetDirectoryName($client))
        }
        $work = 'board'
        if ($Event -eq 'UserPromptSubmit') {
            $work = 'note'
            # Behind a proxy the request stays .NET's, which follows the
            # variables and the Windows proxy settings. The client itself
            # leaves an https bank, and every login that is not plain, to the
            # code below.
            $settings = 'HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Internet Settings'
            if ($env:HTTP_PROXY -or $env:ALL_PROXY -or ($IsWindows -and
                ([Microsoft.Win32.Registry]::GetValue($settings, 'ProxyEnable', 0) -or
                 [Microsoft.Win32.Registry]::GetValue($settings, 'AutoConfigURL', '')))) { $ask = $false }
        }
        if ($ask) {
            $env:PSEUDOLIFE_DIGEST_DIR = $digests
            & $client plugin-prompt $work --json 2>$null
            if ($LASTEXITCODE -eq 0) { exit 0 }
            if ($LASTEXITCODE -eq 2) { [IO.File]::WriteAllText($declined, '') }
        }
    } catch {}
}

$rawInput = [Console]::In.ReadToEnd()
$sessionId = ''
$startReason = ''
$stopHookActive = $false
$childThread = ''
try {
    $parsedInput = $rawInput | ConvertFrom-Json
    $sessionId = [string]$parsedInput.session_id
    $startReason = [string]$parsedInput.source
    if (-not $startReason) { $startReason = [string]$parsedInput.session_start_reason }
    $stopHookActive = ($parsedInput.stop_hook_active -eq $true)
    if ($parsedInput.agent_id -is [string]) { $childThread = $parsedInput.agent_id }
} catch {}

# Stop carries Claude Code's wake hook (stop-wake.sh), which Claude runs
# through the bash command. Codex loads the same hooks.json and on Windows
# runs this one instead (on macOS and Linux the bash script, which runs the
# same gate in Codex context), and gets only the park gate (schema v49): when the turn is
# not itself a Stop continuation and the shim has named this thread's board
# address in <key>.agent, one bounded request asks the daemon whether the
# thread parked since the turn began (the <key>.turn stamp CoordinationPrompt
# leaves). A block is returned the way Codex documents for Stop, JSON on
# stdout with exit 0: {"decision":"block","reason":<the daemon's message>},
# which Codex turns into a continuation prompt; a continuation's Stop
# carries stop_hook_active and is not asked. Allow, no address, or no
# answer prints nothing. Nothing else happens on Stop: no episode close,
# no .seen marker.
#
# SubagentStop runs the same gate for a Codex child thread (a native
# collaboration.spawn_agent child or a fork), which has its own board
# address: the shim records it under the child's MCP threadId, and Codex
# names the child in the payload's agent_id (equal to that threadId in the
# 2026-09-29 probe on Codex 0.158.0) while session_id stays the root
# thread's. The lookup is keyed by agent_id, which must be the canonical
# lower-case UUID the shim accepts; there is no fallback to session_id. A
# child gets no prompt hook, so no turn stamp: the daemon judges its
# standing record. Claude Code never runs this native command.
$gateQuery = $null
if ($Event -in 'Stop', 'SubagentStop') {
    $gateSubject = $sessionId
    $subjectShape = '^[A-Za-z0-9._-]{1,128}\z'
    if ($Event -eq 'SubagentStop') {
        $gateSubject = $childThread
        $subjectShape = '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\z'
    }
    if ($stopHookActive -or $gateSubject -cnotmatch $subjectShape) { exit 0 }
    # An explicit no to the wake hook or to coordination turns the gate off,
    # the same switches Claude Code's Stop command reads.
    foreach ($setting in @($env:PSEUDOLIFE_AGENT_WAKE_HOOK, $env:PSEUDOLIFE_AGENT_COORDINATION)) {
        if (([string]$setting).Trim().ToLowerInvariant() -in '0', 'false', 'no', 'off') { exit 0 }
    }
    try {
        $digestDir = Get-DigestDir
        $key = Get-DigestKey $gateSubject
        $agentPath = Join-Path $digestDir "$key.agent"
        if (-not (Test-Path -LiteralPath $agentPath -PathType Leaf) -or
            ((Get-Item -LiteralPath $agentPath -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) { exit 0 }
        $agentId = ([IO.File]::ReadAllText($agentPath) -split "`r?`n")[0].Trim()
        if ($agentId -cnotmatch '^[0-9a-f]{32}\z') { exit 0 }
        $gateQuery = "agent=$agentId"
        $turnPath = Join-Path $digestDir "$key.turn"
        if ((Test-Path -LiteralPath $turnPath -PathType Leaf) -and
            -not ((Get-Item -LiteralPath $turnPath -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            $since = ([IO.File]::ReadAllText($turnPath) -split "`r?`n")[0].Trim()
            if ($since -cmatch '^[0-9]{1,12}\z') { $gateQuery += "&since=$since" }
        }
    } catch { exit 0 }
}

# The per-turn memory-change note (UserPromptSubmit), as in session-start.sh
# memory-changes: no request without a safe session id.
if ($Event -eq 'UserPromptSubmit' -and $sessionId -cnotmatch '^[A-Za-z0-9._-]{1,128}\z') { exit 0 }

if ($Event -eq 'CoordinationPrompt') {
    try {
        if ($sessionId -cmatch '^[a-f0-9-]{36}\z') {
            $pendingPath = Join-Path (Get-DigestDir) ((Get-DigestKey $sessionId) + '.bell-pending')
            if ((Test-Path -LiteralPath $pendingPath -PathType Leaf) -and
                    -not ((Get-Item -LiteralPath $pendingPath).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                $launcher = Get-ShimLauncherOffPath
                if (-not $launcher) {
                    $found = Get-Command pseudolife-mcp -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
                    if ($found) { $launcher = $found.Source }
                }
                if ($launcher) {
                    $previousEncoding = $OutputEncoding
                    try {
                        $OutputEncoding = [Text.UTF8Encoding]::new($false)
                        $rawInput | & $launcher doorbell-prompt-seen 2>$null | Out-Null
                    } finally { $OutputEncoding = $previousEncoding }
                }
            }
        }
    } catch {}
    try {
        $digest = Read-TurnDigest $sessionId
        if ($digest) { Write-Context $digest }
    } catch {}
    # When this turn began, for the Stop park gate. Best effort.
    try {
        if ($sessionId -cmatch '^[A-Za-z0-9._-]{1,128}\z' -and (Test-Path -LiteralPath (Get-DigestDir) -PathType Container)) {
            $turnPath = Join-Path (Get-DigestDir) ((Get-DigestKey $sessionId) + '.turn')
            [IO.File]::WriteAllText($turnPath, "$([DateTimeOffset]::UtcNow.ToUnixTimeSeconds())`n")
        }
    } catch {}
    exit 0
}

if ($Event -eq 'CoordinationStart') {
    if ($startReason -in 'resume', 'compact', 'clear' -and $sessionId) {
    # A resumed or compacted session lost the digest it saw. The .reprint
    # flag asks the next prompt to print the current one again unless
    # something showed it since; it names the .seen marker found here.
    # .seen itself stays: the Stop hook, wait-mail and the shim's ring
    # retry read it, and without it a ring for mail already shown would
    # wake the session on later plain mail.
    try {
        $digestDir = Get-DigestDir
        if (Test-Path -LiteralPath $digestDir -PathType Container) {
            $key = Get-DigestKey $sessionId
            $seenPath = Join-Path $digestDir "$key.seen"
            [int64]$seenAt = 0
            if (Test-Path -LiteralPath $seenPath -PathType Leaf) {
                if (-not [int64]::TryParse([IO.File]::ReadAllText($seenPath).Trim(), [ref]$seenAt)) { $seenAt = 0 }
            }
            [IO.File]::WriteAllText((Join-Path $digestDir "$key.reprint"), "$seenAt`n")
        }
    } catch {}
    }
    # The board check-in comes from the daemon below, and only for a
    # credential that can use the board; a client that set
    # PSEUDOLIFE_AGENT_COORDINATION to anything but a yes asks for nothing.
    $coordinationSetting = ([string]$env:PSEUDOLIFE_AGENT_COORDINATION).Trim().ToLowerInvariant()
    if ($coordinationSetting -and $coordinationSetting -notin '1', 'true', 'yes', 'on') { exit 0 }
}

$headers = @{}
try {
    $connection = Get-PseudolifeConnection
    $managedTokenless = $connection -and -not $connection.token_file
    # A saved connection that holds an address and a login for it, which can both
    # be read, was saved as a whole: it counts before every variable that Codex
    # inherited. Anything else is for the checks below.
    $savedToken = $null
    if ($connection -and $connection.token_file -and
        ($env:PSEUDOLIFE_MCP_DAEMON_URL -or $env:PSEUDOLIFE_MCP_TOKEN_FILE)) {
        try {
            $savedToken = Get-PseudolifeToken ([string]$connection.token_file) `
                ([string]$connection.daemon_url.TrimEnd('/'))
        } catch { $savedToken = $null }
    }
    $explicitUrl = if ($managedTokenless -or $savedToken) {
        $null
    } elseif ($env:PSEUDOLIFE_MCP_DAEMON_URL) {
        $env:PSEUDOLIFE_MCP_DAEMON_URL.TrimEnd('/')
    } else { $null }
    $managedUrl = if ($connection) { [string]$connection.daemon_url.TrimEnd('/') } else { $null }
    if ($explicitUrl -and $managedUrl -and $explicitUrl -ne $managedUrl) {
        throw 'The explicit daemon URL conflicts with the managed Codex connection.'
    }
    $explicitTokenFile = if ($managedTokenless -or $savedToken) {
        $null
    } elseif ($env:PSEUDOLIFE_MCP_TOKEN_FILE) {
        [string]$env:PSEUDOLIFE_MCP_TOKEN_FILE
    } else { $null }
    if ($connection -and $explicitTokenFile -and
        (-not $explicitUrl -or $explicitUrl -ne $managedUrl)) {
        throw 'An explicit credential file requires the matching managed daemon URL.'
    }
    $daemonUrl = if ($explicitUrl) {
        $explicitUrl
    } elseif ($managedUrl) {
        $managedUrl
    } else {
        'http://127.0.0.1:8765'
    }
    $parsedUrl = $null
    if (-not [Uri]::TryCreate($daemonUrl, [UriKind]::Absolute, [ref]$parsedUrl) -or
        $parsedUrl.Scheme -notin 'http', 'https' -or -not $parsedUrl.Host -or
        $parsedUrl.UserInfo -or $parsedUrl.Query -or $parsedUrl.Fragment -or
        $parsedUrl.AbsolutePath -ne '/') {
        throw 'The configured memory daemon URL is invalid.'
    }
    $tokenFile = if ($explicitTokenFile) {
        $explicitTokenFile
    } elseif ($connection) {
        [string]$connection.token_file
    } else { $null }
    $token = if ($managedTokenless) {
        ''
    } elseif ($savedToken) {
        $savedToken
    } else { Get-PseudolifeToken $tokenFile $daemonUrl }
    if ($token) { $headers.Authorization = "Bearer $token" }
    if ($Event -in 'Stop', 'SubagentStop') {
        # The park gate's one request; no answer, or anything but "block"
        # on its first line, is allow. Two seconds, inside the hook budget.
        $response = Invoke-WebRequest -Uri "$daemonUrl/api/hook/park-gate?$gateQuery" -Headers $headers -TimeoutSec 2 -MaximumRedirection 0
        $text = if ($response.Content -is [byte[]]) { [Text.Encoding]::UTF8.GetString($response.Content) } else { [string]$response.Content }
        $lines = $text -split "`r?`n"
        if ($lines[0] -ceq 'block') {
            $reason = (($lines | Select-Object -Skip 1) -join "`n").TrimEnd("`n")
            if (-not $reason) {
                $reason = 'Before ending: update your board status with why you stopped and what you need (memory_agents update park_reason=... park_needs=... park_clear_by=... park_resume=...). Use done only when no follow-up is expected; urgent mail from the maintainer, the maintainer''s conductor for the project or your named clearer still rings it. Waiting on a merge click or a review that may still bring fixes? Park needs_approval with park_clear_by set to the reviewer''s agent id or maintainer, or waiting_peer. A park records intent; automatic wake requires a live listener. Check the sender''s wake receipt; no_path means mail is queued for receive on a later turn. Claude Code''s Stop hook keeps listening while this session stays open, and a Codex thread needs its doorbell active; without either, record that you are reachable on your next turn.'
            }
            [ordered]@{ decision = 'block'; reason = $reason } |
                ConvertTo-Json -Compress -EscapeHandling EscapeNonAscii
            # The same "gate" ledger line stop-wake.sh appends for a block,
            # on every client (the length in UTF-8 bytes plus the newline,
            # not UTF-16 units); best effort, like Read-TurnDigest's.
            try {
                $stamp = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
                $bytes = [Text.Encoding]::UTF8.GetByteCount($reason) + 1
                [IO.File]::AppendAllText((Join-Path $digestDir 'ledger.log'),
                    "$stamp`tgate`t$($key.Substring(0, 8))`t0`t$bytes`tblock`n")
            } catch {}
        }
        exit 0
    }
    if ($Event -eq 'CoordinationStart') {
        # The daemon serves the check-in, or an empty body when this bearer
        # cannot use the board. One request, no retry: at most two seconds
        # inside the five-second hook budget; no answer adds nothing.
        $agentId = Get-SessionAgent $sessionId
        $startQuery = if ($agentId) { "?agent=$agentId" } else { '' }
        $response = Invoke-WebRequest -Uri "$daemonUrl/api/hook/coordination-start$startQuery" -Headers $headers -TimeoutSec 2 -MaximumRedirection 0
        $text = if ($response.Content -is [byte[]]) { [Text.Encoding]::UTF8.GetString($response.Content) } else { [string]$response.Content }
        if ($text.Trim()) { Write-Context $text.TrimEnd() }
        exit 0
    }
    if ($Event -eq 'UserPromptSubmit') {
        # One request per turn, printing only when memory changed since this
        # session's last note. The cursor is saved only after printing, so a
        # failed or timed-out request asks for the same window next turn.
        # Silent on every failure (the catch below prints nothing for it).
        $mark = Join-Path (Get-DigestDir) ((Get-DigestKey $sessionId) + '.mark')
        $since = ''
        if ((Test-Path -LiteralPath $mark -PathType Leaf) -and
            -not ((Get-Item -LiteralPath $mark -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            $since = ([IO.File]::ReadAllText($mark)).Trim()
        }
        $query = '?session_id=' + [Uri]::EscapeDataString($sessionId)
        if ($since -cmatch '^[0-9.]{1,22}\z') { $query += '&since=' + $since }
        $agentId = Get-SessionAgent $sessionId
        if ($agentId) { $query += '&agent=' + $agentId }
        # The two hooks with the tightest budgets skip their request when no
        # daemon listens at a loopback URL, and end as they would have after
        # a refused request: silently. The probe is given the request's own
        # URL, so a proxy decision (a PAC script may look at the path) is the
        # request's. The session-start hooks, SubagentStop and Stop keep
        # their request, which may still reach a daemon the shim is starting
        # at that moment, inside budgets the refusal fits (#2333).
        $promptUri = "$daemonUrl/api/hook/memory-changes$query"
        if (Test-LoopbackRefused $promptUri) { exit 0 }
        $response = Invoke-WebRequest -Uri $promptUri -Headers $headers -TimeoutSec 2 -MaximumRedirection 0
        $text = if ($response.Content -is [byte[]]) { [Text.Encoding]::UTF8.GetString($response.Content) } else { [string]$response.Content }
        $lines = $text -split "`n", 2
        $token = $lines[0].TrimEnd("`r")
        if ($token -cnotmatch '^[0-9.]{1,22}\z') { exit 0 }
        $note = if ($lines.Count -gt 1) { $lines[1].TrimEnd("`r", "`n") } else { '' }
        $markDir = Split-Path -Parent $mark
        if (-not (Test-Path -LiteralPath $markDir -PathType Container)) {
            New-Item -ItemType Directory -Path $markDir -Force | Out-Null
        }
        if (-not (Test-Path -LiteralPath $mark -PathType Leaf)) {
            # A session's first note: marks of sessions gone a month go too.
            $cutoff = (Get-Date).AddDays(-30)
            Get-ChildItem -LiteralPath $markDir -Filter '*.mark' -File -ErrorAction SilentlyContinue |
                Where-Object LastWriteTime -lt $cutoff | Remove-Item -Force -ErrorAction SilentlyContinue
        } elseif ((Get-Item -LiteralPath $mark -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            exit 0
        }
        # Open the cursor for writing before printing: one that cannot be
        # saved (read-only, refused) would repeat the same note every turn,
        # so any refusal throws into the silent catch first.
        $stream = [IO.File]::Open($mark, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::Write)
        try {
            if ($note) { Write-Context $note }
            $bytes = [Text.Encoding]::ASCII.GetBytes("$token`n")
            $stream.SetLength(0)
            $stream.Write($bytes, 0, $bytes.Length)
        } finally { $stream.Dispose() }
        exit 0
    }
    $payload = $rawInput | ConvertFrom-Json
    $sid = [string]$payload.session_id
    if ($Event -eq 'MemoryPolicy') {
        # The separate memory-policy hook: the full block when the daemon's
        # memory_policy variant is full_separate_hook, else an empty body and
        # no context. Silent on failure; SessionStart reports a down daemon.
        # The source lets the daemon skip the block on a resume or compaction.
        $query = if ($sid) {
            '?session_id=' + [Uri]::EscapeDataString($sid) + '&source=' + [Uri]::EscapeDataString($startReason)
        } else { '' }
        $response = Invoke-WebRequest -Uri "$daemonUrl/api/hook/memory-policy$query" -Headers $headers -TimeoutSec 5 -MaximumRedirection 0
        $text = if ($response.Content -is [byte[]]) { [Text.Encoding]::UTF8.GetString($response.Content) } else { [string]$response.Content }
        if ($text) { Write-Context $text }
    } elseif ($Event -eq 'SessionStart') {
        $pairs = @()
        if ($sid) {
            $pairs += 'session_id=' + [Uri]::EscapeDataString($sid)
            # The resolved reason: `source`, else `session_start_reason`.
            $pairs += 'source=' + [Uri]::EscapeDataString($startReason)
        }
        $pluginVersion = Get-PluginVersion
        if ($pluginVersion) { $pairs += 'plugin_version=' + [Uri]::EscapeDataString($pluginVersion) }
        $hooksDigest = Get-PluginHooksDigest
        if ($hooksDigest -match '^[0-9a-f]{64}$') { $pairs += 'plugin_hooks_digest=' + $hooksDigest }
        # The shim launcher, when PATH does not find it (as in session-start.sh):
        # the served update notices then name it by its path.
        $launcher = Get-ShimLauncherOffPath
        if ($launcher) { $pairs += 'launcher=' + [Uri]::EscapeDataString($launcher) }
        $project = Get-SessionProjectName
        if ($project) { $pairs += 'project=' + [Uri]::EscapeDataString($project) }
        $query = if ($pairs.Count) { '?' + ($pairs -join '&') } else { '' }
        # Match session-start.sh's maintenance-stall retry: at most 5+1+5
        # seconds of request/delay budget, within the 15-second hook budget.
        # Registration is idempotent per session_id. Do not retry auth errors.
        for ($attempt = 0; $attempt -lt 2; $attempt++) {
            try {
                $response = Invoke-WebRequest -Uri "$daemonUrl/api/hook/session-start$query" -Headers $headers -TimeoutSec 5 -MaximumRedirection 0
                break
            } catch {
                $status = if ($_.Exception.Response) { [int]$_.Exception.Response.StatusCode } else { 0 }
                if (($attempt -eq 1) -or ($status -ne 0 -and $status -notin 408, 429, 500, 502, 503, 504)) { throw }
                Start-Sleep -Seconds 1
            }
        }
        $text = if ($response.Content -is [byte[]]) { [Text.Encoding]::UTF8.GetString($response.Content) } else { [string]$response.Content }
        Write-Context $text
    } elseif ($sid) {
        # Codex caps SessionEnd at three seconds. No retry; idle reaping is
        # the backstop if this two-second request misses a busy daemon.
        $body = @{session_id = $sid} | ConvertTo-Json -Compress
        # Skipped when no daemon listens at a loopback URL, as the prompt's.
        $endUri = "$daemonUrl/api/hook/session-end"
        if (Test-LoopbackRefused $endUri) { exit 0 }
        Invoke-RestMethod -Uri $endUri -Method Post -Headers $headers -ContentType 'application/json' -Body $body -TimeoutSec 2 -MaximumRedirection 0 | Out-Null
    }
} catch {
    if ($Event -eq 'SessionStart') {
        Write-Context 'Pseudolife-MCP: session briefing unavailable. Try memory_search once before treating memory as offline; check the daemon health and MCP registration if it fails.'
    }
}
exit 0
