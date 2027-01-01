param([string]$Source, [string]$Root, [ValidateSet('PasswordRollback','LegacyMigration','LegacyJuly','LegacyDetached','DelayedStop','DelayedRemoval','DeleteRetry','DeleteFailure','StopTimeout','RemovalTimeout','ProcessExitRace','ProcessStopFailure','ProcessIdentityChanged','QueryInitialRetry','QueryRollbackRetry','QueryRemovalRetry','QueryFailure','QueryAccessDenied','QueryNamedAbsent','DisabledReinstall','QueryStopFailure','QueryRemovalFailure','ForeignRemoval','ForeignLegacy','ForeignSibling','ForeignUninstallLegacy','ForeignNativeArguments','CustomLauncherRemoval','ForeignEncodedArguments','ForeignNativeBasename','DetachedClaude','DetachedCodex','DetachedCodexCli','LateLauncherChild','ProcessExitWait','ProcessExitTimeout','ProcessQueryFailure','ProcessPidReused','ProcessPinnedExitRace','ProcessHandleIdentityChanged','ProcessHandleFailure','ProcessStartTimeFailure','InitialForeignTask','DeleteReplacedTask','TaskQueryFailure','StopQueryFailure','RemovalQueryFailure','RollbackQueryFailure','TaskAbsent','HistoricalTailBoundaries','LateOldRuntimeRecorded','LateLegacyUnseen','LateLegacyKnown','LateLegacyUnseenNoLauncher','CimSnapshotFailure','CimParentFailure','ReplacementDuringStop','LateCurrentRuntimeRecorded','ReplacementBeforeRegister','TaskAppearedBeforeRegister','InstallUnverifiedPreflight','InstallUnverifiedLate','TaskRemovedBeforeRegister','RemoveUnverifiedPreflight','SiblingUnverifiedPreflight','TaskRemovedDuringHealth','LockedReplace','LockedLegacy','LockedUnchanged','LockedRemove','LockedFollows','LockedFollowsFails','LockedFollowsAfterUpdate','LockedOtherUser','OrphanedShim','LockedFollowsReplaced','LockedTriggerOther','OrphanedPythonShim','OrphanedShimFails','RestartOlderRuntime','RestartCurrent','RestartNotRunning','RestartForeignTask','RestartExtraArguments','RestartNoAnswer','RestartPortHeld','RestartLocked','RestartLockedSameUser','RestartLockedUnresolved','RestartHandStarted','RestartBesideHandStarted','RestartDisabled','RestartCheck','RestartLateChild','RestartRootsUnreadable','RestartReusedParent','RestartRunningNoInstance','RestartRootNotAction','RestartInstanceChanged','RestartStopIgnored','RestartOrphanAnswer','RestartExitedReused','RestartWrapperReused','RestartWrapperUnreadable','RestartKillFails','RemoveAlone')][string]$Case)
$ErrorActionPreference = 'Stop'
# Every scheduler/process operation is mocked; these cases need no credentials,
# real registrations, listeners or process termination.
$directory = Join-Path $Root $Case
$null = New-Item -ItemType Directory -Path $directory -Force
$settings = Join-Path $directory 'settings.env'
$global:r6settings = $settings
[IO.File]::WriteAllText($settings, 'before')
$writer = Join-Path $directory 'writer.ps1'
[IO.File]::WriteAllText($writer, "[IO.File]::WriteAllText('$($settings.Replace("'", "''"))', 'after'); `$global:LASTEXITCODE=0")
$global:r6fixtureTask = $null
$global:r6legacyTask = $null
$global:r6siblingTask = $null
$global:r6listening = $false
$global:r6stoppedLegacy = $false
$global:r6restartedLegacy = $false
$global:r6warningText = ''
$global:r6clock = [datetime]'2026-01-01'
$global:r6stopPending = 0
$global:r6removePending = 0
$global:r6stopWaits = 0
$global:r6removeWaits = 0
$global:r6deleteAttempts = 0
$global:r6registered = $false
$global:r6rollbackStarted = $false
$global:r6stoppedPids = @()
$global:r6oldProcess = $null
$global:r6newProcess = $null
$global:r6queryFaults = 0
$global:r6startupFailed = $false
$global:r6enabled = $false
$global:r6disposed = 0
$global:r6handlePinned = $false
$global:r6stopInvoked = $false
$global:r6foreignInjected = $false
$global:r6originalRestarted = $false
$global:r6unverifiedProcess = $null
$global:r6siblingProcess = $null
$global:r6siblingStopped = $false
$global:r6healthRemoved = $false
$global:r6starts = 0
$global:r6stopsAfterReplace = 0
function New-FixtureProcess($identity) {
    $process = [PSCustomObject]@{ StartTime=$identity.CreationDate; HasExited=$false; FixtureId=$identity.ProcessId }
    $process | Add-Member ScriptMethod get_Handle {
        if ($Case -eq 'ProcessHandleFailure') { throw [UnauthorizedAccessException]::new('fixture handle access denied') }
        $global:r6handlePinned=$true
        return [IntPtr]123
    }
    $process | Add-Member ScriptMethod get_StartTime {
        if (-not $global:r6handlePinned) { throw 'identity read before pinning the process handle' }
        if ($Case -eq 'ProcessStartTimeFailure') { throw [UnauthorizedAccessException]::new('fixture start time access denied') }
        if ($Case -eq 'ProcessPinnedExitRace') {
            $global:r6currentProcess=$global:r6currentProcess.PSObject.Copy()
            $global:r6currentProcess.CreationDate=$global:r6currentProcess.CreationDate.AddSeconds(1)
        }
        return $this.StartTime
    }
    $process | Add-Member ScriptMethod get_HasExited { return $this.HasExited }
    $process | Add-Member ScriptMethod get_ExitTime { return $global:r6clock }
    $process | Add-Member ScriptMethod Kill {
        if (-not $global:r6handlePinned) { throw 'process handle was not pinned before termination' }
        if ($Case -eq 'RestartKillFails' -and $this.FixtureId -eq 4343) { throw [UnauthorizedAccessException]::new('fixture stop access denied') }
        $global:r6stoppedPids += $this.FixtureId
        if ($Case -eq 'ProcessStopFailure') { throw [UnauthorizedAccessException]::new('fixture stop access denied') }
        $global:r6listening=$false
        foreach ($variable in @('r6oldProcess','r6newProcess','r6legacyProcess','r6lateLauncher','r6lateRuntime','r6siblingProcess')) {
            $identity = Get-Variable -Name $variable -Scope Global -ValueOnly -ErrorAction SilentlyContinue
            if ($identity -and $identity.ProcessId -eq $this.FixtureId) { Set-Variable -Name $variable -Scope Global -Value $null }
        }
        if ($Case -eq 'ProcessExitRace') { $this.HasExited=$true; throw [InvalidOperationException]::new('fixture process already exited') }
    }
    $process | Add-Member ScriptMethod WaitForExit {
        param($timeout)
        if ($timeout -ne 15000) { throw 'process exit wait changed its deadline' }
        $global:r6exitWaited=$true
        return $Case -ne 'ProcessExitTimeout'
    }
    $process | Add-Member ScriptMethod Dispose { $global:r6disposed++ }
    return $process
}
# Task ownership is read through the Schedule.Service COM object and this
# token's elevation; both are faked so no case reads a real task. A task in
# $global:r6owners has that owner (SDDL); any other name is absent.
$global:r6owners = @{}
$global:r6hostText = ''
function New-FixtureScheduler {
    $folder = [PSCustomObject]@{}
    $folder | Add-Member ScriptMethod GetTask {
        param($taskName)
        $sddl = $global:r6owners[$taskName]
        if (-not $sddl) { throw [Runtime.InteropServices.COMException]::new('fixture task absent', -2147024894) }
        $task = [PSCustomObject]@{ Sddl=$sddl }
        $task | Add-Member ScriptMethod GetSecurityDescriptor { param($information) if ($information -ne 1) { throw 'owner information only' }; $this.Sddl }
        $task
    }
    $service = [PSCustomObject]@{ Folder=$folder }
    $service | Add-Member ScriptMethod Connect { }
    $service | Add-Member ScriptMethod GetFolder { param($path) if ($path -ne '\') { throw 'root folder only' }; $this.Folder }
    $service
}
function New-Object {
    param([string]$TypeName, [object[]]$ArgumentList, [string]$ComObject)
    if ($ComObject) {
        if ($ComObject -ne 'Schedule.Service') { throw "unexpected COM object $ComObject" }
        return New-FixtureScheduler
    }
    if ($TypeName -eq 'Security.Principal.WindowsPrincipal') {
        # An unelevated shell: the case under test is a limited token.
        $principal = [PSCustomObject]@{}
        $principal | Add-Member ScriptMethod IsInRole { param($role) $false }
        return $principal
    }
    if ($ArgumentList) { Microsoft.PowerShell.Utility\New-Object -TypeName $TypeName -ArgumentList $ArgumentList }
    else { Microsoft.PowerShell.Utility\New-Object -TypeName $TypeName }
}
function Write-Host { param($Object) $global:r6hostText += "$Object`n" }
# Any unexpected old implementation call is also mocked, including PID-based
# termination after the fixture has replaced the captured process.
function Stop-Process { param($Id,[switch]$PassThru) $global:r6stoppedPids += $Id; $global:r6listening=$false; if ($PassThru) { New-FixtureProcess ([PSCustomObject]@{ProcessId=$Id;CreationDate=[datetime]'2026-01-01'}) } }
if ($Case -in @('LateLauncherChild','LateOldRuntimeRecorded','LateLegacyUnseen','LateLegacyKnown','LateLegacyUnseenNoLauncher','LateCurrentRuntimeRecorded')) {
    # The waiting launcher can create its runtime after the first process
    # snapshot, immediately before the scheduler stops its outer wrapper.
    $native = Join-Path $directory 'launcher.exe'
    $ownerExe = Join-Path $directory 'runtime.exe'
    $oldRuntime = if ($Case -in @('LateLauncherChild','LateLegacyKnown')) { $ownerExe } else { Join-Path $directory 'old-version-runtime.exe' }
    $kind = 'codex'
    $arguments = '"extractor-shim" "codex" "--env-file" "' + $settings + '"'
    $ast = [Management.Automation.Language.Parser]::ParseFile($Source, [ref]$null, [ref]$null)
    foreach ($functionName in @('Test-SamePath','Test-NativeInvocation','Get-NativeTaskCode','ConvertTo-QuotedLiteralBody','ConvertFrom-QuotedLiteralBody','Get-RegisteredInvocation','Assert-ShimRegistration','Get-OwnedTaskProcesses','Stop-CapturedProcess','Read-RootScheduledTask','Get-TaskRegistration','Get-TaskOwnership','Wait-TaskStopped','Remove-OwnedTask')) {
        $definition = $ast.Find({ param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $functionName }, $true)
        if ($definition) { Invoke-Expression $definition.Extent.Text }
    }
    $code = Get-NativeTaskCode $native $arguments
    if ($Case -in @('LateOldRuntimeRecorded','LateLauncherChild','LateCurrentRuntimeRecorded')) { $code = "`$runtimeExe = '$($oldRuntime.Replace("'", "''"))'`n" + $code }
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))
    if ($Case -eq 'LateOldRuntimeRecorded') {
        $foreignCode = $code + "`nWrite-Output 'unrelated action'"
        $foreignEncoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($foreignCode))
        $foreignTask = [PSCustomObject]@{Actions=@([PSCustomObject]@{Execute='powershell.exe';Arguments="-EncodedCommand $foreignEncoded"})}
        if (@(Get-RegisteredInvocation $foreignTask).Count) { throw 'runtime metadata allowed unrelated encoded code to grant ownership' }
    }
    $global:r6fixtureTask = [PSCustomObject]@{TaskName='fixture-late';State='Running';Actions=@([PSCustomObject]@{Execute='powershell.exe';Arguments="-EncodedCommand $encoded"})}
    $global:r6lateLauncher = [PSCustomObject]@{ProcessId=4242;ParentProcessId=1;CreationDate=[datetime]'2026-01-01';ExecutablePath=$native;CommandLine=('"' + $native + '" ' + $arguments)}
    if ($Case -eq 'LateLegacyUnseenNoLauncher') { $global:r6lateLauncher=$null }
    $global:r6lateRuntime = $null
    $global:r6foreignRuntime = [PSCustomObject]@{ProcessId=4444;ParentProcessId=1;CreationDate=[datetime]'2026-01-01';ExecutablePath=$oldRuntime;CommandLine=('"' + $oldRuntime + '" ' + $arguments.Replace($settings, $settings + '.other'))}
    $global:r6foreignProvider = [PSCustomObject]@{ProcessId=4446;ParentProcessId=1;CreationDate=[datetime]'2026-01-01';ExecutablePath=$oldRuntime;CommandLine=('"' + $oldRuntime + '" ' + $arguments.Replace('"codex"', '"claude"'))}
    $global:r6foreignImage = [PSCustomObject]@{ProcessId=4445;ParentProcessId=1;CreationDate=[datetime]'2026-01-01';ExecutablePath=($ownerExe + '.other');CommandLine=('"' + $ownerExe + '.other" ' + $arguments)}
    # Metadata-free late-child cases introduce ambiguity at Stop-ScheduledTask,
    # not in the first snapshot (the full-path preflight cases cover that).
    if ($Case -in @('LateLegacyKnown','LateLegacyUnseen','LateLegacyUnseenNoLauncher')) { $global:r6foreignImage=$null }
    function Get-CimInstance {
        param($ClassName,$Filter)
        $all=@($global:r6lateLauncher,$global:r6lateRuntime,$global:r6foreignRuntime,$global:r6foreignImage,$global:r6foreignProvider) | Where-Object { $_ }
        if ($Filter -match 'ProcessId = (\d+)') { $all | Where-Object ProcessId -eq ([int]$Matches[1]) }
        else { $all }
    }
    function Get-ScheduledTask { $global:r6fixtureTask }
    function Stop-ScheduledTask {
        $global:r6lateRuntime=[PSCustomObject]@{ProcessId=4343;ParentProcessId=4242;CreationDate=[datetime]'2026-01-01T00:00:01';ExecutablePath=$(if ($Case -eq 'LateCurrentRuntimeRecorded') { $ownerExe } else { $oldRuntime });CommandLine=('"' + $(if ($Case -eq 'LateCurrentRuntimeRecorded') { $ownerExe } else { $oldRuntime }) + '" ' + $arguments)}
        $global:r6fixtureTask.State='Ready'
    }
    function Get-Process {
        [CmdletBinding()] param($Id)
        $identity = @($global:r6lateLauncher,$global:r6lateRuntime) | Where-Object { $_ -and $_.ProcessId -eq $Id }
        if (-not $identity) { throw 'foreign process handle requested' }
        New-FixtureProcess $identity
    }
    function Unregister-ScheduledTask { param($TaskName,$TaskPath,[switch]$Confirm) $global:r6fixtureTask=$null }
    function Start-Sleep { }
    $caught=''
    try { Remove-OwnedTask 'fixture-late' } catch { $caught=$_.Exception.Message }
    if ($Case -in @('LateLegacyUnseen','LateLegacyUnseenNoLauncher')) {
        $expectedStopped = if ($Case -eq 'LateLegacyUnseen') { '4242' } else { '' }
        if (-not $global:r6lateRuntime -or ($global:r6stoppedPids -join ',') -ne $expectedStopped) { throw 'unseen metadata-free runtime was guessed or killed' }
        if (-not $global:r6fixtureTask -or $caught -notlike '*unverified runtime*' -or $caught -notlike '*Get-CimInstance*' -or $caught -notlike '*retry*') { throw "unseen metadata-free runtime lost its registration or actionable refusal: $caught" }
        Write-Output "$Case passed without real scheduler operations"
        return
    }
    if ($caught) { throw $caught }
    if ($global:r6lateRuntime -or $global:r6lateLauncher -or $global:r6fixtureTask) { throw 'late launcher child survived successful task removal' }
    if (($global:r6stoppedPids | Sort-Object) -join ',' -ne '4242,4343') { throw 'removal did not stop precisely the launcher and its late runtime' }
    Write-Output "$Case passed without real scheduler operations"
    return
}
if ($Case -like 'Restart*') {
    # The update's restart of a running native shim. Only the processes Task
    # Scheduler records as the task's running instance (the PowerShell
    # wrapper, listed only with TASK_ENUM_HIDDEN since the task is hidden)
    # and the processes they started are the task's: the wrapper is stopped
    # through the task and confirmed gone, its launcher and runtime by PID,
    # the task is started again, and nothing is registered or written. A
    # shim with the same settings outside that tree (started by hand, or
    # orphaned when the task was stopped) is reported and never touched.
    $native = Join-Path $directory 'launcher.exe'
    $expected = Join-Path $directory 'runtime-new.exe'
    $ownerExe = $expected
    $oldRuntime = Join-Path $directory 'runtime-old.exe'
    $wrapper = 'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe'
    $kind = 'codex'
    $port = 12345
    $urlHost = '127.0.0.1'
    $name = 'fixture-restart'
    $c = [PSCustomObject]@{ Expected=$expected; EnvFile=$settings; Timeout=2 }
    $arguments = '"extractor-shim" "codex" "--env-file" "' + $settings + '"'
    $otherArguments = $arguments.Replace($settings, $settings + '.other')
    # Every recorded stop happens a minute after the fixture processes started.
    $global:r6clock = [datetime]'2026-01-01T00:01:00'
    $ast = [Management.Automation.Language.Parser]::ParseFile($Source, [ref]$null, [ref]$null)
    foreach ($functionName in @('Test-SamePath','Test-NativeInvocation','Get-NativeTaskCode','ConvertTo-QuotedLiteralBody','ConvertFrom-QuotedLiteralBody','Get-RegisteredInvocation','Stop-CapturedProcess','Read-RootScheduledTask','Get-TaskRegistration','Get-TaskOwnership','Wait-TaskStopped','Get-RestartedAnswer','Get-TaskInstanceRoots','Select-InstanceRoots','Test-ReplacedWrapper','Get-NativeWrapper','Get-InstanceTree','Get-LateChildren','Restart-RegisteredShim')) {
        $definition = $ast.Find({ param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $functionName }, $true)
        if (-not $definition) { throw "autostart.ps1 lost function $functionName" }
        Invoke-Expression $definition.Extent.Text
    }
    $taskArguments = if ($Case -eq 'RestartForeignTask') { $otherArguments } else { $arguments }
    $code = "`$runtimeExe = '$($oldRuntime.Replace("'", "''"))'`n" + (Get-NativeTaskCode $native $taskArguments)
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))
    $wrapperArguments = "-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand $encoded"
    # Arguments the installer never writes (here a second script source) make
    # the task not this registration's, whatever its encoded command says.
    if ($Case -eq 'RestartExtraArguments') { $wrapperArguments = "-NoProfile -NonInteractive -WindowStyle Hidden -File C:\fixture\other.ps1 -EncodedCommand $encoded" }
    $global:r6fixtureTask = [PSCustomObject]@{TaskName=$name;State='Running';Actions=@([PSCustomObject]@{Execute=$wrapper;Arguments=$wrapperArguments});Principal=[PSCustomObject]@{UserId='fixture-user';LogonType='Interactive'};Settings=[PSCustomObject]@{Enabled=($Case -ne 'RestartDisabled')}}
    function New-ShimProcess([int]$id, [int]$parent, [datetime]$created, [string]$image, [string]$commandArguments = $arguments) {
        [PSCustomObject]@{ProcessId=$id;ParentProcessId=$parent;CreationDate=$created;ExecutablePath=$image;CommandLine=('"' + $image + '" ' + $commandArguments)}
    }
    function New-WrapperProcess([int]$id, [datetime]$created, [string]$commandLine = ('powershell.exe ' + $wrapperArguments)) {
        [PSCustomObject]@{ProcessId=$id;ParentProcessId=1;CreationDate=$created;ExecutablePath=$wrapper;CommandLine=$commandLine}
    }
    $runningImage = if ($Case -eq 'RestartCurrent') { $expected } else { $oldRuntime }
    # The task's instance: wrapper 4141 (Task Scheduler's EnginePID), its
    # launcher 4242 and the runtime child 4343 that listens.
    $wrapperLine = if ($Case -eq 'RestartRootNotAction') { 'powershell.exe -NoProfile -File C:\fixture\other.ps1' } else { 'powershell.exe ' + $wrapperArguments }
    $instance = @(
        (New-WrapperProcess 4141 '2026-01-01' $wrapperLine),
        (New-ShimProcess 4242 4141 '2026-01-01T00:00:01' $native),
        (New-ShimProcess 4343 4242 '2026-01-01T00:00:02' $runningImage)
    )
    # A provider call in flight under the runtime at the first snapshot.
    if ($Case -eq 'RestartExitedReused') { $instance += New-ShimProcess 4545 4343 '2026-01-01T00:00:05' 'C:\fixture\codex.exe' 'exec' }
    # Another account's or checkout's shim of the same provider is never touched.
    $foreign = New-ShimProcess 4444 1 '2026-01-01' $oldRuntime $otherArguments
    # A same-settings shim no task instance started: by hand, or orphaned.
    # Its runtime child 4747 is the one that listens.
    $handStarted = @((New-ShimProcess 4646 1 '2025-12-31' $native), (New-ShimProcess 4747 4646 '2025-12-31T00:00:01' $oldRuntime))
    $global:r6rootPid = 4141
    $global:r6listener = 4343
    $global:r6rootQueries = 0
    switch ($Case) {
        { $_ -in @('RestartNotRunning', 'RestartHandStarted') } {
            $global:r6fixtureTask.State = 'Ready'
            $global:r6rootPid = $null
            $global:r6listener = if ($Case -eq 'RestartHandStarted') { 4747 } else { $null }
            $instance = @()
        }
        'RestartRunningNoInstance' {
            # Running, but Task Scheduler lists no instance (a hidden task
            # queried without TASK_ENUM_HIDDEN looks exactly like this).
            $global:r6rootPid = $null
            $instance = @()
            $handStarted = @()
        }
        'RestartBesideHandStarted' {
            # The task runs the current runtime; an older hand-started shim
            # with the same settings is not the task's to stop.
            $global:r6rootPid = 5151
            $instance = @(
                (New-WrapperProcess 5151 '2026-01-02'),
                (New-ShimProcess 5252 5151 '2026-01-02T00:00:01' $native),
                (New-ShimProcess 5353 5252 '2026-01-02T00:00:02' $expected)
            )
            $global:r6listener = 5353
        }
    }
    $global:r6processes = @($instance) + @($foreign)
    if ($Case -in @('RestartHandStarted', 'RestartBesideHandStarted', 'RestartRunningNoInstance')) { $global:r6processes += $handStarted }
    # A process older than the wrapper whose recorded parent PID is the
    # wrapper's (the PID was reused) is no child of it.
    $global:r6processes += New-ShimProcess 4848 4141 '2025-06-01' $oldRuntime $otherArguments
    $global:r6taskStops = 0
    function Get-ScheduledTask {
        [CmdletBinding()] param($TaskName,$TaskPath)
        # Once the runtime 4343 is stopped its PID is reused at once by an
        # unrelated process, which starts a child of its own.
        if ($Case -eq 'RestartReusedParent' -and 4343 -in $global:r6stoppedPids -and -not $global:r6reused) {
            $global:r6reused = $true
            $global:r6processes += [PSCustomObject]@{ProcessId=4343;ParentProcessId=1;CreationDate=[datetime]'2026-01-01T00:05:00';ExecutablePath='C:\fixture\other.exe';CommandLine='other.exe';Reused=$true}
            $global:r6processes += New-ShimProcess 4949 4343 '2026-01-01T00:06:00' 'C:\fixture\child.exe' 'work'
        }
        $global:r6fixtureTask
    }
    # Task Scheduler's own record of running instances. A hidden task's
    # instance is listed only with TASK_ENUM_HIDDEN (1).
    function New-Object {
        param([string]$TypeName, [string]$ComObject, [object[]]$ArgumentList)
        if (-not $ComObject) {
            if ($ArgumentList) { return Microsoft.PowerShell.Utility\New-Object -TypeName $TypeName -ArgumentList $ArgumentList }
            return Microsoft.PowerShell.Utility\New-Object -TypeName $TypeName
        }
        if ($ComObject -ne 'Schedule.Service') { throw "unexpected COM object $ComObject" }
        $service = [PSCustomObject]@{}
        $service | Add-Member ScriptMethod Connect { if ($Case -eq 'RestartRootsUnreadable') { throw 'fixture access denied' } }
        $service | Add-Member ScriptMethod GetRunningTasks {
            param($flags)
            $global:r6rootQueries++
            if (-not ($flags -band 1)) { return }
            $root = $global:r6rootPid
            # Another update replaced the instance between examination and stop.
            if ($Case -eq 'RestartInstanceChanged' -and $global:r6rootQueries -ge 2) { $root = 4142 }
            if ($global:r6fixtureTask.State -eq 'Running' -and $root -and $root -notin $global:r6stoppedPids) {
                @([PSCustomObject]@{Path='\other-task';EnginePID=7777}, [PSCustomObject]@{Path='\' + $name;EnginePID=$root})
            }
        }
        $service
    }
    function Get-CimInstance {
        [CmdletBinding()] param($ClassName,$Filter)
        # A transient WMI failure while the wrapper's exit is awaited.
        if ($global:r6cimFails -and $Filter -eq 'ProcessId = 4141') { Write-Error 'fixture WMI failure'; return }
        $all = @($global:r6processes | Where-Object { $_.Reused -or $_.ProcessId -notin $global:r6stoppedPids })
        if ($Filter -match 'ProcessId = (\d+)') { $all | Where-Object ProcessId -eq ([int]$Matches[1]) } else { $all }
    }
    function Get-Process {
        [CmdletBinding()] param($Id)
        $identity = $global:r6processes | Where-Object { $_.ProcessId -eq $Id -and ($_.Reused -or $_.ProcessId -notin $global:r6stoppedPids) } | Select-Object -Last 1
        if (-not $identity) { throw 'unexpected process handle lookup' }
        New-FixtureProcess $identity
    }
    function Stop-ScheduledTask {
        param($TaskName,$TaskPath)
        if ($TaskName -ne $name -or $TaskPath -ne '\') { throw "stopped another task: $TaskPath$TaskName" }
        $global:r6taskStops++
        # A stop this shell may not make: the cmdlet's error is suppressed
        # and the wrapper keeps running.
        if ($Case -eq 'RestartStopIgnored') { return }
        # Ending the task ends only its wrapper; the launcher and runtime
        # are orphaned (#2004) unless stopped by PID.
        $global:r6stoppedPids += $global:r6rootPid
        $global:r6fixtureTask.State = 'Ready'
        # A request in flight starts a provider CLI under the runtime after
        # the first snapshot; it is a child of a recorded process.
        if ($Case -eq 'RestartLateChild') { $global:r6processes += New-ShimProcess 4545 4343 '2026-01-01T00:00:05' 'C:\fixture\codex.exe' 'exec' }
        # The provider call ends on its own while the wrapper is awaited, and
        # an unrelated process takes its PID and starts a child, all before
        # this restart reaches it: nothing ties that child to the task.
        if ($Case -eq 'RestartExitedReused') {
            $global:r6processes = @($global:r6processes | Where-Object { $_.ProcessId -ne 4545 })
            $global:r6processes += [PSCustomObject]@{ProcessId=4545;ParentProcessId=1;CreationDate=[datetime]'2026-01-01T00:00:30';ExecutablePath='C:\fixture\other.exe';CommandLine='other.exe';Reused=$true}
            $global:r6processes += New-ShimProcess 7070 4545 '2026-01-01T00:00:40' 'C:\fixture\child.exe' 'work'
        }
        # The wrapper's PID is reused at once by an unrelated process that
        # starts a child before the exit is noticed.
        if ($Case -eq 'RestartWrapperReused') {
            $global:r6processes += [PSCustomObject]@{ProcessId=4141;ParentProcessId=1;CreationDate=[datetime]'2026-01-01T00:00:50';ExecutablePath='C:\fixture\other.exe';CommandLine='other.exe';Reused=$true}
            $global:r6processes += New-ShimProcess 7171 4141 '2026-01-01T00:00:55' 'C:\fixture\child.exe' 'work'
        }
        if ($Case -eq 'RestartWrapperUnreadable') { $global:r6cimFails = $true }
    }
    function Start-ScheduledTask {
        param($TaskName,$TaskPath)
        if ($TaskName -ne $name -or $TaskPath -ne '\') { throw "started another task: $TaskPath$TaskName" }
        $global:r6starts++
        $global:r6fixtureTask.State = 'Running'
        $global:r6rootPid = 5151
        $global:r6processes += New-WrapperProcess 5151 '2026-01-02'
        $global:r6processes += New-ShimProcess 5252 5151 '2026-01-02T00:00:01' $native
        $global:r6processes += New-ShimProcess 5353 5252 '2026-01-02T00:00:02' $expected
        $global:r6listener = 5353
        if ($Case -eq 'RestartOrphanAnswer') {
            # A shim on the new runtime that another restart orphaned holds
            # the port; it answers, but it is not this task's instance.
            $global:r6processes += New-ShimProcess 6363 1 '2026-01-02' $expected
            $global:r6listener = 6363
        }
    }
    function Get-NetTCPConnection {
        param($LocalPort,$State)
        if ($LocalPort -ne 12345) { throw 'probed another port' }
        if ($Case -eq 'RestartPortHeld' -and 4343 -in $global:r6stoppedPids) { return [PSCustomObject]@{OwningProcess=9999} }
        if ($global:r6listener -and $global:r6listener -notin $global:r6stoppedPids) { [PSCustomObject]@{OwningProcess=$global:r6listener} }
    }
    function Invoke-WebRequest {
        param($Uri,[switch]$UseBasicParsing,$TimeoutSec)
        if ($Uri -ne 'http://127.0.0.1:12345/health') { throw "unexpected URL $Uri" }
        if ($Case -eq 'RestartNoAnswer') { throw 'fixture connection refused' }
        [PSCustomObject]@{StatusCode=200}
    }
    function Get-TaskLock {
        param($TaskName)
        if ($TaskName -ne $name) { throw "lock of another task: $TaskName" }
        switch ($Case) {
            'RestartLocked' { [PSCustomObject]@{TaskName=$name;Owner='another-user';Hidden=$false;OtherUser=$true} }
            'RestartLockedUnresolved' { [PSCustomObject]@{TaskName=$name;Owner='Administrators';Hidden=$false;OtherUser=$true;Unresolved='OLDDOMAIN\fixture'} }
            # Registered from an elevated shell, runs as this user; a restart
            # needs no logon trigger and no change to the registration.
            'RestartLockedSameUser' { [PSCustomObject]@{TaskName=$name;Owner='Administrators';Hidden=$false;OtherUser=$false} }
        }
    }
    function Register-ScheduledTask { throw 'a restart re-registered the task' }
    function Enable-ScheduledTask { throw 'a restart enabled the task' }
    function Unregister-ScheduledTask { throw 'a restart unregistered the task' }
    function Get-Date { $global:r6clock }
    function Start-Sleep { param($Milliseconds) $global:r6clock = $global:r6clock.AddMilliseconds($Milliseconds) }
    $console = [Console]::Out
    $captured = [IO.StringWriter]::new()
    [Console]::SetOut($captured)
    $caught = ''
    $script:restartStopped = $false
    try { Restart-RegisteredShim -Check:($Case -eq 'RestartCheck') } catch { $caught = $_.Exception.Message } finally { [Console]::SetOut($console) }
    $lines = @($captured.ToString().Trim() -split '\r?\n' | Where-Object { $_ })
    $marked = 'stopping' -in $lines
    $line = @($lines | Where-Object { $_ -ne 'stopping' }) -join ' / '
    $order = $global:r6stoppedPids -join ','
    $stopped = ($global:r6stoppedPids | Sort-Object) -join ','
    $down = [bool]$script:restartStopped
    $untouched = -not $caught -and -not $stopped -and -not $global:r6starts -and -not $global:r6taskStops -and -not $down -and -not $marked
    $refused = $caught -and -not $line -and -not $stopped -and -not $global:r6starts -and -not $global:r6taskStops -and -not $down -and -not $marked
    $restarted = -not $caught -and $marked -and $line -eq 'restarted 5353 200' -and $order -eq '4141,4343,4242' -and $global:r6starts -eq 1 -and $global:r6taskStops -eq 1
    if ([IO.File]::ReadAllText($settings) -ne 'before') { throw 'a restart wrote the settings file' }
    if (@($global:r6stoppedPids | Where-Object { $_ -in @(4444, 4646, 4747, 4848, 4949, 6363, 7070, 7171, 7777) }).Count) { throw "a restart stopped a process the task did not start: $order" }
    switch ($Case) {
        'RestartOlderRuntime' {
            # The runtime child goes before its launcher, so none is orphaned.
            if (-not $restarted -or -not $down) { throw "older runtime was not restarted onto the launcher's: $caught / $line / $order" }
        }
        'RestartLockedSameUser' { if (-not $restarted) { throw "a same-user elevated task was refused: $caught / $line / $order" } }
        'RestartLateChild' {
            if ($caught -or $line -ne 'restarted 5353 200' -or $order -ne '4141,4343,4242,4545') { throw "a late child of the old runtime survived the restart: $caught / $line / $order" }
        }
        'RestartReusedParent' {
            # The reused PID's child is not the stopped runtime's.
            if (-not $restarted) { throw "a child of a reused PID was adopted: $caught / $line / $order" }
        }
        'RestartExitedReused' {
            # The provider call that ended on its own is not stopped, and the
            # child of the process that took its PID is not adopted.
            if (-not $restarted) { throw "a child of a PID reused before its stop was adopted: $caught / $line / $order" }
        }
        'RestartWrapperReused' { if (-not $restarted) { throw "a child of the wrapper's reused PID was adopted: $caught / $line / $order" } }
        'RestartWrapperUnreadable' {
            # A failed read is not an exit: nothing but the task's own stop.
            if ($caught -notlike '*could not confirm that Task Scheduler stopped task*fixture WMI failure*no shim process was stopped*' -or $stopped -ne '4141' -or $down -or $global:r6starts -or $line) { throw "an unreadable wrapper was read as exited: $caught / $line / $order" }
        }
        'RestartKillFails' {
            # The task is stopped, so the registration is not serving (exit 4),
            # and the line names the process still running outside it.
            if ($caught -notlike '*was stopped, but its old shim process 4343 could not be stopped*fixture stop access denied*still runs outside the task*' -or $caught -like '*retry the autostart command*' -or -not $down -or $global:r6starts -or $line -or $stopped -ne '4141') { throw "a failed kill after the task stopped was misreported: $caught / $line / $order / down=$down" }
        }
        'RestartCurrent' { if (-not $untouched -or $line -ne 'current') { throw "a current shim was restarted: $caught / $line / $order" } }
        'RestartBesideHandStarted' { if (-not $untouched -or $line -ne 'current') { throw "a hand-started shim beside a current task was stopped: $caught / $line / $order" } }
        'RestartNotRunning' { if (-not $untouched -or $line -ne 'not-running') { throw "a stopped registration was started: $caught / $line" } }
        'RestartHandStarted' { if (-not $untouched -or $line -ne 'unowned 4747') { throw "a shim the task did not start was restarted, or its listener was not named: $caught / $line / $order" } }
        'RestartDisabled' { if (-not $untouched -or $line -ne 'disabled') { throw "a disabled task's shim was stopped: $caught / $line / $order" } }
        'RestartCheck' { if (-not $untouched -or $line -ne 'stale') { throw "a check changed something: $caught / $line / $order" } }
        'RestartForeignTask' { if (-not $refused -or $caught -notlike '*nothing was stopped*') { throw "another registration was restarted: $caught / $line / $order" } }
        'RestartExtraArguments' { if (-not $refused -or $caught -notlike '*nothing was stopped*') { throw "a task with arguments the installer never writes was restarted: $caught / $line / $order" } }
        'RestartRootsUnreadable' { if (-not $refused -or $caught -notlike '*could not ask Task Scheduler which process runs task*nothing was stopped*') { throw "an unreadable instance record was read as no instance: $caught / $line / $order" } }
        'RestartRunningNoInstance' { if (-not $refused -or $caught -notlike '*is Running, but Task Scheduler names no live process*nothing was stopped*') { throw "a running task without an instance was read as stopped: $caught / $line / $order" } }
        'RestartRootNotAction' { if (-not $refused -or $caught -notlike '*names pid 4141*does not run the task*nothing was stopped*') { throw "a root that is not the task's action was trusted: $caught / $line / $order" } }
        'RestartInstanceChanged' { if (-not $refused -or $caught -notlike '*was restarted or stopped while this restart examined it*nothing was stopped*') { throw "a replaced instance was stopped: $caught / $line / $order" } }
        'RestartLocked' {
            if (-not $refused -or $caught -notlike '*belongs to another account (another-user)*never stops another account*nothing was stopped*' -or $caught -like '*Unregister*') { throw "another account's task was stopped: $caught / $line / $order" }
        }
        'RestartLockedUnresolved' {
            if (-not $refused -or $caught -notlike "*cannot tell whether task $name is yours*OLDDOMAIN\fixture*nothing was stopped*" -or $caught -like '*Unregister*') { throw "a task of an unresolved account was stopped: $caught / $line / $order" }
        }
        'RestartStopIgnored' {
            # Nothing is killed while the wrapper still runs: the shim keeps serving.
            if ($caught -notlike '*did not stop task*4141 still runs*no shim process was stopped*' -or $stopped -or $down -or $global:r6starts -or $line) { throw "children were killed although the task was not stopped: $caught / $line / $order" }
        }
        'RestartNoAnswer' {
            if ($caught -notlike '*did not answer on port 12345*' -or $caught -notlike "*$expected*" -or $line -or $global:r6starts -ne 1 -or -not $down) { throw "a silent restart was reported as a success: $caught / $line" }
        }
        'RestartOrphanAnswer' {
            if ($caught -notlike '*did not answer on port 12345*' -or $line -or $global:r6starts -ne 1 -or -not $down) { throw "an orphan's answer was taken for the restarted instance: $caught / $line" }
        }
        'RestartPortHeld' {
            if ($caught -notlike '*port 12345 stayed in use*' -or $caught -notlike '*was not started*' -or $global:r6starts -or $line -or -not $down) { throw "a held port was not reported before starting: $caught / $line" }
        }
        default { throw "unknown restart case $Case" }
    }
    Write-Output "$Case passed without real scheduler operations"
    return
}
if ($Case -eq 'HistoricalTailBoundaries') {
    $ast = [Management.Automation.Language.Parser]::ParseFile($Source, [ref]$null, [ref]$null)
    foreach ($functionName in @('Test-SamePath','Get-NativeTaskCode','Get-RegisteredInvocation')) {
        $definition = $ast.Find({ param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $functionName }, $true)
        if ($definition) { Invoke-Expression $definition.Extent.Text }
    }
    # sonnet: 2f0edc4ce^; claude: 265527e79/568ca7ca3/d94b3768d/5de8b597f^;
    # codex: c74485593. Preserve each installer's actual cmd.exe tail.
    $tails = @{
        sonnet='--system-prompt-file "fixture prompt.md"'
        claude='--model claude-opus-5 --system-prompt-file "fixture prompt.md"'
        codex='--model gpt-5.6-terra --health-ttl 1800'
    }
    foreach ($provider in @('sonnet','claude','codex')) {
        foreach ($tailProvider in @('sonnet','claude','codex')) {
            $arguments='/c ""C:\fixture\python.exe" "C:\fixture\evals\' + $provider + '_shim.py" --port 12345 ' + $tails[$tailProvider] + ' >> ""fixture.log"" 2>&1"'
            $task=[PSCustomObject]@{Actions=@([PSCustomObject]@{Execute='cmd.exe';Arguments=$arguments})}
            $count=@(Get-RegisteredInvocation $task).Count
            if ($count -ne [int]($provider -eq $tailProvider)) { throw "$provider accepted the $tailProvider tail or refused its own installer tail" }
        }
        $arguments='/c ""C:\fixture\python.exe" "C:\fixture\evals\' + $provider + '_shim.py" --port 12345 ' + ($tails[$provider] -replace '--model [^ ]+ ', '') + ' >> ""fixture.log"" 2>&1"'
        if ($provider -ne 'sonnet' -and @(Get-RegisteredInvocation ([PSCustomObject]@{Actions=@([PSCustomObject]@{Execute='cmd.exe';Arguments=$arguments})})).Count) { throw "$provider accepted a missing model" }
    }
    # 2f0edc4ce emitted a BEL-corrupted anthropic path; that command could
    # never start the shim and ccb6f9a07 fixed it, so it grants no ownership.
    $arguments='/c ""C:\fixture\python.exe" "C:\fixture\evals\' + [char]7 + 'nthropic_shim.py" --port 12345 ' + $tails.claude + ' >> ""fixture.log"" 2>&1"'
    if (@(Get-RegisteredInvocation ([PSCustomObject]@{Actions=@([PSCustomObject]@{Execute='cmd.exe';Arguments=$arguments})})).Count) { throw 'corrupted historical path granted ownership' }
    Write-Output "$Case passed without real scheduler operations"
    return
}
if ($Case -in @('DetachedClaude','DetachedCodex','DetachedCodexCli')) {
    # Actual detached actions immediately before 5de8b597f introduced the
    # ops/.env runner. Keep both providers' flags and quoting from that source.
    $repo = Join-Path $directory 'old checkout'
    $PythonExe = Join-Path $repo '.venv\Scripts\python.exe'
    $Port = 12345
    $LogFile = Join-Path $directory 'shim.log'
    if ($Case -eq 'DetachedClaude') {
        $provider = 'claude'
        $Model = 'claude-opus-5-5'
        $promptPath = Join-Path $repo 'evals\prompts\sonnet_extractor_v5.md'
        $innerCmd = "`"$PythonExe`" `"$repo\evals\claude_shim.py`" --port $Port " +
                    "--model $Model --system-prompt-file `"$promptPath`""
        $historicalName = 'Pseudolife Claude Shim'
    } else {
        $provider = 'codex'
        $Model = 'gpt-5.6-terra'
        $HealthTtl = 1800
        $CodexCli = if ($Case -eq 'DetachedCodexCli') { Join-Path $directory 'provider stub\codex.exe' } else { '' }
        $innerCmd = "`"$PythonExe`" `"$repo\evals\codex_shim.py`" --port $Port " +
                    "--model $Model --health-ttl $HealthTtl"
        if ($CodexCli) { $innerCmd += " --cli `"$CodexCli`"" }
        $historicalName = 'Pseudolife Codex Shim'
    }
    $cmdArgs = "/c `"$innerCmd >> `"`"$LogFile`"`" 2>&1`""
    $inner = @"
`$psi = New-Object System.Diagnostics.ProcessStartInfo
`$psi.FileName = 'cmd.exe'
`$psi.Arguments = '$($cmdArgs -replace "'", "''")'
`$psi.UseShellExecute = `$false
`$psi.CreateNoWindow = `$true
`$psi.WorkingDirectory = '$repo'
[System.Diagnostics.Process]::Start(`$psi) | Out-Null
"@
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($inner))
    $task = [PSCustomObject]@{TaskName=$historicalName;Actions=@([PSCustomObject]@{Execute='powershell.exe';Arguments="-NoProfile -WindowStyle Hidden -EncodedCommand $encoded"})}
    $ast = [Management.Automation.Language.Parser]::ParseFile($Source, [ref]$null, [ref]$null)
    foreach ($functionName in @('Test-SamePath','Get-NativeTaskCode','ConvertTo-QuotedLiteralBody','ConvertFrom-QuotedLiteralBody','Get-RegisteredInvocation','Get-OwnedTaskProcesses')) {
        $definition = $ast.Find({ param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $functionName }, $true)
        if ($definition) { Invoke-Expression $definition.Extent.Text }
    }
    $invocations = @(Get-RegisteredInvocation $task)
    $expectedScript = "$repo\evals\${provider}_shim.py"
    if ($invocations.Count -ne 1 -or $invocations[0].PythonScript -ne $expectedScript -or ($invocations[0].Ports -join ',') -ne "$Port") { throw "$Case did not identify the historical script and port exactly" }
    $global:r6historicalProcess = [PSCustomObject]@{ProcessId=4242;ParentProcessId=1;CreationDate=[datetime]'2026-01-01';ExecutablePath=$PythonExe;CommandLine=$innerCmd}
    $global:r6otherCheckout = $global:r6historicalProcess.PSObject.Copy()
    $global:r6otherCheckout.ProcessId = 4243
    $global:r6otherCheckout.CommandLine = $innerCmd.Replace($repo, "$repo-other")
    $global:r6otherPort = $global:r6historicalProcess.PSObject.Copy()
    $global:r6otherPort.ProcessId = 4244
    $global:r6otherPort.CommandLine = $innerCmd.Replace('--port 12345', '--port 12346')
    function Get-CimInstance { @($global:r6historicalProcess, $global:r6otherCheckout, $global:r6otherPort) }
    $owned = @(Get-OwnedTaskProcesses $task)
    if (($owned.ProcessId -join ',') -ne '4242') { throw "$Case did not isolate the historical listener from other checkouts and ports" }
    Write-Output "$Case passed without real scheduler operations"
    return
}
if ($Case -in @('CimSnapshotFailure','CimParentFailure')) {
    $ast = [Management.Automation.Language.Parser]::ParseFile($Source, [ref]$null, [ref]$null)
    foreach ($functionName in @('Test-SamePath','Test-NativeInvocation','Get-NativeTaskCode','Get-RegisteredInvocation','Get-OwnedTaskProcesses')) {
        $definition = $ast.Find({ param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $functionName }, $true)
        if ($definition) { Invoke-Expression $definition.Extent.Text }
    }
    $native='fixture-native.exe'
    $ownerExe=$native
    $arguments='extractor-shim claude --env-file "' + $settings + '"'
    $task=[PSCustomObject]@{Actions=@([PSCustomObject]@{Execute=$native;Arguments=$arguments})}
    function Get-CimInstance {
        [CmdletBinding()] param($ClassName,$Filter)
        if ($Case -eq 'CimSnapshotFailure' -or $Filter) { Write-Error 'fixture CIM query denied'; return }
        [PSCustomObject]@{ProcessId=4242;ParentProcessId=4241;CreationDate=[datetime]'2026-01-01';ExecutablePath='unknown-runtime.exe';CommandLine=('unknown-runtime.exe ' + $arguments)}
    }
    $caught=''
    try { $null=@(Get-OwnedTaskProcesses $task) } catch { $caught=$_.Exception.Message }
    if ($caught -notlike '*fixture CIM query denied*' -or $caught -notlike '*Get-CimInstance Win32_Process*' -or $caught -notlike '*retry the autostart command*') { throw "CIM query failure lost its actionable fix: $caught" }
    Write-Output "$Case passed without real process operations"
    return
}
if ($Case -like 'Process*') {
    $ast = [Management.Automation.Language.Parser]::ParseFile($Source, [ref]$null, [ref]$null)
    $stopper = $ast.Find({ param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Stop-CapturedProcess' }, $true)
    Invoke-Expression $stopper.Extent.Text
    $old = [PSCustomObject]@{ProcessId=4242;CreationDate=[datetime]'2026-01-01';CommandLine='fixture-native --owned'}
    $global:r6currentProcess = $old.PSObject.Copy()
    function Get-CimInstance {
        [CmdletBinding()] param($ClassName, $Filter)
        if ($Case -eq 'ProcessQueryFailure') { Write-Error 'fixture process query denied'; return }
        $current = $global:r6currentProcess
        if ($Case -eq 'ProcessPidReused') { $global:r6currentProcess=$old.PSObject.Copy(); $global:r6currentProcess.CreationDate=$old.CreationDate.AddSeconds(1) }
        return $current
    }
    function Get-Process {
        [CmdletBinding()] param($Id)
        $identity = $global:r6currentProcess
        if (-not $identity) { throw 'unexpected process handle lookup for absent process' }
        $process = New-FixtureProcess $identity
        if ($Case -eq 'ProcessHandleIdentityChanged') { $process.StartTime=$old.CreationDate.AddSeconds(1) }
        return $process
    }
    function Stop-Process {
        param($Id)
        $global:r6stoppedPids += $Id
        $global:r6currentProcess=$null
        if ($Case -eq 'ProcessExitRace') {
            throw [Management.Automation.ErrorRecord]::new([ArgumentException]::new('fixture process already exited'), 'NoProcessFoundForGivenId,Microsoft.PowerShell.Commands.StopProcessCommand', [Management.Automation.ErrorCategory]::ObjectNotFound, $Id)
        }
        if ($Case -eq 'ProcessStopFailure') { throw [Management.Automation.ErrorRecord]::new([UnauthorizedAccessException]::new('fixture stop access denied'), 'CouldNotStopProcess,Microsoft.PowerShell.Commands.StopProcessCommand', [Management.Automation.ErrorCategory]::PermissionDenied, $Id) }
        New-FixtureProcess $old
    }
    if ($Case -eq 'ProcessIdentityChanged') {
        $global:r6currentProcess.CreationDate=$old.CreationDate.AddSeconds(1)
        Stop-CapturedProcess $old
        $global:r6currentProcess=$old.PSObject.Copy()
        $global:r6currentProcess.CommandLine='fixture-foreign --unrelated'
        Stop-CapturedProcess $old
        $global:r6currentProcess=$null
        Stop-CapturedProcess $old
        if ($global:r6stoppedPids.Count) { throw 'changed or absent process identity was stopped' }
    } elseif ($Case -in @('ProcessPidReused','ProcessHandleIdentityChanged','ProcessQueryFailure','ProcessHandleFailure','ProcessStartTimeFailure')) {
        $caught=''
        try { Stop-CapturedProcess $old } catch { $caught=$_.Exception.Message }
        if ($global:r6stoppedPids.Count) { throw 'changed or unreadable process was stopped by reused PID' }
        if ($Case -eq 'ProcessQueryFailure' -and ($caught -notlike '*fixture process query denied*' -or $caught -notlike '*Get-CimInstance*' -or $caught -notlike '*retry*')) { throw 'process query error was lost' }
        if ($Case -eq 'ProcessHandleFailure' -and $caught -notlike '*fixture handle access denied*') { throw 'process handle error was lost' }
        if ($Case -eq 'ProcessStartTimeFailure' -and $caught -notlike '*fixture start time access denied*') { throw 'process start time error was lost' }
        if ($Case -notin @('ProcessQueryFailure','ProcessHandleFailure','ProcessStartTimeFailure') -and $caught) { throw $caught }
        if ($Case -ne 'ProcessQueryFailure' -and $global:r6disposed -ne 1) { throw 'process handle was not disposed after refusal' }
    } else {
        $caught=''
        try { Stop-CapturedProcess $old } catch { $caught=$_.Exception.Message }
        if ($Case -in @('ProcessExitWait','ProcessExitTimeout')) {
            if (-not $global:r6exitWaited) { throw 'process termination returned before waiting for exit' }
            if ($Case -eq 'ProcessExitWait' -and $caught) { throw "process exit wait failed: $caught" }
            if ($Case -eq 'ProcessExitTimeout' -and ($caught -notlike '*did not exit after termination*' -or $caught -notlike '*Stop-Process -Id 4242*' -or $caught -notlike '*retry*')) { throw "process exit timeout lost its fixing action: $caught" }
        }
        if ($Case -eq 'ProcessExitRace' -and $caught) { throw "process exit race was not tolerated: $caught" }
        if ($Case -eq 'ProcessPinnedExitRace' -and ($caught -or $global:r6currentProcess.CreationDate -eq $old.CreationDate)) { throw 'termination did not retain the validated process handle across PID reuse' }
        if ($Case -eq 'ProcessStopFailure' -and $caught -notlike '*fixture stop access denied*') { throw "process stop failure was lost: $caught" }
        if (($global:r6stoppedPids -join ',') -ne '4242') { throw 'stop did not target precisely the captured process' }
        if ($global:r6disposed -ne 1) { throw 'captured process handle was not disposed' }
    }
    if ($Case -in @('ProcessHandleFailure','ProcessStartTimeFailure','ProcessStopFailure') -and ($caught -notlike '*process 4242*' -or $caught -notlike '*Get-Process -Id 4242*' -or $caught -notlike '*retry the autostart command*')) { throw "process failure lost its PID and fixing action: $caught" }
    Write-Output "$Case passed without real process operations"
    return
}
if ($Case -in @('InitialForeignTask','DeleteReplacedTask','TaskQueryFailure','StopQueryFailure','RemovalQueryFailure','TaskAbsent')) {
    $ast = [Management.Automation.Language.Parser]::ParseFile($Source, [ref]$null, [ref]$null)
    foreach ($functionName in @('Get-RegisteredInvocation','Read-RootScheduledTask','Get-TaskRegistration','Get-TaskOwnership','Wait-TaskStopped','Remove-OwnedTask')) {
        $definition = $ast.Find({ param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $functionName }, $true)
        if ($definition) { Invoke-Expression $definition.Extent.Text }
    }
    $global:r6fixtureTask=[PSCustomObject]@{TaskName='fixture-native';State='Ready';Actions=@([PSCustomObject]@{Execute='fixture-native.exe';Arguments='extractor-shim claude --env-file "fixture.env"'});Principal=[PSCustomObject]@{UserId='fixture-user';LogonType='S4U'}}
    if ($Case -eq 'InitialForeignTask') { $global:r6fixtureTask.Actions[0].Arguments='--foreign' }
    $global:r6queries=0
    $global:r6taskStops=0
    function Get-ScheduledTask {
        [CmdletBinding()] param($TaskName,$TaskPath)
        $global:r6queries++
        if ($Case -eq 'TaskAbsent') {
            # The scheduler's real absence ids: composite with -TaskPath, named without.
            Write-Error -Message 'fixture task does not exist' -ErrorId $(if ($PSBoundParameters.ContainsKey('TaskPath')) { 'CmdletizationQuery_NotFound' } else { 'CmdletizationQuery_NotFound_TaskName' }) -Category ObjectNotFound
            return
        }
        if ($Case -eq 'TaskQueryFailure' -or ($Case -eq 'StopQueryFailure' -and $global:r6queries -ge 2) -or ($Case -eq 'RemovalQueryFailure' -and $global:r6deleteAttempts)) {
            Write-Error -Message 'fixture scheduler query denied' -ErrorId 'FixtureQueryDenied' -Category PermissionDenied
            return
        }
        return $global:r6fixtureTask
    }
    function Get-OwnedTaskProcesses { }
    function Stop-ScheduledTask { $global:r6taskStops++ }
    function Unregister-ScheduledTask {
        [CmdletBinding()] param($TaskName,$TaskPath, [switch]$Confirm)
        $global:r6deleteAttempts++
        if ($Case -eq 'DeleteReplacedTask' -and $global:r6deleteAttempts -eq 1) {
            $global:r6fixtureTask.Actions[0].Arguments='--foreign'
            Write-Error 'fixture delete rejected'
            return
        }
        $global:r6fixtureTask=$null
    }
    function Get-Date { $global:r6clock }
    function Start-Sleep { param($Milliseconds) $global:r6clock=$global:r6clock.AddMilliseconds($Milliseconds) }
    function Assert-ShimRegistration($task) { if ($task -and -not @(Get-RegisteredInvocation $task).Count) { throw 'not a recognized shim registration' } }
    function Test-SamePath($left,$right) { $left -eq $right }
    $native='fixture-native.exe'
    $caught=''
    try { Remove-OwnedTask 'fixture-native' } catch { $caught=$_.Exception.Message }
    if ($Case -eq 'InitialForeignTask') {
        if (-not $global:r6fixtureTask -or $global:r6deleteAttempts -or $global:r6taskStops -or $caught -notlike '*not a recognized shim registration*') { throw 'initial foreign registration was stopped or deleted' }
    } elseif ($Case -eq 'DeleteReplacedTask') {
        if (-not $global:r6fixtureTask -or $global:r6deleteAttempts -ne 1 -or $caught -notlike '*registration changed*') { throw 'foreign replacement registration was deleted during retry' }
    } elseif ($Case -eq 'TaskAbsent') {
        if ($caught -or $global:r6deleteAttempts) { throw 'confirmed absence did not remain a no-op' }
    } else {
        if ($caught -notlike '*fixture scheduler query denied*') { throw 'scheduler query failure was treated as task absence' }
        if ($Case -ne 'RemovalQueryFailure' -and $global:r6deleteAttempts) { throw 'task was deleted after an unreadable scheduler query' }
    }
    Write-Output "$Case passed without real scheduler operations"
    return
}
$taskName = 'fixture-native'
if ($Case -eq 'RemoveAlone') {
    # uninstall names one task; the user changed the one of the earlier name.
    $taskName = 'Pseudolife Claude Shim'
    $global:r6legacyTask = [PSCustomObject]@{ TaskName='Pseudolife Sonnet Shim'; State='Ready'; Actions=@([PSCustomObject]@{Execute='foreign.exe';Arguments='--unrelated'}) }
}
if ($Case -in @('CustomLauncherRemoval','RemoveAlone','ForeignEncodedArguments')) {
    $custom = if ($Case -eq 'ForeignEncodedArguments') { $writer } else { Join-Path $directory 'custom-launcher.exe' }
    $arguments = 'extractor-shim claude --env-file "' + $settings + '"'
    $inner = @"
`$psi = New-Object System.Diagnostics.ProcessStartInfo
`$psi.FileName = '$($custom.Replace("'", "''"))'
`$psi.Arguments = '$($arguments.Replace("'", "''"))'
`$psi.UseShellExecute = `$false
`$psi.CreateNoWindow = `$true
`$process = [System.Diagnostics.Process]::Start(`$psi)
`$process.WaitForExit()
exit `$process.ExitCode
"@
    if ($Case -eq 'ForeignEncodedArguments') { $inner += "`nWrite-Output 'unrelated action'" }
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($inner))
    $global:r6fixtureTask = [PSCustomObject]@{TaskName=$taskName;State='Ready';Actions=@([PSCustomObject]@{Execute='powershell.exe';Arguments="-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand $encoded"})}
    $global:r6oldProcess = [PSCustomObject]@{ProcessId=4242;ParentProcessId=1;CreationDate=[datetime]'2026-01-01';ExecutablePath=$custom;CommandLine=('"' + $custom + '" ' + $arguments)}
    $expectedFailure = 'not a recognized shim registration'
} elseif ($Case -eq 'ForeignUninstallLegacy') {
    $taskName = 'Pseudolife Claude Shim'
    $global:r6fixtureTask = [PSCustomObject]@{ TaskName=$taskName; State='Ready'; Actions=@([PSCustomObject]@{Execute=$writer;Arguments=('extractor-shim claude --env-file "' + $settings + '"')}) }
    $global:r6legacyTask = [PSCustomObject]@{ TaskName='Pseudolife Sonnet Shim'; State='Ready'; Actions=@([PSCustomObject]@{Execute='foreign.exe';Arguments='--unrelated'}) }
    $expectedFailure = 'not a recognized shim registration'
} elseif ($Case -in @('ForeignNativeArguments','ForeignNativeBasename')) {
    $global:r6fixtureTask = [PSCustomObject]@{ TaskName=$taskName; State='Ready'; Actions=@([PSCustomObject]@{Execute='foreign.exe';Arguments=('extractor-shim claude --env-file "' + $settings + '"')}) }
    $expectedFailure = 'not a recognized shim registration'
    if ($Case -eq 'ForeignNativeBasename') { $global:r6fixtureTask.Actions[0].Execute = Join-Path $directory 'foreign/pseudolife-mcp.exe' }
} elseif ($Case -eq 'ForeignRemoval') {
    $global:r6fixtureTask = [PSCustomObject]@{ TaskName=$taskName; State='Ready'; Actions=@([PSCustomObject]@{Execute='foreign.exe';Arguments='--unrelated'}) }
    $expectedFailure = 'not a recognized shim registration'
} elseif ($Case -eq 'ForeignSibling') {
    $global:r6siblingTask = [PSCustomObject]@{ TaskName='Pseudolife Codex Shim'; State='Ready'; Actions=@([PSCustomObject]@{Execute='foreign.exe';Arguments='--unrelated'}) }
    $expectedFailure = 'not a recognized shim registration'
} elseif ($Case -eq 'ForeignLegacy') {
    $taskName = 'Pseudolife Claude Shim'
    $global:r6legacyTask = [PSCustomObject]@{ TaskName='Pseudolife Sonnet Shim'; State='Ready'; Actions=@([PSCustomObject]@{Execute='foreign.exe';Arguments='--unrelated'}) }
    $expectedFailure = 'not a recognized shim registration'
} elseif ($Case -eq 'PasswordRollback') {
    $global:r6fixtureTask = [PSCustomObject]@{ TaskName=$taskName; State='Ready'; Principal=[PSCustomObject]@{LogonType='Password'}; Actions=@([PSCustomObject]@{Execute=$writer;Arguments=('extractor-shim claude --env-file "' + $settings + '"')}) }
    # A start the fixture refuses is reported as Task Scheduler's refusal.
    $expectedFailure = "Task Scheduler refused to start '$taskName' from this shell: original fixture startup failure"
} elseif ($Case -in @('LegacyMigration','LegacyJuly','LegacyDetached','LockedLegacy')) {
    $taskName = 'Pseudolife Claude Shim'
    $arguments = 'extractor-shim claude --env-file "' + $settings + '"'
    $global:r6legacyTask = [PSCustomObject]@{ TaskName='Pseudolife Sonnet Shim'; State='Running'; Actions=@([PSCustomObject]@{Execute=$writer;Arguments=$arguments}) }
    $global:r6legacyProcess = [PSCustomObject]@{ ProcessId=4242; ParentProcessId=1; CreationDate=[datetime]'2026-01-01'; ExecutablePath=$writer; CommandLine=('"' + $writer + '" ' + $arguments) }
    if ($Case -ne 'LegacyMigration') {
        $repo = Join-Path $directory 'old checkout'
        $PythonExe = Join-Path $repo '.venv\Scripts\python.exe'
        $promptPath = Join-Path $repo 'evals\prompts\sonnet_extractor_v1.md'
        $LogFile = Join-Path $directory 'sonnet-shim.log'
        $Port = 12345
        # Historical installer action templates: 1cb8b3697 (July) and
        # 2f0edc4ce^ (detached cmd.exe wrapper). No template is executed.
        if ($Case -eq 'LegacyJuly') {
            $inner = "& '$PythonExe' '$repo\evals\sonnet_shim.py' --port $Port " +
                     "--system-prompt-file '$promptPath' *>> '$LogFile'"
        } else {
            $innerCmd = "`"$PythonExe`" `"$repo\evals\sonnet_shim.py`" --port $Port " +
                        "--system-prompt-file `"$promptPath`""
            $cmdArgs = "/c `"$innerCmd >> `"`"$LogFile`"`" 2>&1`""
            $inner = @"
`$psi = New-Object System.Diagnostics.ProcessStartInfo
`$psi.FileName = 'cmd.exe'
`$psi.Arguments = '$($cmdArgs -replace "'", "''")'
`$psi.UseShellExecute = `$false
`$psi.CreateNoWindow = `$true
`$psi.WorkingDirectory = '$repo'
[System.Diagnostics.Process]::Start(`$psi) | Out-Null
"@
        }
        $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($inner))
        $global:r6legacyTask.Actions = @([PSCustomObject]@{Execute='powershell.exe';Arguments="-NoProfile -WindowStyle Hidden -EncodedCommand $encoded"})
        $global:r6legacyProcess.ExecutablePath = $PythonExe
        $global:r6legacyProcess.CommandLine = "`"$PythonExe`" `"$repo\evals\sonnet_shim.py`" --port $Port --system-prompt-file `"$promptPath`""
    }
    $global:r6listening = $true
    $expectedFailure = 'original fixture registration failure'
    if ($Case -eq 'LockedLegacy') {
        $global:r6owners['Pseudolife Sonnet Shim'] = 'O:BAG:SYD:(A;ID;FA;;;BA)'
        # Measured on the Windows dev VM (16 November 2026): a real task's
        # Principal.UserId reads back as the bare user name, Interactive, Limited.
        $global:r6legacyTask | Add-Member Principal ([PSCustomObject]@{ UserId = [Environment]::UserName; LogonType = 'Interactive'; RunLevel = 'Limited' }) -Force
    }
} elseif ($Case -in @('DelayedStop','StopTimeout','QueryInitialRetry','QueryFailure','QueryAccessDenied','DisabledReinstall','QueryStopFailure','ReplacementDuringStop','ReplacementBeforeRegister','InstallUnverifiedPreflight','InstallUnverifiedLate','TaskRemovedBeforeRegister','RemoveUnverifiedPreflight','TaskRemovedDuringHealth','LockedReplace','LockedUnchanged','LockedRemove','LockedFollows','LockedFollowsFails','LockedFollowsAfterUpdate','LockedOtherUser','OrphanedShim','LockedFollowsReplaced','LockedTriggerOther','OrphanedPythonShim','OrphanedShimFails')) {
    $arguments = 'extractor-shim claude --env-file "' + $settings + '"'
    $global:r6fixtureTask = [PSCustomObject]@{ TaskName=$taskName; State='Running'; Principal=[PSCustomObject]@{LogonType='S4U'}; Actions=@([PSCustomObject]@{Execute=$writer;Arguments=$arguments}) }
    $global:r6oldProcess = [PSCustomObject]@{ ProcessId=4242; ParentProcessId=1; CreationDate=[datetime]'2026-01-01'; ExecutablePath=$writer; CommandLine=($writer + ' ' + $arguments) }
    $global:r6listening = $true
    $expectedFailure = "task $taskName did not stop; inspect its scheduler state"
    if ($Case -eq 'ReplacementDuringStop') { $expectedFailure='task fixture-native registration changed; refusing to change it' }
    if ($Case -eq 'DisabledReinstall') { $global:r6fixtureTask | Add-Member Settings ([PSCustomObject]@{Enabled=$false}) }
    if ($Case -in @('LockedUnchanged','LockedFollows','LockedFollowsFails','LockedFollowsAfterUpdate','LockedOtherUser','LockedFollowsReplaced','LockedTriggerOther')) { $global:r6fixtureTask | Add-Member Settings ([PSCustomObject]@{Enabled=$true}) }
    # Registered from an elevated shell: Administrators own it, the user may only read it.
    if ($Case -in @('LockedReplace','LockedUnchanged','LockedRemove','LockedFollows','LockedFollowsFails','LockedFollowsAfterUpdate','LockedFollowsReplaced','LockedTriggerOther')) { $global:r6owners[$taskName] = 'O:BAG:SYD:(A;ID;FA;;;BA)' }
    # Another user's per-user task of the same name (the synthetic SID the
    # identifier guard allows is never this runner's account).
    if ($Case -eq 'LockedOtherUser') { $global:r6owners[$taskName] = 'O:S-1-5-21-100-200-300-1001D:(A;;FA;;;S-1-5-21-100-200-300-1001)' }
    # A task Administrators own runs as this user: an elevated registration
    # of this user's own autostart.
    if ($Case -like 'Locked*') {
        # The shapes measured on the Windows dev VM (16 November 2026) from
        # real tasks: Principal.UserId the bare user name, the logon
        # trigger's UserId HOST\user and a Boolean Enabled.
        $global:r6fixtureTask.Principal | Add-Member UserId ([Environment]::UserName) -Force
        # A logon trigger for this user, enabled; LockedTriggerOther's fires
        # at SYSTEM's logon instead.
        $triggerUser = if ($Case -eq 'LockedTriggerOther') { 'NT AUTHORITY\SYSTEM' } else { [Security.Principal.WindowsIdentity]::GetCurrent().Name }
        $global:r6fixtureTask | Add-Member Triggers @([PSCustomObject]@{ CimClass=[PSCustomObject]@{ CimClassName='MSFT_TaskLogonTrigger' }; Enabled=$true; UserId=$triggerUser }) -Force
    }
    # No registration at all: the shim an elevated Stop+Unregister left running.
    if ($Case -in @('OrphanedShim','OrphanedPythonShim','OrphanedShimFails')) { $global:r6fixtureTask = $null }
    if ($Case -eq 'OrphanedPythonShim') {
        # The Python-era shim of the --repo checkout, recorded by the runner's
        # PID file in a throwaway profile, still listening after its task was
        # removed from an elevated shell.
        $global:r6repo = Join-Path $directory 'checkout'
        $null = New-Item -ItemType Directory -Force (Join-Path $global:r6repo 'evals'), (Join-Path $directory 'home\.pseudolife-mcp')
        $env:USERPROFILE = Join-Path $directory 'home'
        $full = [IO.Path]::GetFullPath($global:r6repo)
        $sha = [Security.Cryptography.SHA256]::Create()
        $digest = -join ($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($full)) | ForEach-Object { $_.ToString('x2') })
        $pidFile = Join-Path $env:USERPROFILE ('.pseudolife-mcp/claude-shim-' + $digest.Substring(0, 8) + '.pid')
        [IO.File]::WriteAllText($pidFile, "4242 12345`n")
        (Get-Item -LiteralPath $pidFile).LastWriteTime = [datetime]'2026-01-01T00:00:10'
        $global:r6oldProcess = [PSCustomObject]@{ ProcessId=4242; ParentProcessId=1; CreationDate=[datetime]'2026-01-01'; ExecutablePath='C:\fixture\python.exe'; CommandLine=('"C:\fixture\python.exe" ' + (Join-Path $full 'evals\claude_shim.py') + ' --host 127.0.0.1 --port 12345 --model m') }
        $global:r6siblingProcess = [PSCustomObject]@{ ProcessId=4646; ParentProcessId=4242; CreationDate=[datetime]'2026-01-01T00:00:01'; ExecutablePath='C:\fixture\claude.exe'; CommandLine='"C:\fixture\claude.exe" -p' }
    }
    if ($Case -eq 'QueryStopFailure') { $expectedFailure = 'could not confirm task fixture-native stopped: fixture task query failed; inspect its scheduler state' }
    if ($Case -in @('QueryFailure','QueryAccessDenied')) { $expectedFailure = 'fixture task query failed' }
} else {
    # A start the fixture refuses is reported as Task Scheduler's refusal.
    $expectedFailure = "Task Scheduler refused to start '$taskName' from this shell: original fixture startup failure"
}
if ($Case -in @('InstallUnverifiedPreflight','InstallUnverifiedLate','RemoveUnverifiedPreflight')) {
    # The unknown candidate uses the same provider/settings, but does not own
    # the listener. Only the original task's known process owns that port.
    $global:r6unverifiedProcess = [PSCustomObject]@{ProcessId=4545;ParentProcessId=1;CreationDate=[datetime]'2026-01-01';ExecutablePath='unknown-runtime.exe';CommandLine=('unknown-runtime.exe ' + $arguments)}
}
if ($Case -eq 'SiblingUnverifiedPreflight') {
    $arguments='extractor-shim codex --env-file "' + $settings + '"'
    $global:r6siblingTask=[PSCustomObject]@{TaskName='Pseudolife Codex Shim';State='Running';Actions=@([PSCustomObject]@{Execute=$writer;Arguments=$arguments})}
    $global:r6siblingProcess=[PSCustomObject]@{ProcessId=4646;ParentProcessId=1;CreationDate=[datetime]'2026-01-01';ExecutablePath=$writer;CommandLine=($writer + ' ' + $arguments)}
    $global:r6unverifiedProcess=[PSCustomObject]@{ProcessId=4545;ParentProcessId=1;CreationDate=[datetime]'2026-01-01';ExecutablePath='unknown-runtime.exe';CommandLine=('unknown-runtime.exe ' + $arguments)}
}
function Get-ScheduledTask {
    [CmdletBinding()]
    param($TaskName,$TaskPath)
    $fault = ($Case -eq 'QueryStopFailure' -and $global:r6stopPending -gt 0) -or ($Case -eq 'QueryRemovalFailure' -and $global:r6deleteAttempts -gt 0) -or $Case -in @('QueryFailure','QueryAccessDenied','QueryNamedAbsent') -or (
        $global:r6queryFaults -lt 2 -and (
            $Case -eq 'QueryInitialRetry' -or
            ($Case -eq 'QueryRollbackRetry' -and $global:r6startupFailed) -or
            ($Case -eq 'QueryRemovalRetry' -and $global:r6deleteAttempts -gt 0)))
    if ($fault) {
        $global:r6queryFaults++
        $id = if ($Case -eq 'QueryNamedAbsent') { $(if ($PSBoundParameters.ContainsKey('TaskPath')) { 'CmdletizationQuery_NotFound' } else { 'CmdletizationQuery_NotFound_TaskName' }) }
              elseif ($Case -eq 'QueryAccessDenied') { 'HRESULT 0x80070005' }
              else { 'HRESULT 0x80070002' }
        $record = [Management.Automation.ErrorRecord]::new([InvalidOperationException]::new('fixture task query failed'), $id, [Management.Automation.ErrorCategory]::NotSpecified, $TaskName)
        $PSCmdlet.WriteError($record)
        return
    }
    if ($Case -eq 'RollbackQueryFailure' -and $global:r6rollbackStarted -and $TaskName -ne 'Pseudolife Codex Shim') { Write-Error 'fixture scheduler query denied'; return }
    $found = if ($TaskName -eq 'Pseudolife Codex Shim') { $global:r6siblingTask }
             elseif ($TaskName -eq 'Pseudolife Sonnet Shim') { $global:r6legacyTask }
             else {
                 if ($global:r6stopPending -gt 0) {
                     $global:r6stopWaits++
                     if ($Case -ne 'StopTimeout') { $global:r6stopPending-- }
                     if ($global:r6stopPending -eq 0) { $global:r6fixtureTask.State='Ready' }
                 }
                 if ($global:r6removePending -gt 0) {
                     $global:r6removeWaits++
                     if ($Case -ne 'RemovalTimeout') { $global:r6removePending-- }
                     if ($global:r6removePending -eq 0) { $global:r6fixtureTask=$null }
                 }
                 $global:r6fixtureTask
             }
    if ($null -eq $found) {
        # A task that does not exist answers the way the real scheduler does
        # (measured on the Windows dev VM, 16 November 2026): an error whose
        # id is composite with -TaskPath and named without it.
        $absentId = if ($PSBoundParameters.ContainsKey('TaskPath')) { 'CmdletizationQuery_NotFound' } else { 'CmdletizationQuery_NotFound_TaskName' }
        $record = [Management.Automation.ErrorRecord]::new([InvalidOperationException]::new("No matching MSFT_ScheduledTask objects found for $TaskName"), $absentId, [Management.Automation.ErrorCategory]::ObjectNotFound, $TaskName)
        $PSCmdlet.WriteError($record)
        return
    }
    return $found
}
function Get-CimInstance {
    param($ClassName, $Filter)
    if ($Case -in @('LegacyMigration','LegacyJuly','LegacyDetached')) { return $global:r6legacyProcess }
    if ($Filter -and $Filter -match 'ProcessId = (\d+)') {
        if ($global:r6oldProcess -and [int]$Matches[1] -eq $global:r6oldProcess.ProcessId) { return $global:r6oldProcess }
        if ($global:r6newProcess -and [int]$Matches[1] -eq $global:r6newProcess.ProcessId) { return $global:r6newProcess }
        if ($global:r6siblingProcess -and [int]$Matches[1] -eq $global:r6siblingProcess.ProcessId) { return $global:r6siblingProcess }
        return
    }
    if ($global:r6oldProcess) { $global:r6oldProcess }
    if ($global:r6newProcess) { $global:r6newProcess }
    if ($global:r6siblingProcess) { $global:r6siblingProcess }
    if ($global:r6unverifiedProcess -and ($Case -in @('InstallUnverifiedPreflight','RemoveUnverifiedPreflight','SiblingUnverifiedPreflight') -or $global:r6stopInvoked)) { $global:r6unverifiedProcess }
}
function Get-NetTCPConnection {
    if ($Case -eq 'TaskRemovedBeforeRegister' -and $global:r6stopInvoked) { $global:r6fixtureTask=$null; $global:r6foreignInjected=$true }
    if ($Case -in @('ReplacementBeforeRegister','TaskAppearedBeforeRegister') -and $global:r6stopInvoked -and -not $global:r6foreignInjected) {
        $global:r6foreignInjected=$true
        $global:r6fixtureTask=[PSCustomObject]@{TaskName='fixture-native';State='Ready';Actions=@([PSCustomObject]@{Execute='foreign.exe';Arguments='--unrelated'});Principal=[PSCustomObject]@{LogonType='S4U'}}
    }
    if ($global:r6listening) { [PSCustomObject]@{OwningProcess=$(if ($global:r6newProcess) { 4343 } else { 4242 })} }
}
function Get-Process {
    [CmdletBinding()] param($Id)
    $identity = if ($Case -in @('LegacyMigration','LegacyJuly','LegacyDetached')) { $global:r6legacyProcess } else { $global:r6oldProcess }
    if ($global:r6siblingProcess -and $Id -eq $global:r6siblingProcess.ProcessId) { $identity=$global:r6siblingProcess }
    if ($Case -in @('LockedFollowsFails','OrphanedShimFails') -and $global:r6newProcess -and $Id -eq $global:r6newProcess.ProcessId) { $identity=$global:r6newProcess }
    if (-not $identity -or $Id -ne $identity.ProcessId) { throw 'unexpected process handle lookup' }
    New-FixtureProcess $identity
}
function Get-Date { $global:r6clock }
function Start-Sleep { param($Milliseconds) $global:r6clock=$global:r6clock.AddMilliseconds($Milliseconds) }
function New-ScheduledTaskAction {
    param($Execute,$Argument)
    $action = [PSCustomObject]@{Execute=$Execute;Arguments=$Argument}
    if ($Case -in @('DisabledReinstall','LockedUnchanged','LockedFollows','LockedFollowsFails','LockedFollowsAfterUpdate','LockedOtherUser','LockedFollowsReplaced','LockedTriggerOther')) { $global:r6fixtureTask.Actions=@($action) }
    if ($Case -eq 'LockedFollowsAfterUpdate') {
        # Registered by an earlier release: the same launcher, arguments and
        # settings file, but its first line records that release's runtime.
        $code = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String([regex]::Match($Argument, '-EncodedCommand (\S+)').Groups[1].Value))
        if ($code -notmatch "^\`$runtimeExe = '") { throw 'the new action carries no runtime line' }
        $old = [regex]::Replace($code, "^\`$runtimeExe = '(?:[^']|'')*'", "`$runtimeExe = 'C:\fixture\runtimes\000041\pseudolife-mcp.exe'")
        $encodedOld = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($old))
        $global:r6fixtureTask.Actions = @([PSCustomObject]@{Execute=$Execute;Arguments=($Argument -replace '-EncodedCommand \S+', "-EncodedCommand $encodedOld")})
    }
    $action
}
function Enable-ScheduledTask { param($TaskName,$TaskPath) $global:r6enabled=$true; $global:r6fixtureTask.Settings.Enabled=$true }
function New-ScheduledTaskPrincipal {
    param($UserId,$LogonType,$RunLevel)
    # The one shape an unelevated user may register for a logon task.
    if ($RunLevel -ne 'Limited') { throw "principal run level changed: $RunLevel" }
    [PSCustomObject]@{LogonType=$LogonType}
}
function New-ScheduledTaskTrigger { }
function New-ScheduledTaskSettingsSet { }
function Export-ScheduledTask { '<Task><LogonType>Password</LogonType></Task>' }
$global:r6xmlRestored=$false
function Stop-ScheduledTask {
    param($TaskName,$TaskPath)
    $global:r6stopInvoked=$true
    if ($global:r6foreignInjected) { $global:r6stopsAfterReplace++ }
    if ($TaskName -eq 'Pseudolife Codex Shim') { $global:r6siblingStopped=$true; $global:r6siblingTask.State='Ready'; return }
    if ($Case -eq 'ReplacementDuringStop') {
        $global:r6fixtureTask=[PSCustomObject]@{TaskName=$TaskName;State='Ready';Actions=@([PSCustomObject]@{Execute='foreign.exe';Arguments='--unrelated'});Principal=[PSCustomObject]@{LogonType='S4U'}}
        return
    }
    if ($TaskName -eq 'Pseudolife Sonnet Shim') { $global:r6stoppedLegacy=$true; $global:r6listening=$false; $global:r6legacyTask.State='Ready'; return }
    if ($global:r6fixtureTask -and $global:r6fixtureTask.State -eq 'Running') { $global:r6stopPending=3 }
}
function Unregister-ScheduledTask {
    [CmdletBinding()]
    param([string]$TaskName,$TaskPath, [switch]$Confirm)
    $global:r6deleteAttempts++
    if ($Case -eq 'DeleteFailure' -or ($Case -eq 'DeleteRetry' -and $global:r6deleteAttempts -lt 3)) {
        Write-Error 'fixture delete rejected'
        return
    }
    if ($global:r6fixtureTask -and $global:r6fixtureTask.State -eq 'Running') { throw 'task unregistered before scheduler stopped' }
    if ($Case -in @('DelayedRemoval','RemovalTimeout','QueryRemovalRetry','QueryRemovalFailure')) { $global:r6removePending=3 }
    else { $global:r6fixtureTask=$null }
}
function Register-ScheduledTask {
    param($TaskName,$Action,$Principal,$Trigger,$Settings,$Description,$Xml,[switch]$Force)
    if ($Xml) {
        if ($Case -in @('ReplacementDuringStop','ReplacementBeforeRegister','TaskAppearedBeforeRegister','TaskRemovedBeforeRegister','TaskRemovedDuringHealth')) { $global:r6xmlRestored=$true; $global:r6fixtureTask=$null; return }
        throw 'password credentials required'
    }
    if ($Case -in @('LegacyMigration','LegacyJuly','LegacyDetached')) { throw $expectedFailure }
    if ($global:r6fixtureTask -and $global:r6fixtureTask.State -eq 'Running') { throw 'replacement registered before scheduler stopped' }
    $global:r6registered=$true
    $global:r6fixtureTask = [PSCustomObject]@{TaskName=$TaskName;State='Ready';Actions=@($Action);Principal=$Principal}
    $global:r6fixtureTask
}
function Start-ScheduledTask {
    param($TaskName,$TaskPath)
    if ($Case -eq 'RollbackQueryFailure') { $global:r6rollbackStarted=$true }
    if ($Case -in @('InstallUnverifiedLate','InstallUnverifiedPreflight','TaskRemovedBeforeRegister') -and -not $global:r6registered) {
        if (-not $global:r6fixtureTask) { throw 'attempted to restart an absent original' }
        $global:r6originalRestarted=$true; $global:r6fixtureTask.State='Running'; $global:r6listening=$true; return
    }
    if ($TaskName -eq 'Pseudolife Sonnet Shim') { $global:r6restartedLegacy=$true; return }
    if ($Case -in @('DelayedStop','QueryInitialRetry','SiblingUnverifiedPreflight','TaskRemovedDuringHealth','LockedFollows','LockedFollowsFails','LockedFollowsAfterUpdate','OrphanedShim','LockedFollowsReplaced','OrphanedPythonShim','OrphanedShimFails')) {
        $global:r6starts++
        $global:r6newProcess = [PSCustomObject]@{ ProcessId=4343; ParentProcessId=1; CreationDate=[datetime]'2026-01-02'; ExecutablePath=$writer; CommandLine=($writer + ' extractor-shim claude --env-file "' + $global:r6settings + '"') }
        $global:r6listening=$true
        return
    }
    if ($Case -in @('DelayedRemoval','RemovalTimeout')) { $global:r6fixtureTask.State='Running' }
    $global:r6startupFailed=$true
    # The scheduler's own error; the script reports it as a refused start.
    throw ($expectedFailure -replace "^Task Scheduler refused to start '[^']*' from this shell: ", '')
}
function Invoke-WebRequest {
    if ($Case -eq 'TaskRemovedDuringHealth') { $global:r6fixtureTask=$null; $global:r6healthRemoved=$true; throw 'fixture removed task during health wait' }
    # The shim running before the restart serves the old settings.
    if ($Case -in @('LockedFollows','LockedFollowsAfterUpdate','OrphanedShim','OrphanedPythonShim') -and -not $global:r6newProcess) { throw 'fixture shim serves the old settings' }
    if ($Case -eq 'OrphanedShimFails') { throw 'fixture replacement never becomes healthy' }
    if ($Case -eq 'LockedFollowsFails') { throw 'fixture restarted shim never becomes healthy' }
    if ($Case -eq 'LockedFollowsReplaced' -and $global:r6newProcess -and -not $global:r6foreignInjected) {
        # Another installer replaces the task while the restart's health check waits.
        $global:r6foreignInjected = $true
        $global:r6fixtureTask = [PSCustomObject]@{TaskName='fixture-native';State='Running';Actions=@([PSCustomObject]@{Execute='foreign.exe';Arguments='--unrelated'});Principal=[PSCustomObject]@{LogonType='S4U'}}
    }
    if ($Case -eq 'LockedFollowsReplaced') { throw 'fixture restarted shim never becomes healthy' }
    if ($Case -notin @('DelayedStop','QueryInitialRetry','DisabledReinstall','SiblingUnverifiedPreflight','LockedUnchanged','LockedFollows','LockedFollowsAfterUpdate','OrphanedShim','OrphanedPythonShim')) { throw 'unexpected HTTP call in scheduler failure fixture' }
}
function Write-Warning { param($Message) $global:r6warningText += $Message }
$config = Join-Path $directory 'registration.json'
@{ Native=$writer;OwnerExe=$writer;Kind='claude';Port=12345;Host='127.0.0.1';Name=$taskName;EnvFile=$settings;LogonType='S4U';Timeout=1;Remove=($Case -in @('QueryNamedAbsent','ForeignRemoval','ForeignUninstallLegacy','ForeignNativeArguments','CustomLauncherRemoval','RemoveAlone','ForeignEncodedArguments','ForeignNativeBasename','RemoveUnverifiedPreflight','LockedRemove'));Alone=($Case -eq 'RemoveAlone');ReplaceSibling=($Case -in @('ForeignSibling','SiblingUnverifiedPreflight'));ConfigArgs=@();ServeArgs=@(@('extractor-shim','claude','--env-file',$settings) + @(if ($Case -eq 'OrphanedPythonShim') { '--repo', $global:r6repo })) } |
    ConvertTo-Json | Set-Content -LiteralPath $config -Encoding UTF8
