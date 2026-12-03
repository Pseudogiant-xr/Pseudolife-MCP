"""Installer contract for ``ops/install-worktree-retention.ps1``.

Same harness as ``test_ops_install_cache_retention.py``: drive the real
script under pwsh with the ScheduledTasks cmdlets stubbed as global
functions, so the registration is pinned without touching the host's task
store. The script is copied into a temp git checkout, because it refuses to
register from a linked worktree (which the task itself would later remove).
"""

from __future__ import annotations

import base64
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]
PWSH = shutil.which("pwsh")

pytestmark = pytest.mark.skipif(PWSH is None, reason="pwsh not on PATH")

_STUBS = """
function global:Get-ScheduledTask {
    param([string]$TaskName, [Parameter(ValueFromRemainingArguments = $true)]$Rest)
    if ($env:INSTALL_TEST_EXISTING) {
        return [pscustomobject]@{ TaskName = $TaskName; Description = $env:INSTALL_TEST_EXISTING }
    }
    return $null
}
function global:Unregister-ScheduledTask {
    param([string]$TaskName, [Parameter(ValueFromRemainingArguments = $true)]$Rest)
    'unregistered' | Set-Content -Path $env:INSTALL_TEST_LOG -Encoding utf8
}
function global:New-ScheduledTaskAction {
    param([string]$Execute, [string]$Argument,
          [Parameter(ValueFromRemainingArguments = $true)]$Rest)
    [pscustomobject]@{ Execute = $Execute; Argument = $Argument }
}
function global:New-ScheduledTaskTrigger {
    param([switch]$Weekly, $DaysOfWeek, $At,
          [Parameter(ValueFromRemainingArguments = $true)]$Rest)
    [pscustomobject]@{ DaysOfWeek = "$DaysOfWeek"; At = "$At" }
}
function global:New-ScheduledTaskSettingsSet {
    param([Parameter(ValueFromRemainingArguments = $true)]$Rest)
    [pscustomobject]@{}
}
function global:Register-ScheduledTask {
    param([string]$TaskName, $Action, $Trigger, $Settings, [switch]$Force,
          [string]$Description,
          [Parameter(ValueFromRemainingArguments = $true)]$Rest)
    @{ TaskName = $TaskName; Execute = $Action.Execute; Argument = $Action.Argument;
       Description = $Description; Days = $Trigger.DaysOfWeek; At = $Trigger.At } |
        ConvertTo-Json | Set-Content -Path $env:INSTALL_TEST_LOG -Encoding utf8
    [pscustomobject]@{ TaskName = $TaskName }
}
"""


def _git(cwd: Path, *args: str) -> None:
    subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True)


@pytest.fixture
def checkout(tmp_path):
    """A main checkout holding copies of the installer and the script."""
    repo = tmp_path / "checkout"
    (repo / "ops").mkdir(parents=True)
    _git(repo, "init", "-q")
    for name in ("install-worktree-retention.ps1", "prune_worktrees.py"):
        shutil.copy2(REPO / "ops" / name, repo / "ops" / name)
    return repo


def _run(tmp_path: Path, checkout: Path, *args: str, existing: str = "", pre: str = ""):
    """``pre`` is driver code run before the installer, in its process."""
    log = tmp_path / "registered.json"
    log.unlink(missing_ok=True)
    driver = tmp_path / "driver.ps1"
    script = checkout / "ops" / "install-worktree-retention.ps1"
    driver.write_text(f"{_STUBS}\n{pre}\n& '{script}' {' '.join(args)}\nexit $LASTEXITCODE\n",
                      encoding="utf-8")
    home = tmp_path / "home"
    home.mkdir(exist_ok=True)
    env = {**os.environ, "INSTALL_TEST_LOG": str(log), "INSTALL_TEST_EXISTING": existing,
           "USERPROFILE": str(home), "HOME": str(home)}
    proc = subprocess.run([PWSH, "-NoProfile", "-File", str(driver)],
                          capture_output=True, text=True, timeout=120, env=env)
    text = log.read_text(encoding="utf-8-sig") if log.exists() else ""
    registered = json.loads(text) if text.strip().startswith("{") else text.strip() or None
    return proc, registered


