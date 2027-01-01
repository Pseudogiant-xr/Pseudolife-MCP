"""Installed native extractor proof on a dev machine, using only stub CLIs.

Registers unique temporary tasks/units, verifies replacement and config reload,
then removes precisely those registrations. Never run on the maintainer's PC.
"""
from __future__ import annotations
import argparse
import base64
import contextlib
import ctypes
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import uuid

import run


WINDOWS_TASK_ABSENCE = r'''
function Get-FixtureTask([string]$Task) {
    # Match the observed scheduler provider retry in the native shim, within
    # its existing 15-second settlement budget; only named absence is proof.
    $deadline = (Get-Date).AddSeconds(15)
    while ($true) {
        try { $registration = @(Get-ScheduledTask -TaskName $Task -ErrorAction Stop) }
        catch {
            if ($_.FullyQualifiedErrorId -eq 'CmdletizationQuery_NotFound_TaskName,Get-ScheduledTask') { return }
            if ($_.FullyQualifiedErrorId -ne 'HRESULT 0x80070002,Get-ScheduledTask' -or (Get-Date) -ge $deadline) { throw }
            Start-Sleep -Milliseconds 200
            continue
        }
        if ($registration.Count) { return $registration }
        throw "scheduler did not confirm named absence for fixture task $Task"
    }
}
function Assert-TaskAbsent([string]$Task) {
    if (Get-FixtureTask $Task) { throw "fixture task $Task survived removal" }
}
'''


def invoke(argv, *, step, **kwargs):
    started = time.monotonic()
    print(f"START {step}", flush=True)
    p = subprocess.run(argv, capture_output=True, **kwargs)
    print(f"END {step}: exit {p.returncode}, {time.monotonic() - started:.1f}s", flush=True)
    if p.returncode:
        # Expected failed replacements can contain a rollback warning that is
        # essential if the later restored-listener assertion fails.
        print(p.stdout.decode(errors="replace"), p.stderr.decode(errors="replace"), flush=True)
    return p


def checked(argv, *, step="fixture helper", **kwargs):
    p = invoke(argv, step=step, **kwargs)
    assert p.returncode == 0, (argv, p.returncode, p.stdout.decode(errors="replace"), p.stderr.decode(errors="replace"))
    return p


def windows_cleanup(task, native, repo):
    script = r'''
param($Task,$Native,$Repo)
''' + WINDOWS_TASK_ABSENCE + r'''
Unregister-ScheduledTask -TaskName $Task -Confirm:$false -ErrorAction SilentlyContinue
$pattern = [regex]::Escape($Repo)
$owned = @(Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -eq $Native -and $_.CommandLine -match $pattern })
foreach ($old in $owned) {
    $current = Get-CimInstance Win32_Process -Filter "ProcessId = $($old.ProcessId)"
    if ($current -and $current.CreationDate -eq $old.CreationDate) { Stop-Process -Id $old.ProcessId -Force }
}
Assert-TaskAbsent $Task
'''
    path = repo / "cleanup.ps1"
    path.write_text(script)
    checked(["pwsh", "-NoProfile", "-File", str(path), task, str(native.resolve()), str(repo.resolve())])


def windows_assert_task_absent(task):
    quoted = task.replace("'", "''")
    checked(["pwsh", "-NoProfile", "-Command", WINDOWS_TASK_ABSENCE + f"\nAssert-TaskAbsent '{quoted}'"],
            step="failed-install registration absence")



def wait_closed(port):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        with socket.socket() as probe:
            if probe.connect_ex(("127.0.0.1", port)) != 0:
                return
        time.sleep(.1)
    raise AssertionError("uninstall left its listener alive")