if ($Case -in @('ReplacementBeforeRegister','TaskAppearedBeforeRegister')) { $expectedFailure='task fixture-native registration changed; inspect its action before retrying; refusing to overwrite it' }
$caught = ''
try { & $Source -ConfigPath $config } catch { $caught = $_.Exception.Message }
if ($Case -eq 'LockedFollowsReplaced') {
    # The replacement is another installer's: it is not stopped, and the
    # refusal to touch it is reported.
    if ($caught -notlike '*failed its health check*' -or $global:r6stopsAfterReplace -or 4343 -in $global:r6stoppedPids -or
        $global:r6warningText -notlike '*registration changed*' -or $global:r6fixtureTask.Actions[0].Execute -ne 'foreign.exe' -or
        [IO.File]::ReadAllText($settings) -ne 'before') { throw "a replaced task was stopped by the rollback: $caught / $global:r6warningText" }
    Write-Output "$Case passed without real scheduler operations"
    return
}
if ($Case -eq 'OrphanedShimFails') {
    # The orphan was stopped for a registration that then failed: the
    # replacement is removed, the settings restored, and the line says the
    # orphan is not running any more.
    if ($caught -notlike '*failed its health check*' -or ($global:r6stoppedPids -join ',') -notlike '4242*' -or $global:r6fixtureTask -or
        $global:r6warningText -notlike '*the shim the removed task had left running (pid 4242) was stopped*' -or
        [IO.File]::ReadAllText($settings) -ne 'before') { throw "a failed replacement of an orphaned shim was not reported: $caught / $global:r6warningText" }
    Write-Output "$Case passed without real scheduler operations"
    return
}
if ($Case -eq 'OrphanedPythonShim') {
    # Children first: the provider CLI in flight (4646), then the shim (4242).
    if ($caught -or -not $global:r6registered -or ($global:r6stoppedPids -join ',') -ne '4646,4242' -or -not $global:r6listening) { throw "the recorded Python-era shim of the --repo checkout and its provider CLI were not replaced: $caught / $($global:r6stoppedPids -join ',')" }
    Write-Output "$Case passed without real scheduler operations"
    return
}
if ($Case -eq 'OrphanedShim') {
    # The orphan runs this install's image with its settings file: it is
    # stopped exactly (pid 4242) and the per-user task registered.
    if ($caught -or -not $global:r6registered -or ($global:r6stoppedPids -join ',') -ne '4242' -or -not $global:r6listening) { throw "an orphaned shim of this install was not replaced: $caught" }
    Write-Output "$Case passed without real scheduler operations"
    return
}
if ($Case -in @('LockedReplace','LockedLegacy','LockedUnchanged','LockedRemove','LockedFollows','LockedFollowsFails','LockedFollowsAfterUpdate','LockedOtherUser','LockedTriggerOther')) {
    # A task registered from an elevated shell: nothing is stopped, written,
    # registered or removed, and the one line names the elevated command.
    $lockedName = if ($Case -eq 'LockedLegacy') { 'Pseudolife Sonnet Shim' } else { $taskName }
    $untouched = -not $global:r6registered -and -not $global:r6deleteAttempts -and -not $global:r6stoppedLegacy -and -not $global:r6enabled -and -not $global:r6xmlRestored
    # Only the follow case stops its own shim (and nothing else) to restart the task.
    if ($Case -eq 'LockedFollowsFails') {
        # The restarted instance is stopped, then the original restarts on
        # the restored settings: nothing of the failed restart is left.
        if (($global:r6stoppedPids -join ',') -ne '4242,4343' -or $global:r6starts -ne 2 -or -not $global:r6listening -or $global:r6warningText) { $untouched = $false }
    } elseif ($Case -notin @('LockedFollows','LockedFollowsAfterUpdate')) { $untouched = $untouched -and -not $global:r6stoppedPids.Count -and -not $global:r6stopInvoked }
    elseif (($global:r6stoppedPids -join ',') -ne '4242' -or -not $global:r6stopInvoked -or -not $global:r6listening) { $untouched = $false }
    if (-not $untouched) { throw "a task this shell cannot change was changed: $caught" }
    if ($Case -eq 'LockedFollowsFails') {
        if ($caught -notlike '*failed its health check*' -or [IO.File]::ReadAllText($settings) -ne 'before') { throw "a failed restart of a locked task did not restore its settings: $caught / $global:r6warningText" }
        if ($global:r6hostText -notlike '*Rolled back: *holds its previous settings again, the previous shim was started again.*') { throw "a complete rollback did not say what it put back: $global:r6hostText" }
    } elseif ($Case -eq 'LockedTriggerOther') {
        # Same action, but its logon trigger is another account's: refused.
        if ($caught -notlike "*the scheduled task '$taskName' was registered from an elevated PowerShell*has no enabled logon trigger for this user*" -or
            [IO.File]::ReadAllText($settings) -ne 'before') { throw "a locked task that does not start at this user's logon was followed: $caught" }
    } elseif ($Case -eq 'LockedOtherUser') {
        # Same action, but another account's task: never followed or touched.
        if ($caught -notlike "*the scheduled task '$taskName' belongs to another account*never changes another account's task; nothing was changed*" -or
            [IO.File]::ReadAllText($settings) -ne 'before') { throw "another account's task was followed or changed: $caught" }
    } elseif ($Case -in @('LockedFollows','LockedFollowsAfterUpdate')) {
        # Same action, not serving the new settings: the settings file keeps
        # them and the registration is left as it is.
        if ($caught -or $global:r6hostText -notlike "*'$taskName' keeps its registration and was restarted with the new settings in*pid 4343*" -or
            $global:r6hostText -notlike '*it reads*at every start, so it keeps following these settings*' -or [IO.File]::ReadAllText($settings) -ne 'after') { throw "a locked task with the same action did not follow its settings file: $caught / $global:r6hostText" }
    } elseif ($Case -eq 'LockedUnchanged') {
        if ($caught -or $global:r6hostText -notlike "*'$taskName' already runs these settings*nothing changed*" -or $global:r6hostText -notlike '*registered from an elevated PowerShell, so Administrators own it*') { throw "an unchanged locked task was not left alone with its one line: $caught / $global:r6hostText" }
    } else {
        if ($caught -notlike "*the scheduled task '$lockedName' was registered from an elevated PowerShell, so Administrators own it*" -or $caught -notlike '*nothing was changed*' -or
            $caught -notlike "*Unregister-ScheduledTask -TaskPath '\' -TaskName '$lockedName' -Confirm:`$false*") { throw "locked task refusal lost its cause or fix: $caught" }
        $wording = if ($Case -eq 'LockedReplace') { '*To replace it with a task of your own*then rerun this command*' } else { '*To remove it, run this once*' }
        if ($caught -notlike $wording) { throw "locked task refusal has the wrong wording: $caught" }
        if ([IO.File]::ReadAllText($settings) -ne 'before') { throw 'settings were changed for a task this shell cannot change' }
        $kept = if ($Case -eq 'LockedLegacy') { $global:r6legacyTask } else { $global:r6fixtureTask }
        if (-not $kept) { throw 'the locked task disappeared' }
    }
    Write-Output "$Case passed without real scheduler operations"
    return
}
if ($Case -eq 'TaskRemovedDuringHealth') {
    if (-not $global:r6registered -or -not $global:r6healthRemoved -or $caught -notlike '*failed its health check*' -or $global:r6xmlRestored -or $global:r6fixtureTask -or $global:r6deleteAttempts -or [IO.File]::ReadAllText($settings) -ne 'before') { throw "concurrent removal during health wait resurrected the task: $caught" }
    Write-Output "$Case passed without real scheduler operations"
    return
}
if ($Case -in @('RemoveUnverifiedPreflight','SiblingUnverifiedPreflight')) {
    $original=if ($Case -eq 'RemoveUnverifiedPreflight') { $global:r6fixtureTask } else { $global:r6siblingTask }
    if ($caught -notlike '*unverified runtime (pid 4545*' -or -not $original -or $original.State -ne 'Running' -or $global:r6stoppedPids.Count -or $global:r6siblingStopped -or $global:r6deleteAttempts) { throw "ambiguous removal stopped a working registration: $caught" }
    if ($Case -eq 'RemoveUnverifiedPreflight' -and ($global:r6stopInvoked -or [IO.File]::ReadAllText($settings) -ne 'before')) { throw 'removal refusal mutated the original' }
    if ($Case -eq 'SiblingUnverifiedPreflight' -and -not $global:r6registered) { throw 'sibling removal did not exercise the complete install path' }
    Write-Output "$Case passed without real scheduler operations"
    return
}
if ($Case -in @('InstallUnverifiedPreflight','InstallUnverifiedLate','TaskRemovedBeforeRegister')) {
    if ($global:r6registered -or $global:r6xmlRestored -or $global:r6deleteAttempts -or [IO.File]::ReadAllText($settings) -ne 'before') { throw "failed install mutated the original registration or settings: $caught" }
    if ($Case -eq 'TaskRemovedBeforeRegister') {
        if (-not $global:r6foreignInjected -or $global:r6fixtureTask -or $global:r6originalRestarted -or $caught -notlike '*registration changed*') { throw "concurrently removed task was resurrected: $caught" }
    } else {
        if ($caught -notlike '*unverified runtime (pid 4545*' -or $caught -notlike '*retry the autostart command*' -or -not $global:r6fixtureTask -or $global:r6fixtureTask.State -ne 'Running' -or -not $global:r6listening -or 4545 -in $global:r6stoppedPids) { throw "unverified runtime refusal stopped the original or lost its cause: $caught" }
        if ($Case -eq 'InstallUnverifiedPreflight' -and ($global:r6stopInvoked -or $global:r6stoppedPids.Count -or $global:r6originalRestarted)) { throw 'preflight refusal mutated the working original' }
        if ($Case -eq 'InstallUnverifiedLate' -and (-not $global:r6originalRestarted -or ($global:r6stoppedPids -join ',') -ne '4242')) { throw 'late refusal did not restart the unchanged original' }
    }
    Write-Output "$Case passed without real scheduler operations"
    return
}
if ($Case -in @('CustomLauncherRemoval','RemoveAlone')) {
    if ($Case -eq 'RemoveAlone' -and ($global:r6stoppedLegacy -or -not $global:r6legacyTask)) { throw 'the task of the earlier name was touched' }
    if ($caught -or $global:r6fixtureTask -or $global:r6deleteAttempts -ne 1 -or ($global:r6stoppedPids -join ',') -ne '4242') { throw "custom native launcher was not removed: $caught" }
    Write-Output "$Case passed without real scheduler operations"
    return
} elseif ($Case -in @('ForeignRemoval','ForeignLegacy','ForeignSibling','ForeignUninstallLegacy','ForeignNativeArguments','ForeignEncodedArguments','ForeignNativeBasename')) {
    if ($caught -notlike '*not a recognized shim registration*' -or $global:r6registered -or $global:r6deleteAttempts -or $global:r6stoppedLegacy -or $global:r6stoppedPids.Count -or [IO.File]::ReadAllText($settings) -ne 'before') { throw "foreign registration was changed or not refused: $caught" }
    Write-Output "$Case passed without real scheduler operations"
    return
} elseif ($Case -in @('ReplacementDuringStop','ReplacementBeforeRegister','TaskAppearedBeforeRegister')) {
    if ($Case -ne 'ReplacementDuringStop' -and -not $global:r6foreignInjected) { throw 'foreign registration interleaving was not exercised' }
    if ($caught -ne $expectedFailure -or -not $global:r6fixtureTask -or $global:r6fixtureTask.Actions[0].Execute -ne 'foreign.exe' -or $global:r6xmlRestored -or $global:r6deleteAttempts -or $global:r6registered -or [IO.File]::ReadAllText($settings) -ne 'before') { throw "concurrent foreign replacement was overwritten or original failure was lost: $caught" }
    if ($global:r6warningText -notlike '*registration changed*' -or $global:r6warningText -notlike '*present*' -or $global:r6warningText -notlike '*inspect*') { throw "foreign rollback refusal lost its actionable state: $global:r6warningText" }
    if ($Case -eq 'TaskAppearedBeforeRegister' -and $global:r6warningText -like '*restarting previous task*') { throw 'fresh install rollback claims a previous task existed' }
    Write-Output "$Case passed without real scheduler operations"
    return
} elseif ($Case -eq 'DisabledReinstall') {
    if ($caught -or -not $global:r6enabled -or -not $global:r6fixtureTask.Settings.Enabled -or $global:r6registered -or $global:r6deleteAttempts -or $global:r6stoppedPids.Count) { throw "healthy disabled task was not enabled without restart: $caught" }
    # It changed something, so it says what, never "nothing changed".
    if ($global:r6hostText -notlike "*Native claude shim autostart '$taskName' was disabled and is enabled again; it already serves these settings on port 12345.*" -or
        $global:r6hostText -like '*nothing changed*') { throw "a re-enabled task was not reported as re-enabled: $global:r6hostText" }
    Write-Output "$Case passed without real scheduler operations"
    return
} elseif ($Case -in @('QueryFailure','QueryAccessDenied','QueryNamedAbsent')) {
    if ($Case -eq 'QueryNamedAbsent') {
        if ($caught) { throw "confirmed missing task was not a quiet no-op: $caught" }
    } elseif ($caught -ne $expectedFailure) { throw "task query failure was lost: $caught" }
    if ($global:r6registered -or $global:r6deleteAttempts -or $global:r6stoppedPids.Count -or [IO.File]::ReadAllText($settings) -ne 'before') { throw 'unconfirmed registration caused a mutation' }
    $elapsed=($global:r6clock - [datetime]'2026-01-01').TotalSeconds
    if ($Case -eq 'QueryFailure' -and ($elapsed -ne 15 -or $global:r6queryFaults -lt 2)) { throw 'persistent query failure was not bounded by its deadline' }
    $expectedQueries = if ($Case -eq 'QueryNamedAbsent') { 2 } else { 1 }
    if ($Case -ne 'QueryFailure' -and ($elapsed -ne 0 -or $global:r6queryFaults -ne $expectedQueries)) { throw 'nonretryable query result was retried' }
    Write-Output "$Case passed without real scheduler operations"
    return
} elseif ($Case -in @('DelayedStop','QueryInitialRetry')) {
    if ($caught) { throw "replacement failed: $caught" }
    if (-not $global:r6registered -or -not $global:r6listening -or $global:r6stopWaits -lt 3) { throw 'replacement did not wait for the delayed scheduler stop' }
    if (($global:r6stoppedPids -join ',') -ne '4242') { throw 'replacement did not stop precisely its captured process' }
    $encoded = [regex]::Match($global:r6fixtureTask.Actions[0].Arguments, '-EncodedCommand ([A-Za-z0-9+/=]+)').Groups[1].Value
    $code = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($encoded))
    if (-not $code.StartsWith("`$runtimeExe = '$($writer.Replace("'", "''"))'`n")) { throw 'new registration did not persist its exact runtime image' }
} else {
    if ($caught -ne $expectedFailure) { throw "original failure was lost: $caught" }
    if ([IO.File]::ReadAllText($settings) -ne 'before') { throw 'settings were not restored' }
    if ($Case -notin @('StopTimeout','RemovalTimeout','DeleteFailure','QueryStopFailure','QueryRemovalFailure','RollbackQueryFailure') -and $global:r6fixtureTask) { throw 'replacement task survived failed installation' }
}
if ($Case -eq 'QueryStopFailure') {
    if ($global:r6registered -or $global:r6deleteAttempts -or -not $global:r6fixtureTask) { throw 'unreadable stop state caused registration mutation' }
    if (($global:r6clock - [datetime]'2026-01-01').TotalSeconds -ne 45) { throw 'stop, rollback and diagnostic queries exceeded their three deadlines' }
} elseif ($Case -eq 'QueryRemovalFailure') {
    if ($global:r6deleteAttempts -ne 1 -or -not $global:r6fixtureTask -or $global:r6warningText -notlike '*could not confirm removal of task fixture-native*') { throw 'unreadable deletion state lost operation context or retried deletion' }
    if (($global:r6clock - [datetime]'2026-01-01').TotalSeconds -ne 30) { throw 'deletion query and diagnostic query exceeded their two deadlines' }
} elseif ($Case -eq 'RollbackQueryFailure') {
    if (-not $global:r6fixtureTask -or $global:r6deleteAttempts -or $global:r6warningText -notlike '*unreadable (fixture scheduler query denied)*' -or $global:r6warningText -like '*absent*') { throw 'rollback query failure was not reported as unreadable' }
} elseif ($Case -eq 'DeleteRetry') {
    if ($global:r6deleteAttempts -ne 3 -or $global:r6warningText) { throw 'rejected deletion was not retried until accepted' }
} elseif ($Case -eq 'DeleteFailure') {
    if (-not $global:r6fixtureTask -or $global:r6warningText -notlike '*fixture delete rejected*' -or $global:r6warningText -notlike '*present*') { throw 'delete failure diagnostic or remaining state was lost' }
    if (($global:r6clock - [datetime]'2026-01-01').TotalSeconds -lt 15) { throw 'rejected deletion did not await its deadline' }
} elseif ($Case -eq 'DelayedRemoval') {
    if ($global:r6stopWaits -lt 3 -or $global:r6removeWaits -lt 3 -or $global:r6warningText) { throw 'rollback did not await delayed scheduler stop and removal' }
    if ($global:r6hostText -notlike '*Rolled back: *holds its previous settings again*') { throw "a complete rollback did not say what it put back: $global:r6hostText" }
} elseif ($Case -eq 'StopTimeout') {
    if ($global:r6registered -or -not $global:r6fixtureTask -or $global:r6warningText -notlike '*did not stop*') { throw 'stop timeout did not preserve the failure and remaining task' }
    if (($global:r6clock - [datetime]'2026-01-01').TotalSeconds -lt 15) { throw 'stop timeout did not await its deadline' }
} elseif ($Case -eq 'RemovalTimeout') {
    if (-not $global:r6fixtureTask -or $global:r6warningText -notlike '*could not remove*' -or $global:r6warningText -notlike '*present*') { throw 'removal timeout did not report the surviving task' }
    if (($global:r6clock - [datetime]'2026-01-01').TotalSeconds -lt 15) { throw 'removal timeout did not await its deadline' }
} elseif ($Case -eq 'PasswordRollback') {
    if ($global:r6warningText -notlike '*password credentials required*' -or $global:r6warningText -notlike '*absent*') { throw "missing remaining-state diagnostic: $global:r6warningText" }
} elseif ($Case -in @('LegacyMigration','LegacyJuly','LegacyDetached') -and (-not $global:r6stoppedLegacy -or -not $global:r6restartedLegacy -or ($global:r6stoppedPids -join ',') -ne '4242')) {
    throw 'legacy registration was not recognized and restored'
}
if ($Case -in @('QueryInitialRetry','QueryRollbackRetry','QueryRemovalRetry') -and $global:r6queryFaults -ne 2) { throw 'transient query errors were not retried' }
if (($global:r6clock - [datetime]'2026-01-01').TotalSeconds -gt $(if ($Case -eq 'QueryStopFailure') { 45 } else { 31 })) { throw 'scheduler waits exceeded their bounded deadlines' }
Write-Output "$Case passed without real scheduler operations"
$ast = [Management.Automation.Language.Parser]::ParseFile($Source, [ref]$null, [ref]$null)
$formatter = $ast.Find({ param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Format-ForeignCommand' }, $true)
Invoke-Expression $formatter.Extent.Text
foreach ($arguments in @('--token secret-value', '--api-key="secret-value"', '"--password" "secret-value with spaces"', '/credential:secret-value', '--header "Authorization: Bearer secret-value"', '-EncodedCommand secret-value')) {
    $command = 'python.exe "fixture/claude_shim.py" --port 12345 ' + $arguments
    $redacted = Format-ForeignCommand $command
    if ($redacted -like '*secret-value*' -or $redacted -notlike '*claude_shim.py*' -or $redacted -notlike '*redacted*') { throw 'foreign credential argument was not safely redacted' }
}
if ((Format-ForeignCommand 'python.exe fixture/claude_shim.py --port 12345') -ne 'python.exe fixture/claude_shim.py --port 12345') { throw 'ordinary command detail was lost' }
Write-Output 'Foreign command redaction passed'