def test_registers_absolute_pwsh_running_the_script_with_apply(tmp_path, checkout):
    proc, registered = _run(tmp_path, checkout, "-Python", f"'{sys.executable}'")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert isinstance(registered, dict), proc.stdout + proc.stderr
    assert registered["TaskName"] == "Pseudolife-MCP worktree retention"
    assert Path(registered["Execute"]).is_absolute()
    assert Path(registered["Execute"]).exists()
    encoded = registered["Argument"].split("-EncodedCommand ", 1)[1].split()[0]
    inner = base64.b64decode(encoded).decode("utf-16-le")
    assert str(checkout / "ops" / "prune_worktrees.py") in inner
    assert "--apply" in inner
    assert "--mine" not in inner
    assert os.path.normcase(sys.executable) in os.path.normcase(inner)
    assert "No roots configured yet" in proc.stdout


def test_rerun_with_nothing_changed_is_quiet(tmp_path, checkout):
    first, registered = _run(tmp_path, checkout, "-Python", f"'{sys.executable}'")
    assert first.returncode == 0 and isinstance(registered, dict)
    again, second = _run(tmp_path, checkout, "-Python", f"'{sys.executable}'",
                         existing=registered["Description"])
    assert again.returncode == 0, again.stdout + again.stderr
    assert second is None, "a rerun with nothing changed must not re-register"
    assert "nothing changed" in again.stdout
    assert len(again.stdout.strip().splitlines()) == 1


def test_changed_schedule_re_registers(tmp_path, checkout):
    _, registered = _run(tmp_path, checkout, "-Python", f"'{sys.executable}'")
    proc, second = _run(tmp_path, checkout, "-Python", f"'{sys.executable}'",
                        "-DayOfWeek", "Wednesday", existing=registered["Description"])
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert isinstance(second, dict) and second["Days"] == "Wednesday"


def test_refuses_to_register_from_a_linked_worktree(tmp_path, checkout):
    (checkout / "f.txt").write_text("x", encoding="utf-8")
    _git(checkout, "add", "-A")
    _git(checkout, "-c", "user.name=t", "-c", "user.email=t@example.com",
         "commit", "-qm", "init")
    linked = tmp_path / "linked"
    _git(checkout, "worktree", "add", "-q", str(linked))
    proc, registered = _run(tmp_path, linked, "-Python", f"'{sys.executable}'")
    assert proc.returncode != 0
    assert registered is None
    assert "linked git worktree" in proc.stdout
    assert "Nothing was registered" in proc.stdout


def test_refuses_without_a_usable_python(tmp_path, checkout):
    proc, registered = _run(tmp_path, checkout, "-Python", f"'{tmp_path / 'nope.exe'}'")
    assert proc.returncode != 0
    assert registered is None
    assert "-Python" in proc.stdout


def test_unregister(tmp_path, checkout):
    proc, registered = _run(tmp_path, checkout, "-Unregister", existing="x")
    assert proc.returncode == 0, proc.stderr
    assert registered == "unregistered"
    proc, registered = _run(tmp_path, checkout, "-Unregister")
    assert proc.returncode == 0
    assert registered is None
    assert "already not registered" in proc.stdout


# A Store install's Get-Command result: the versioned package directory.
_STORE_PWSH = (r"C:\Program Files\WindowsApps"
               r"\Microsoft.PowerShell_7.6.5.0_x64__8wekyb3d8bbwe\pwsh.exe")


def _pwsh_lookup(found_at: str, program_files: Path, local_app_data: Path) -> str:
    """Driver code that makes Get-Command name a pwsh at ``found_at`` (which
    may not exist) and points the MSI and Store-alias lookups into
    ``tmp_path``. ``ProgramFiles`` is set in the driver because Windows sets
    it afresh in every new process, whatever the parent passed. Python is
    passed with ``-Python``, so the stub never answers for it."""
    return f"""
$env:ProgramFiles = '{program_files}'
$env:LOCALAPPDATA = '{local_app_data}'
function global:Get-Command {{
    [CmdletBinding()]
    param([Parameter(Position = 0)]$Name, $CommandType,
          [Parameter(ValueFromRemainingArguments = $true)]$Rest)
    if ($Name -in @('pwsh', 'pwsh.exe')) {{
        return [pscustomobject]@{{ Source = '{found_at}' }}
    }}
    Microsoft.PowerShell.Core\\Get-Command @PSBoundParameters
}}
"""