def legacy_windows(native, root, kind, cli, env):
    """Remove a real, uniquely named task whose Python runner detaches."""
    repo = root / (kind + " legacy checkout")
    (repo / "ops").mkdir(parents=True)
    (repo / "evals/prompts").mkdir(parents=True)
    for relative in ("ops/shim_autostart.py", f"evals/{kind}_shim.py",
                     "evals/prompts/assistant_facts_provenance.txt", "evals/prompts/sonnet_extractor_v5.md"):
        shutil.copyfile(run.ROOT / relative, repo / relative)
    port = run.unused_port()
    values = {"python": sys.executable, "cli": str(cli), "host": "127.0.0.1", "port": str(port),
              "log": str(repo / "fixture.log"), "prompt_file": str(repo / "evals/prompts/sonnet_extractor_v5.md")}
    run.autostart_oracle.write_config(repo, kind, values)
    name = "r6-legacy-" + uuid.uuid4().hex[:12]
    config = root / f"{kind}-legacy.json"
    config.write_text(json.dumps({"Name": name, "Python": sys.executable, "Repo": str(repo.resolve()), "Kind": kind}))
    helper = root / "legacy-task.ps1"
    helper.write_text(r'''
param($ConfigPath, [switch]$Cleanup)
$ErrorActionPreference='Stop'
$c=Get-Content -Raw -LiteralPath $ConfigPath | ConvertFrom-Json
if ($Cleanup) {
    Stop-ScheduledTask -TaskName $c.Name -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $c.Name -Confirm:$false -ErrorAction SilentlyContinue
    $pattern=[regex]::Escape((Join-Path $c.Repo "evals/$($c.Kind)_shim.py"))
    foreach ($old in @(Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -match $pattern })) {
        $current=Get-CimInstance Win32_Process -Filter "ProcessId = $($old.ProcessId)"
        if ($current -and $current.CreationDate -eq $old.CreationDate) { Stop-Process -Id $old.ProcessId -Force }
    }
    return
}
$runner=Join-Path $c.Repo 'ops/shim_autostart.py'
$inner=@"
`$psi = New-Object System.Diagnostics.ProcessStartInfo
`$psi.FileName = '$($c.Python.Replace("'", "''"))'
`$psi.Arguments = '"$($runner.Replace("'", "''"))" run $($c.Kind)'
`$psi.UseShellExecute = `$false
`$psi.CreateNoWindow = `$true
[System.Diagnostics.Process]::Start(`$psi) | Out-Null
"@
$encoded=[Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($inner))
$action=New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -WindowStyle Hidden -EncodedCommand $encoded"
$user=[Security.Principal.WindowsIdentity]::GetCurrent().Name
$principal=New-ScheduledTaskPrincipal -UserId $user -LogonType S4U
$settings=New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero)
Register-ScheduledTask -TaskName $c.Name -Action $action -Principal $principal -Settings $settings | Out-Null
Start-ScheduledTask -TaskName $c.Name
''', encoding="utf-8")
    try:
        checked(["pwsh", "-NoProfile", "-File", str(helper), str(config)], env=env, step=f"{kind} legacy task start")
        deadline = time.monotonic() + 25
        while True:
            try:
                assert run.call(port, "GET", "/models")[0] == 200
                break
            except OSError:
                assert time.monotonic() < deadline, "legacy stub shim did not bind"
                time.sleep(.1)
        # The last-start record must still identify the old listener after an edit.
        run.autostart_oracle.write_config(repo, kind, {"port": str(run.unused_port())})
        checked([str(native), "extractor-shim", "uninstall-autostart", kind, "--name", name], env=env, step=f"{kind} detached legacy uninstall")
        wait_closed(port)
        print(f"{kind}: detached Python task cleanup passed", flush=True)
    finally:
        checked(["pwsh", "-NoProfile", "-File", str(helper), str(config), "-Cleanup"], env=env, step=f"{kind} legacy cleanup")
        run.autostart_oracle.pid_file(kind, repo).unlink(missing_ok=True)


def wrapper_forwarding(root):
    stub = root / "argv.ps1"
    stub.write_text('param([Parameter(ValueFromRemainingArguments=$true)][string[]]$Rest)\n'
                    'ConvertTo-Json -Compress -InputObject @($Rest)\n$global:LASTEXITCODE=0\n')
    for script in ("install-shim-autostart.ps1", "install-codex-shim-autostart.ps1"):
        command = ["pwsh", "-NoProfile", "-File", str(run.ROOT / "ops" / script),
                   "-NativeExe", str(stub), "-NativeTaskName", "r6-argv-only", "-LogFile", "logs/fixture.log"]
        if script == "install-shim-autostart.ps1":
            command += ["-StartupTimeoutSec", "321"]
        args = json.loads(checked(command, cwd=root, step=f"{script} argument forwarding").stdout)
        assert Path(args[args.index("--log") + 1]).resolve() == (root / "logs/fixture.log").resolve(), args
        if script == "install-shim-autostart.ps1":
            assert args[args.index("--startup-timeout") + 1] == "321", args


def restart_proof(native, launcher, runtimes, kind, registration, args, env, port, journal):
    """`update`'s restart of a registered shim, through the command it runs.

    Two real runtimes sit in a scratch layout. The registration runs the
    fixture launcher, which starts whatever its `.target` names, as the
    stable launcher starts the newest runtime; moving the target from the
    first runtime to the second is what an update's activation does. The
    registered task or unit never sees the layout overrides, so nothing here
    reads or touches this user's installed client."""
    binary = "pseudolife-mcp.exe" if os.name == "nt" else "pseudolife-mcp"
    first, second = (runtimes / f"{n:06}" / binary for n in (1, 2))
    target = launcher.with_suffix(".target")
    target.write_text(str(first))
    checked(args, env=env, step=f"{kind} install on the first runtime")
    assert run.call(port, "GET", "/health")[0] == 200
    layout = dict(env, PSEUDOLIFE_SHIM_RUNTIMES=str(runtimes), PSEUDOLIFE_SHIM_LAUNCHER=str(launcher))
    restart = [str(native), "extractor-shim", "restart-autostart", kind, "--name", registration, "--startup-timeout", "25"]

    def image(pid):
        if os.name == "nt":
            out = checked(["pwsh", "-NoProfile", "-Command", f"(Get-Process -Id {pid} -ErrorAction Stop).Path"], step="listener image")
            return Path(out.stdout.decode().strip())
        return Path(os.readlink(f"/proc/{pid}/exe"))

    # The launcher now starts the second runtime: the running shim is older.
    target.write_text(str(second))
    restarted = checked(restart, env=layout, step=f"{kind} restart onto the new runtime")
    lines = restarted.stdout.decode().strip().splitlines()
    assert len(lines) == 1 and f"restarted extractor shim '{registration}' on runtime 1.0.1; it answers on 127.0.0.1:{port} (pid " in lines[0], lines
    pid = int(lines[0].rsplit("(pid ", 1)[1].split(")")[0])
    assert image(pid).resolve() == second.resolve(), (image(pid), second)
    assert run.call(port, "GET", "/health")[0] == 200
    # A rerun on an up-to-date host changes nothing and says so.
    calls = len(run.journal_rows(journal))
    again = checked(restart, env=layout, step=f"{kind} rerun on the current runtime")
    assert again.stdout.decode().strip().splitlines() == [f"{kind}: extractor shim '{registration}' already runs runtime 1.0.1"], again.stdout
    assert len(run.journal_rows(journal)) == calls, "a current shim's provider was restarted"
    assert image(pid).resolve() == second.resolve(), "a current shim was replaced"
    if os.name != "nt":
        # A stopped registration is left alone.
        checked(["systemctl", "--user", "stop", registration], step=f"{kind} stop")
        wait_closed(port)
        idle = checked(restart, env=layout, step=f"{kind} restart of a stopped registration")
        assert "is not running, so it was left alone" in idle.stdout.decode(), idle.stdout
        assert invoke(["systemctl", "--user", "is-active", "--quiet", registration], step="still stopped").returncode != 0
        print(f"{kind}: restart onto the new runtime, quiet rerun and stopped registration passed", flush=True)
        return
    # Stopping the task ends only its PowerShell wrapper and leaves the shim
    # running (#2004): a shim Task Scheduler no longer records as the task's
    # is reported, never stopped, and the task is not started.
    quoted = registration.replace("'", "''")
    checked(["pwsh", "-NoProfile", "-Command", f"Stop-ScheduledTask -TaskPath '\\' -TaskName '{quoted}'"], step=f"{kind} task stop")
    state = ["pwsh", "-NoProfile", "-Command", f"(Get-ScheduledTask -TaskPath '\\' -TaskName '{quoted}').State"]
    deadline = time.monotonic() + 15
    while checked(state, step="task state").stdout.decode().strip() in ("Running", "Queued"):
        assert time.monotonic() < deadline, "the task did not stop"
        time.sleep(.2)
    with socket.socket() as probe:
        orphaned = probe.connect_ex(("127.0.0.1", port)) == 0
    left = checked(restart, env=layout, step=f"{kind} restart of a stopped task")
    line = left.stdout.decode().strip()
    assert checked(state, step="task state").stdout.decode().strip() not in ("Running", "Queued"), "a stopped task was started"
    if orphaned:
        assert f"'{registration}' is not running, but an extractor shim with its settings runs as pid " in line, line
        assert "so it was left alone" in line, line
        reported = int(line.split("runs as pid ", 1)[1].split()[0])
        assert run.call(port, "GET", "/health")[0] == 200, "a shim the task did not start was stopped"
        assert image(pid).resolve() == second.resolve(), "the orphaned shim was replaced"
        # Cleanup by PID: each process is proven this run's by its image,
        # this run's scratch launcher or runtime, and stopped with its children.
        stop = r'''
param($Ids, $Launcher, $Runtime)
$own = @($Launcher, $Runtime)
foreach ($id in $Ids -split ',') {
    $p = Get-CimInstance Win32_Process -Filter "ProcessId = $id"
    if ($p -and $p.ExecutablePath -in $own) { & taskkill.exe /PID $id /T /F | Out-Null }
}
'''
        script = launcher.with_name("stop-orphan.ps1")
        script.write_text(stop)
        checked(["pwsh", "-NoProfile", "-File", str(script), f"{reported},{pid}", str(launcher.resolve()), str(second.resolve())], step=f"{kind} stop the orphaned shim")
        wait_closed(port)
    else:
        assert "is not running, so it was left alone" in line, line
    print(f"{kind}: restart onto the new runtime, quiet rerun and stopped task ({'orphaned shim reported' if orphaned else 'no shim left'}) passed", flush=True)