def test_the_msi_pwsh_wins_over_the_store_alias(tmp_path, checkout):
    """#1659: the Store alias leaves with the Store package, so a host that
    moves PowerShell 7 to the MSI install keeps a task that shows Ready and
    fails every run with 0x80070002. The MSI path stays the same across
    every 7.x update, so it wins when it exists."""
    program_files = tmp_path / "ProgramFiles"
    msi = program_files / "PowerShell" / "7" / "pwsh.exe"
    msi.parent.mkdir(parents=True)
    msi.write_bytes(b"")
    local = tmp_path / "LocalAppData"
    alias = local / "Microsoft" / "WindowsApps" / "pwsh.exe"
    alias.parent.mkdir(parents=True)
    alias.write_bytes(b"")
    proc, registered = _run(tmp_path, checkout, "-Python", f"'{sys.executable}'",
                            pre=_pwsh_lookup(_STORE_PWSH, program_files, local))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert isinstance(registered, dict), proc.stdout + proc.stderr
    assert os.path.normcase(registered["Execute"]) == os.path.normcase(str(msi))


def test_a_store_only_install_registers_the_stable_alias(tmp_path, checkout):
    """With no MSI install, a Store install's versioned package directory
    changes on every Store update; the per-user app-execution alias is the
    stable spelling of the same executable."""
    no_msi = tmp_path / "NoProgramFiles"
    no_msi.mkdir()
    local = tmp_path / "LocalAppData"
    alias = local / "Microsoft" / "WindowsApps" / "pwsh.exe"
    alias.parent.mkdir(parents=True)
    alias.write_bytes(b"")
    proc, registered = _run(tmp_path, checkout, "-Python", f"'{sys.executable}'",
                            pre=_pwsh_lookup(_STORE_PWSH, no_msi, local))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert isinstance(registered, dict), proc.stdout + proc.stderr
    assert os.path.normcase(registered["Execute"]) == os.path.normcase(str(alias))


def test_a_host_whose_registered_pwsh_moved_is_re_registered(tmp_path, checkout):
    """The repair path for a host that already holds the broken task: a
    rerun whose resolved pwsh differs from the registered one is not
    "nothing changed", it re-registers with the path that exists."""
    local = tmp_path / "LocalAppData"
    alias = local / "Microsoft" / "WindowsApps" / "pwsh.exe"
    alias.parent.mkdir(parents=True)
    alias.write_bytes(b"")
    no_msi = tmp_path / "NoProgramFiles"
    no_msi.mkdir()
    _, before = _run(tmp_path, checkout, "-Python", f"'{sys.executable}'",
                     pre=_pwsh_lookup(str(alias), no_msi, local))
    assert isinstance(before, dict) and before["Execute"] == str(alias), before
    alias.unlink()
    program_files = tmp_path / "ProgramFiles"
    msi = program_files / "PowerShell" / "7" / "pwsh.exe"
    msi.parent.mkdir(parents=True)
    msi.write_bytes(b"")
    proc, after = _run(tmp_path, checkout, "-Python", f"'{sys.executable}'",
                       existing=before["Description"],
                       pre=_pwsh_lookup(_STORE_PWSH, program_files, local))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert isinstance(after, dict), "the rerun kept the task whose pwsh is gone"
    assert os.path.normcase(after["Execute"]) == os.path.normcase(str(msi))


def test_a_pwsh_that_does_not_exist_is_refused_and_nothing_registered(tmp_path, checkout):
    """A registration whose executable is missing fails every run with
    0x80070002 and nothing else to see: refuse, name the path and the fix,
    register nothing."""
    empty = tmp_path / "empty"
    empty.mkdir()
    missing = str(tmp_path / "gone" / "pwsh.exe")
    proc, registered = _run(tmp_path, checkout, "-Python", f"'{sys.executable}'",
                            pre=_pwsh_lookup(missing, empty, empty))
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert registered is None, f"registered a missing pwsh: {registered}"
    out = " ".join(proc.stdout.split())
    assert "Refusing" in out and missing in out, out
    assert "Nothing was registered" in out and "Install PowerShell 7" in out, out