def proof(binary, root, fixture, launcher_exe, provider, scenario="all", runtimes=None):
    windows = os.name == "nt"
    if windows and scenario in ("all", "controls"):
        from autostart_absence_controls import controls
        controls(sys.modules[__name__])
        wrapper_forwarding(root)
        for case in ("PasswordRollback", "LegacyMigration", "LegacyJuly", "LegacyDetached", "DelayedStop", "DelayedRemoval", "DeleteRetry", "DeleteFailure",
                     "StopTimeout", "RemovalTimeout", "ProcessExitRace", "ProcessStopFailure",
                     "ProcessIdentityChanged", "QueryInitialRetry", "QueryRollbackRetry", "QueryRemovalRetry", "QueryFailure",
                     "QueryAccessDenied", "QueryNamedAbsent", "DisabledReinstall", "QueryStopFailure", "QueryRemovalFailure",
                     "ForeignRemoval", "ForeignLegacy", "ForeignSibling", "ForeignUninstallLegacy", "ForeignNativeArguments",
                     "CustomLauncherRemoval", "RemoveAlone", "ForeignEncodedArguments", "ForeignNativeBasename", "DetachedClaude", "DetachedCodex",
                     "DetachedCodexCli", "LateLauncherChild", "ProcessExitWait", "ProcessExitTimeout", "ProcessQueryFailure",
                     "ProcessPidReused", "ProcessPinnedExitRace", "ProcessHandleIdentityChanged", "ProcessHandleFailure", "ProcessStartTimeFailure",
                     "InitialForeignTask", "DeleteReplacedTask", "TaskQueryFailure", "StopQueryFailure", "RemovalQueryFailure",
                     "RollbackQueryFailure", "TaskAbsent", "HistoricalTailBoundaries", "LateOldRuntimeRecorded", "LateLegacyUnseen", "LateLegacyKnown", "LateLegacyUnseenNoLauncher", "CimSnapshotFailure", "CimParentFailure", "ReplacementDuringStop", "LateCurrentRuntimeRecorded", "ReplacementBeforeRegister", "TaskAppearedBeforeRegister", "InstallUnverifiedPreflight", "InstallUnverifiedLate", "TaskRemovedBeforeRegister", "RemoveUnverifiedPreflight", "SiblingUnverifiedPreflight", "TaskRemovedDuringHealth",
                     "LockedReplace", "LockedLegacy", "LockedUnchanged", "LockedRemove", "LockedFollows", "LockedFollowsFails",
                     "LockedFollowsAfterUpdate", "LockedOtherUser", "OrphanedShim", "LockedFollowsReplaced", "LockedTriggerOther", "OrphanedPythonShim", "OrphanedShimFails"):
            checked(["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(Path(__file__).with_name("scheduler_failures.ps1")),
                     "-Source", str(run.ROOT / "rust/shim/src/extractor_shim/autostart.ps1"), "-Root", str(root), "-Case", case], step=case)
    if windows and scenario in ("all", "restart-controls"):
        # update's restart of a registered shim (restart-autostart), mocked.
        for case in ("RestartOlderRuntime", "RestartCurrent", "RestartNotRunning", "RestartForeignTask", "RestartExtraArguments",
                     "RestartNoAnswer", "RestartPortHeld", "RestartLocked", "RestartLockedSameUser", "RestartLockedUnresolved",
                     "RestartHandStarted", "RestartBesideHandStarted", "RestartDisabled", "RestartCheck", "RestartLateChild",
                     "RestartRootsUnreadable", "RestartReusedParent", "RestartRunningNoInstance", "RestartRootNotAction", "RestartInstanceChanged",
                     "RestartStopIgnored", "RestartOrphanAnswer", "RestartExitedReused",
                     "RestartWrapperReused", "RestartWrapperUnreadable", "RestartKillFails"):
            checked(["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(Path(__file__).with_name("scheduler_failures.ps1")),
                     "-Source", str(run.ROOT / "rust/shim/src/extractor_shim/autostart.ps1"), "-Root", str(root), "-Case", case], step=case)
    if scenario in ("controls", "restart-controls"):
        return
    if scenario == "restart" and runtimes is None:
        raise SystemExit("the restart scenario needs --runtimes")
    if not windows and scenario in ("all", "preflight"):
        checked(["bash", str(Path(__file__).with_name("autostart_rollback.sh"))], step="mocked enablement rollback")
    repo = root / "settings with spaces"
    repo.mkdir()
    bin_dir = root / "bin"
    bin_dir.mkdir()
    native = bin_dir / ("pseudolife-mcp.exe" if windows else "pseudolife-mcp")
    shutil.copy2(binary, native)
    launcher = bin_dir / ("launcher.exe" if windows else "launcher")
    shutil.copy2(launcher_exe, launcher)
    launcher.with_suffix(".target").write_text(str(native))
    env = os.environ.copy()
    # Linux proves the scheduler need not inherit the installer's cache override.
    # Windows resolves a known folder; LOCALAPPDATA is not a cache override there.
    if not windows:
        env["XDG_CACHE_HOME"] = str(root / "installer cache")
    # Registration is real, but providers are always pinned to the fixture.
    env["PATH"] = str(bin_dir) + os.pathsep + env["PATH"]
    for k in list(env):
        if k.startswith(("PSEUDOLIFE_", "CLAUDE_", "CODEX_")) or k in ("CLAUDECODE", "ANTHROPIC_API_KEY", "OPENAI_API_KEY"):
            env.pop(k)
    if not windows:
        (bin_dir / "ip").write_text("#!/bin/sh\nprintf '    inet 127.0.0.1/8 scope host docker0\\n'\n")
        (bin_dir / "ip").chmod(0o700)
    for kind in (provider,):
        token = "r6-" + uuid.uuid4().hex[:12] + "-" + kind
        plan, journal = root / f"{kind}-plan.json", root / f"{kind}-journal.jsonl"
        plan.write_text(json.dumps(run.canned(kind, "OK")))
        stub_source = "import os\nos.environ['R6_PLAN']=" + repr(str(plan)) + "\nos.environ['R6_JOURNAL']=" + repr(str(journal)) + "\n" + run.STUB
        cli = bin_dir / (kind + (".exe" if windows else ""))
        if windows:
            shutil.copyfile(fixture, cli)
            script = bin_dir / f"{kind}-stub.py"
            script.write_text(stub_source)
            cli.with_suffix(".python").write_text(sys.executable)
            cli.with_suffix(".script").write_text(str(script))
        else:
            cli.write_text(f"#!{sys.executable}\n" + stub_source)
            cli.chmod(0o700)
        if windows and scenario in ("all", "preflight"):
            legacy_windows(native, root, kind, cli, env)
        port = run.unused_port()
        model = "claude-future" if kind == "claude" else "gpt-future"
        registration = token if windows else token + ".service"
        entry = native if kind == "claude" and scenario != "restart" else launcher
        args = [str(entry), "extractor-shim", "install-autostart", kind, "--native-exe", str(entry),
                "--env-file", str(repo / "stable config.env"), "--name", registration,
                "--cli", str(cli), "--host", "127.0.0.1", "--port", str(port),
                "--log", str(root / f"{kind}.log"), "--startup-timeout", "25"]
        if windows:
            args += ["--task-logon-type", "S4U"]
        model_flag = "--model"
        try:
            config_file = repo / "stable config.env"
            if scenario == "restart":
                restart_proof(native, launcher, runtimes, kind, registration, args, env, port, journal)
                return
            if scenario in ("all", "preflight"):
                # A Python shim from another checkout on this port is not ours to
                # replace, even though its basename and provider match.
                with run.server(None, kind, root / (kind + "-foreign"), run.canned(kind, "OK")) as (foreign_port, _, _, foreign, _):
                    foreign_args = list(args)
                    foreign_args[foreign_args.index("--port") + 1] = str(foreign_port)
                    refused = invoke(foreign_args, env=env, step=f"{kind} foreign checkout refusal")
                    assert refused.returncode != 0 and b"another process" in refused.stdout + refused.stderr, refused
                    if windows:
                        detail = refused.stdout + refused.stderr
                        assert b"image:" in detail and b"command:" in detail and f"{kind}_shim.py".encode() in detail, detail
                    assert foreign.poll() is None and run.call(foreign_port, "GET", "/health")[0] == 200, "foreign shim was stopped"
                with socket.socket() as blocker:
                    blocker.bind(("127.0.0.1", port))
                    blocker.listen()
                    refused = invoke(args, env=env, step=f"{kind} occupied port refusal")
                    assert refused.returncode != 0 and b"another process" in refused.stdout + refused.stderr
                    assert not (repo / "stable config.env").exists() or kind == "codex"
                if kind == "claude":
                    config_file.write_bytes(b"")
                previous = config_file.read_bytes() if config_file.exists() else None
                plan.write_text(json.dumps({"rc": 1, "stderr": "fixture provider unavailable"}))
                unhealthy = invoke(args + ["--startup-timeout", "2"], env=env, step=f"{kind} failed install rollback")
                assert unhealthy.returncode != 0 and b"health check" in unhealthy.stdout + unhealthy.stderr, unhealthy
                wait_closed(port)
                assert (config_file.read_bytes() if config_file.exists() else None) == previous, "failed install did not restore config"
                if windows:
                    windows_assert_task_absent(token)
                else:
                    unit_dir = Path(os.environ.get("XDG_CONFIG_HOME", str(Path.home() / ".config"))) / "systemd/user"
                    assert not (unit_dir / registration).exists(), "failed install left a registration"
                plan.write_text(json.dumps(run.canned(kind, "OK")))
                if scenario == "preflight":
                    print(f"{kind}: foreign refusal and failed-install rollback passed", flush=True)
                    return
            if scenario == "lifecycle" and kind == "claude":
                config_file.write_bytes(b"")
            print(f"{kind}: registering owned fixture {token}", flush=True)
            checked(args, env=env, step=f"{kind} initial install")
            status, body = run.call(port, "POST", "/chat/completions", {})
            assert status == 200, (status, body)
            assert Path(run.journal_rows(journal)[-1]["cwd"]).resolve() == repo.resolve()
            initial_calls = len(run.journal_rows(journal))
            repeated = checked(args, env=env, step=f"{kind} unchanged reinstall")
            # A rerun on a set-up host changes nothing; the Windows script
            # says so in one line, the systemd one stays silent.
            expected = [f"Native {kind} shim autostart '{token}' is already registered and serving these settings on port {port}; nothing changed."] if windows else []
            assert repeated.stdout.decode().strip().splitlines() == expected, repeated.stdout
            assert len(run.journal_rows(journal)) == initial_calls, "unchanged install restarted its provider"
            if windows:
                checked(["pwsh", "-NoProfile", "-Command",
                         f"Disable-ScheduledTask -TaskName '{token}' -ErrorAction Stop | Out-Null"], step=f"{kind} disable healthy task")
                reenabled = checked(args, env=env, step=f"{kind} re-enable healthy task")
                assert reenabled.stdout.decode().strip().splitlines() == [
                    f"Native {kind} shim autostart '{token}' was disabled and is enabled again; it already serves these settings on port {port}."
                ], reenabled.stdout
                checked(["pwsh", "-NoProfile", "-Command", WINDOWS_TASK_ABSENCE +
                         f"\nif (-not (Get-FixtureTask '{token}').Settings.Enabled) {{ throw 'task remains disabled' }}"],
                        step=f"{kind} enabled registration")
                assert len(run.journal_rows(journal)) == initial_calls, "re-enabling restarted its provider"
            with config_file.open("a") as settings:
                settings.write("\nUNRELATED_PASSWORD=synthetic-only\n")
            unrelated = checked(args, env=env, step=f"{kind} unrelated setting")
            assert unrelated.stdout.decode().strip().splitlines() == expected, ("unrelated setting forced reinstall", unrelated.stdout)
            assert len(run.journal_rows(journal)) == initial_calls, "unrelated settings restarted its provider"
            if not windows:
                checked(["systemctl", "--user", "disable", registration])
                checked(args, env=env)
                checked(["systemctl", "--user", "is-enabled", "--quiet", registration])
                assert len(run.journal_rows(journal)) == initial_calls, "re-enabling restarted its provider"
            # The settings block's first line names how to apply an edit
            # (config.rs): on Linux the unit's restart, on Windows the
            # registration's own rerun, which this runs exactly as written.
            # Either must bring up a shim on the edited settings and keep the
            # log the registration chose.
            restarted = model + "-restart"
            checked([str(native), "extractor-shim", "config", kind, "--env-file", str(config_file), "--model", restarted], env=env)
            settings_lines = config_file.read_text(encoding="utf-8").splitlines()
            log_line = [line for line in settings_lines if line.startswith(f"PSEUDOLIFE_{kind.upper()}_SHIM_LOG=")]
            if windows:
                prefix = ("# >>> pseudolife shim autostart (edit values here, then, while the scheduled task "
                          f"'{token}' is registered, run in PowerShell: ")
                suffix = ") >>>"
                rerun = [line[len(prefix):-len(suffix)] for line in settings_lines if line.startswith(prefix) and line.endswith(suffix)]
                assert len(rerun) == 1, settings_lines
                assert f"--name '{token}'" in rerun[0] and "--task-logon-type S4U" in rerun[0], rerun[0]
                # Windows PowerShell, as typed: the encoded form passes the
                # text unchanged, without a second layer of quoting.
                encoded = base64.b64encode(rerun[0].encode("utf-16-le")).decode()
                checked(["powershell.exe", "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded], env=env,
                        step=f"{kind} named rerun")
            else:
                checked(["systemctl", "--user", "restart", registration], step=f"{kind} named restart")
            deadline, served = time.monotonic() + 30, None
            while time.monotonic() < deadline:
                with contextlib.suppress(Exception):  # not serving yet, or mid-restart
                    served = json.loads(run.call(port, "GET", "/models")[1])["data"][0]["id"]
                if served == restarted:
                    break
                time.sleep(0.5)
            assert served == restarted, f"{kind}: the step the settings name did not apply the edit (serving {served})"
            assert [line for line in config_file.read_text(encoding="utf-8").splitlines()
                    if line.startswith(f"PSEUDOLIFE_{kind.upper()}_SHIM_LOG=")] == log_line, "the step reset the configured log"
            # Config was edited before the reinstall, so comparing disk with
            # itself would incorrectly keep the old running process.
            checked([str(native), "extractor-shim", "config", kind, "--env-file", str(config_file), "--model", model], env=env)
            assert json.loads(run.call(port, "GET", "/models")[1])["data"][0]["id"] != model
            checked(args, env=env, step=f"{kind} config reload")
            assert json.loads(run.call(port, "GET", "/models")[1])["data"][0]["id"] == model
            assert len(run.journal_rows(journal)) > initial_calls, "edited config did not restart its provider"
            # A failed replacement must restore the previous registration and
            # settings, then restart its still-working provider.
            broken_cli = bin_dir / (kind + ("-broken.exe" if windows else "-broken"))
            if windows:
                shutil.copyfile(fixture, broken_cli)
                broken_script = bin_dir / f"{kind}-broken.py"
                broken_script.write_text("raise SystemExit(1)\n")
                broken_cli.with_suffix(".python").write_text(sys.executable)
                broken_cli.with_suffix(".script").write_text(str(broken_script))
            else:
                broken_cli.write_text(f"#!{sys.executable}\nraise SystemExit(1)\n")
                broken_cli.chmod(0o700)
            previous = config_file.read_bytes()
            if not windows:
                checked(["systemctl", "--user", "disable", registration], step=f"{kind} disable before failed replacement")
            unhealthy = invoke(args + ["--cli", str(broken_cli), "--startup-timeout", "2"], env=env, step=f"{kind} failed replacement rollback")
            assert unhealthy.returncode != 0 and b"health check" in unhealthy.stdout + unhealthy.stderr, unhealthy
            assert config_file.read_bytes() == previous, "failed replacement did not restore config"
            if not windows:
                enabled = invoke(["systemctl", "--user", "is-enabled", registration], step=f"{kind} rolled-back enablement")
                assert enabled.returncode != 0 and enabled.stdout.strip() == b"disabled", "failed replacement enabled a disabled unit"
            deadline = time.monotonic() + 25
            while True:
                try:
                    if run.call(port, "GET", "/health")[0] == 200:
                        break
                except OSError:
                    pass
                assert time.monotonic() < deadline, "previous registration was not restarted"
                time.sleep(.1)
            restored = checked(args, env=env, step=f"{kind} restored registration")
            assert restored.stdout.decode().strip().splitlines() == expected, ("restored registration differs from the original", restored.stdout)
            model += "-next"
            checked(args + [model_flag, model], env=env, step=f"{kind} final replacement")
            status, body = run.call(port, "GET", "/models")
            assert status == 200 and json.loads(body)["data"][0]["id"] == model
            assert len(run.journal_rows(journal)) > initial_calls, "replacement never warmed the new process"
            status, body = run.call(port, "POST", "/chat/completions", {"messages": [{"role": "user", "content": "proof"}]})
            assert status == 200 and json.loads(body)["model"] == model
            print(f"{kind}: quiet rerun, config reload, replacement rollback and completion passed", flush=True)
        except Exception:
            if windows:
                diagnostic = subprocess.run(["pwsh", "-NoProfile", "-Command", f"(Get-ScheduledTaskInfo -TaskName '{token}').LastTaskResult"], capture_output=True)
                print("fixture task LastTaskResult:", diagnostic.stdout.decode(errors="replace"), flush=True)
            log = root / f"{kind}.log"
            print("fixture log:", log.read_text(errors="replace") if log.exists() else "no log", flush=True)
            raise
        finally:
            try:
                checked([str(native), "extractor-shim", "uninstall-autostart", kind, "--name", registration], env=env, step=f"{kind} uninstall")
                wait_closed(port)
            finally:
                if windows:
                    windows_cleanup(token, native, repo)
                else:
                    subprocess.run(["systemctl", "--user", "disable", "--now", token + ".service"], capture_output=True)
                    unit_dir = Path(os.environ.get("XDG_CONFIG_HOME", str(Path.home() / ".config"))) / "systemd/user"
                    (unit_dir / (token + ".service")).unlink(missing_ok=True)
                    checked(["systemctl", "--user", "daemon-reload"])
            print(f"{kind}: owned registration removed", flush=True)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", required=True, type=Path)
    p.add_argument("--stub-exe", required=True, type=Path)
    p.add_argument("--launcher-exe", required=True, type=Path)
    p.add_argument("--provider", required=True, choices=("claude", "codex"))
    p.add_argument("--scenario", choices=("all", "controls", "restart-controls", "preflight", "lifecycle", "restart"), default="all")
    p.add_argument("--runtimes", type=Path, help="restart: a runtimes directory holding runtimes 000001 and 000002")
    args = p.parse_args()
    allowed = os.environ.get("PSEUDOLIFE_TEST_REAL_AUTOSTART") == "1" or (
        os.environ.get("GITHUB_ACTIONS") == "true" and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted")
    if not allowed and args.scenario not in ("controls", "restart-controls"):
        p.error("real autostart proof requires PSEUDOLIFE_TEST_REAL_AUTOSTART=1 on a designated dev machine")
    with tempfile.TemporaryDirectory(prefix="r6-autostart-") as directory:
        root = Path(directory)
        if os.name == "nt":
            kernel = ctypes.WinDLL("kernel32", use_last_error=True)
            kernel.GetShortPathNameW.argtypes = [ctypes.c_wchar_p, ctypes.c_wchar_p, ctypes.c_uint32]
            kernel.GetShortPathNameW.restype = ctypes.c_uint32
            size = kernel.GetShortPathNameW(str(root), None, 0)
            if not size:
                raise ctypes.WinError(ctypes.get_last_error())
            short = ctypes.create_unicode_buffer(size)
            length = kernel.GetShortPathNameW(str(root), short, size)
            assert 0 < length < size, "short-path fixture lookup failed"
            root = Path(short.value)
            assert root.samefile(directory)
            print(f"short-path alias available: {str(root).lower() != str(root.resolve()).lower()}", flush=True)
        proof(args.binary.resolve(), root, args.stub_exe.resolve(strict=True),
              args.launcher_exe.resolve(strict=True), args.provider, args.scenario,
              args.runtimes.resolve(strict=True) if args.runtimes else None)


if __name__ == "__main__":
    main()
