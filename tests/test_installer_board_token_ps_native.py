"""The agent board's bearer token in the native installer (ops/install-native.ps1):
the PowerShell twin of tests/test_installer_board_token_native.py.

Blocks run extracted from ops/install-native.ps1 by pwsh in a disposable home.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import re
import shutil
import subprocess

import pytest

from tests.native_helper_standin import docker_with_the_daemon, skip_if_a_step_was_not_built
from tests import native_client_stub as native_stub

from tests.client_credentials_fixture import read_token
from tests.installer_fragments import _between, _marker_block
from tests.test_installer_board_token_native import stored_token
from tests.test_installer_existing_upgrade_native import _fixture_env


ROOT = Path(__file__).resolve().parents[1]


INSTALL = "ops/install-native.ps1"


def _block(name: str) -> str:
    text = (ROOT / "ops" / "install-native.ps1").read_text(encoding="utf-8")
    assert f"# >>> {name} >>>\n" in text, f"install-native.ps1 has no '{name}' marker block"
    return text.split(f"# >>> {name} >>>\n", 1)[1].split(f"# <<< {name} <<<", 1)[0]


def _function(name: str) -> str:
    return _between(INSTALL, f"function {name}", "\n}\n") + "\n}"


def _q(value: str | Path) -> str:
    return str(value).replace("'", "''")


class _PowerShell:
    """A disposable home, and pwsh running install-native.ps1 fragments in it."""

    def __init__(self, tmp_path: Path):
        pwsh = shutil.which("pwsh")
        if not pwsh:
            pytest.skip("PowerShell 7 (pwsh) is unavailable")
        self.pwsh = pwsh
        self.tmp = tmp_path
        self.env = _fixture_env(tmp_path / "env") | docker_with_the_daemon(tmp_path / "docker")
        self.home = Path(self.env["HOME"])

    def run(self, body: str, *, extra_env: dict[str, str] | None = None,
            ) -> subprocess.CompletedProcess[str]:
        prelude = (
            "$ErrorActionPreference = 'Stop'\n"
            f"$repo = '{_q(ROOT)}'\n"
            + native_stub.HELPER_PS
            + "function Step($message) { Write-Output \"STEP: $message\" }\n"
            + _function("Get-HelperStatus($output)") + "\n"
        )
        script = self.tmp / "run.ps1"
        script.write_text(prelude + body, encoding="utf-8")
        env = dict(self.env)
        env.update(extra_env or {})
        return skip_if_a_step_was_not_built(subprocess.run(
            [self.pwsh, "-NoProfile", "-NonInteractive", "-File", str(script)],
            capture_output=True, text=True, timeout=120, env=env, check=False))


def _output(proc: subprocess.CompletedProcess[str]) -> str:
    return proc.stdout + proc.stderr


def _mint(ps: _PowerShell, env_file: Path, *, no_token: bool = False,
          transport: str = "shim", helper: str = ""):
    """``helper``: a test-local ``Invoke-NativeHelper`` that replaces the
    stand-in, for a native mint step that fails."""
    stub = helper + _function("Get-EnvValue($name)") + "\n"
    return ps.run(
        f"$envFile = '{_q(env_file)}'\n"
        f"$NoToken = [switch]${'true' if no_token else 'false'}\n"
        f"$Transport = '{transport}'\n"
        + stub + _block("mint token")
        + "\nWrite-Output \"TOKEN_STATE=$tokenState\"\n")


def _minted(env_file: Path) -> list[str]:
    return re.findall(r"(?m)^PSEUDOLIFE_MCP_TOKEN=(\S+)\r?$",
                      env_file.read_text(encoding="utf-8"))


@pytest.mark.parametrize("no_token,transport", [
    (False, "http"),
    (False, "shim"),
    (True, "shim"),
])
def test_an_existing_token_is_reported_present_whatever_else_holds(tmp_path, no_token,
                                                                   transport):
    """The daemon is gated by a token already in ops/.env whether or not
    this run could have minted one (final review, 2026-09-28)."""
    ps = _PowerShell(tmp_path)
    env_file = tmp_path / ".env"
    env_file.write_text("PSEUDOLIFE_MCP_TOKEN=fixture-existing\n", encoding="utf-8")
    proc = _mint(ps, env_file, no_token=no_token, transport=transport)
    assert proc.returncode == 0, _output(proc)
    assert "TOKEN_STATE=present" in proc.stdout
    assert "fixture-existing" not in _output(proc)


def test_default_install_mints_a_token_and_never_prints_it(tmp_path):
    ps = _PowerShell(tmp_path)
    env_file = tmp_path / ".env"
    env_file.write_text("#PSEUDOLIFE_MCP_TOKEN=\n", encoding="utf-8")
    proc = _mint(ps, env_file)
    assert proc.returncode == 0, _output(proc)
    [token] = _minted(env_file)
    assert "TOKEN_STATE=minted" in proc.stdout
    assert "Minted a bearer token" in proc.stdout
    assert token not in _output(proc)
    again = _mint(ps, env_file)
    assert again.returncode == 0, _output(again)
    assert "TOKEN_STATE=present" in again.stdout
    assert _minted(env_file) == [token]


@pytest.mark.parametrize("no_token,transport,state", [
    (True, "shim", "opted-out"),
    (False, "http", "http"),
])
def test_open_loopback_installs_mint_nothing(tmp_path, no_token, transport, state):
    ps = _PowerShell(tmp_path)
    env_file = tmp_path / ".env"
    env_file.write_text("#PSEUDOLIFE_MCP_TOKEN=\n", encoding="utf-8")
    proc = _mint(ps, env_file, no_token=no_token, transport=transport)
    assert proc.returncode == 0, _output(proc)
    assert f"TOKEN_STATE={state}" in proc.stdout
    assert _minted(env_file) == []


def test_no_token_switch_is_a_documented_parameter():
    text = (ROOT / INSTALL).read_text(encoding="utf-8")
    params = text.split("param(", 1)[1].split("\n)\n", 1)[0]
    assert "[switch]$NoToken" in params
    header = text.split("param(", 1)[0]
    assert re.search(r"(?m)^#\s+.*-NoToken\s", header)


def test_a_failed_mint_step_leaves_the_board_off_and_says_so(tmp_path):
    # The native mint step answers without a status: nothing is minted, and
    # the warning names the manual fix.
    ps = _PowerShell(tmp_path)
    env_file = tmp_path / ".env"
    env_file.write_text("#PSEUDOLIFE_MCP_TOKEN=\n", encoding="utf-8")
    proc = _mint(ps, env_file, helper=(
        "function Invoke-NativeHelper { $global:LASTEXITCODE = 1; 'mint failed' }\n"))
    assert proc.returncode == 0, _output(proc)
    assert _minted(env_file) == []
    assert "TOKEN_STATE=failed" in proc.stdout
    assert "Could not mint a bearer token" in _output(proc)


def _client_files(ps: _PowerShell, env_file: Path, clients: list[str], *, hook: str = "",
                  extra_env: dict[str, str] | None = None):
    getters = "\n".join(_function(name) for name in (
        "Get-EnvValue($name)", "Get-DesktopTokenSource", "Get-DesktopTokensSource"))
    client_list = ", ".join(f"'{client}'" for client in clients)
    return ps.run(
        f"$envFile = '{_q(env_file)}'\n$clients = @({client_list})\n$Transport = 'shim'\n"
        f"$hookState = @{{ claude = '{hook}' }}\n" + getters + "\n"
        + _block("client registration state") + _block("client token files")
        + "\nWrite-Output \"CLAUDE=$claudeTokenFile\"\nWrite-Output \"GEMINI=$geminiTokenFile\"\n"
        + "Write-Output \"LEFT=$env:PSEUDOLIFE_INSTALLER_TOKEN$env:PSEUDOLIFE_INSTALLER_TOKENS\"\n",
        extra_env=extra_env)


def test_claude_and_gemini_get_owner_only_token_files(tmp_path):
    ps = _PowerShell(tmp_path)
    env_file = tmp_path / ".env"
    env_file.write_text("PSEUDOLIFE_MCP_TOKEN=fixture-singular\n", encoding="utf-8")
    proc = _client_files(ps, env_file, ["claude", "gemini"])
    assert proc.returncode == 0, _output(proc)
    assert "fixture-singular" not in _output(proc)
    assert re.search(r"(?m)^LEFT=\r?$", proc.stdout)
    for principal in ("claude-code", "gemini"):
        target = stored_token(ps.home, principal)
        assert read_token(target) == "fixture-singular"
        assert f"{'CLAUDE' if principal == 'claude-code' else 'GEMINI'}={target}" in proc.stdout


@pytest.mark.parametrize("transport,answer,shown", [
    ("shim", "'One.'; 'Two.'", ["STEP One.", "STEP Two."]),
    ("shim", "", []),
    # A client that fails never fails the install.
    ("shim", "if ($PSNativeCommandUseErrorActionPreference) { throw 'promoted' }; "
             "$global:LASTEXITCODE = 1", []),
    ("http", "'never'", []),
], ids=["lines", "nothing", "failure", "http"])
def test_the_logins_step_prints_one_line_for_each_app(tmp_path, transport, answer, shown):
    ps = _PowerShell(tmp_path)
    proc = ps.run(
        f"$Transport = '{transport}'; $script:shimInstallPath = 'fixture'\n"
        "$PSNativeCommandUseErrorActionPreference = $true\n"
        "function Step($text) { Write-Output \"STEP $text\" }\n"
        "function Invoke-NativeHelper { if (\"$args\" -ne 'app-logins') { throw 'step' }; "
        + answer + " }\n" + _block("app logins") + "Write-Output 'NEXT'\n")
    assert proc.returncode == 0, _output(proc)
    lines = [line for line in proc.stdout.splitlines() if line]
    assert lines == [*shown, "NEXT"]


@pytest.mark.parametrize("client_only,answer,shown", [
    ("$false", "'One.'", ["STEP One."]),
    ("$false", "", []),
    # A Docker that refuses never fails the install, and the user is told.
    ("$false", "if ($PSNativeCommandUseErrorActionPreference) { throw 'promoted' }; "
               "'Bank volumes: NOT protected'; $global:LASTEXITCODE = 1",
     ["STEP Bank volumes: NOT protected"]),
    ("$true", "'never'", []),
], ids=["line", "nothing", "failure", "client only"])
def test_the_volumes_step_runs_where_the_bank_is(tmp_path, client_only, answer, shown):
    ps = _PowerShell(tmp_path)
    proc = ps.run(
        f"$ClientOnly = {client_only}\n"
        "$PSNativeCommandUseErrorActionPreference = $true\n"
        "function Step($text) { Write-Output \"STEP $text\" }\n"
        "function Invoke-NativeHelper { if (\"$args\" -ne 'keep-volumes ensure') { throw 'step' }; "
        + answer + " }\n" + _block("bank volumes") + "Write-Output 'NEXT'\n")
    assert proc.returncode == 0, _output(proc)
    lines = [line for line in proc.stdout.splitlines() if line]
    assert lines == [*shown, "NEXT"]


@pytest.mark.parametrize("client_only,answer,shown", [
    ("$false", "'One.'; 'Two.'", ["SHIM", "STEP One.", "STEP Two."]),
    # A computer whose scheduler refuses still gets its install, and is told.
    ("$false", "if ($PSNativeCommandUseErrorActionPreference) { throw 'promoted' }; "
               "'Daily backup: NOT set up'; $global:LASTEXITCODE = 1",
     ["SHIM", "STEP Daily backup: NOT set up"]),
    ("$true", "'never'", []),
], ids=["lines", "failure", "client only"])
def test_the_daily_backup_step_runs_where_the_bank_is(tmp_path, client_only, answer, shown):
    ps = _PowerShell(tmp_path)
    proc = ps.run(
        f"$ClientOnly = {client_only}\n"
        "$PSNativeCommandUseErrorActionPreference = $true\n"
        "function Step($text) { Write-Output \"STEP $text\" }\n"
        "function Install-ShimOnce { Write-Host 'SHIM'; return $true }\n"
        "function Invoke-NativeHelper { if (\"$args\" -ne 'backup-job ensure') { throw 'step' }; "
        + answer + " }\n" + _block("daily backup") + "Write-Output 'NEXT'\n")
    assert proc.returncode == 0, _output(proc)
    lines = [line for line in proc.stdout.splitlines() if line]
    assert lines == [*shown, "NEXT"]


@pytest.mark.parametrize("answer,named", [
    ("'Daily backup: already on; nothing changed'; $global:LASTEXITCODE = 0", None),
    ("'Daily backup: NOT set up: no task. Then run: X'; $global:LASTEXITCODE = 1",
     "Daily backup: NOT set up: no task. Then run: X"),
    ("$global:LASTEXITCODE = 101", "Daily backup: NOT set up: the client gave no reason. To see it, run: pseudolife-mcp backup --schedule"),
], ids=["on", "refused", "no-answer"])
def test_the_end_names_a_daily_backup_that_could_not_be_set_up(tmp_path, answer, named):
    # Issue #2931: the run ended with "Done." while nothing backed the bank up.
    ps = _PowerShell(tmp_path)
    proc = ps.run(
        "$ClientOnly = $false; $clients = @('generic'); $instrState = @{}; $hookState = @{}; $Extractor = 'sidecar'\n"
        f"$script:shimInstallPath = '{tmp_path / 'client' / 'pseudolife-mcp'}'\n"
        "$PSNativeCommandUseErrorActionPreference = $true\n"
        "function Step($text) { }\nfunction Install-ShimOnce { return $true }\n"
        "function Invoke-NativeHelper { " + answer + " }\n"
        + _block("client registration state") + _block("daily backup") + _block("update line") + _block("client setup result"))
    if named is None:
        assert proc.returncode == 0 and "Done." in proc.stdout, _output(proc)
        return
    assert proc.returncode == 5, _output(proc)
    assert "Done." not in proc.stdout
    points = proc.stdout.split("This needs you:")[1].splitlines()
    [line] = [line for line in points if line.startswith("  - ")]
    # The client is on no PATH after a first install, so its commands need the folder.
    assert line == f"  - {named} (add {tmp_path / 'client'} to PATH to run it as plain pseudolife-mcp)", _output(proc)


def test_a_backup_command_names_the_client_that_only_this_run_finds(tmp_path):
    """The installer puts the client on its own PATH; the window that it was
    started from, such as Git Bash's or one that ran `pwsh -File`, keeps its
    old one."""
    ps = _PowerShell(tmp_path)
    folder = tmp_path / "client"
    folder.mkdir()
    launcher = folder / ("pseudolife-mcp.exe" if os.name == "nt" else "pseudolife-mcp")
    launcher.write_bytes(b"#!/bin/sh\n")
    launcher.chmod(0o755)
    # Never the real step, which writes this user's PATH.
    (tmp_path / "ops").mkdir()
    (tmp_path / "ops" / "add-user-path.ps1").write_text("param([string]$Dir)\n'changed'\n", encoding="utf-8")
    windows_only = "if (-not ($IsWindows -or ($null -eq $IsWindows))) { return $null }"
    step = _function("Add-NativeLauncherToUserPath([string]$Launcher)")
    assert step.count(windows_only) == 1
    proc = ps.run(
        f"$repo = '{_q(tmp_path)}'; $env:PSEUDOLIFE_SHIM_LAUNCHER = $null\n"
        "$ClientOnly = $false; $clients = @('generic'); $instrState = @{}; $hookState = @{}; $Extractor = 'sidecar'\n"
        f"$script:shimInstallPath = '{_q(launcher)}'\n"
        "function Step($text) { }\nfunction Install-ShimOnce { return $true }\n"
        "function Invoke-NativeHelper { 'Daily backup: NOT set up: X'; $global:LASTEXITCODE = 1 }\n"
        + step.replace(windows_only, "") + "\nAdd-NativeLauncherToUserPath $script:shimInstallPath\n"
        + _block("client registration state") + _block("daily backup") + _block("update line") + _block("client setup result"))
    assert proc.returncode == 5, _output(proc)
    assert f'  - Daily backup: NOT set up: X (in this window, run it as & "{launcher}")' in proc.stdout, _output(proc)


@pytest.mark.parametrize("existing,noted", [("", ["new-bank"]), ("fixture-bank", [])],
                         ids=["first install", "existing bank"])
def test_a_new_bank_is_noted_for_its_daily_backup_before_its_volume_is_made(tmp_path, existing, noted):
    ps = _PowerShell(tmp_path)
    proc = ps.run(
        "$ClientOnly = $false; $bankVol = 'fixture-bank'; $stateVol = 'fixture-state'\n"
        f"$existingVolumes = @('{existing}'); $volumesChanged = $false\n"
        "$PSNativeCommandUseErrorActionPreference = $true\n"
        "function Step($text) { }\n"
        "function docker { Write-Host \"DOCKER $($args[4])\"; $global:LASTEXITCODE = 0 }\n"
        "function Invoke-NativeHelper { Write-Host \"HELPER $args\"; $global:LASTEXITCODE = 1 }\n"
        + _block("create volumes"))
    assert proc.returncode == 0, _output(proc)
    lines = [line for line in proc.stdout.splitlines() if line]
    made = [f"DOCKER {name}" for name in ("fixture-bank", "fixture-state") if name != existing]
    assert lines == [f"HELPER backup-job {step}" for step in noted] + made


def test_token_map_entry_wins_for_its_principal(tmp_path):
    ps = _PowerShell(tmp_path)
    env_file = tmp_path / ".env"
    env_file.write_text("PSEUDOLIFE_MCP_TOKEN=fixture-singular\n"
                        "PSEUDOLIFE_MCP_TOKENS=fixture-mapped:claude-code\n", encoding="utf-8")
    proc = _client_files(ps, env_file, ["claude"])
    assert proc.returncode == 0, _output(proc)
    assert "fixture-mapped" not in _output(proc)
    assert read_token(stored_token(ps.home, "claude-code")) == "fixture-mapped"


def test_tokenless_install_writes_no_client_files(tmp_path):
    ps = _PowerShell(tmp_path)
    env_file = tmp_path / ".env"
    env_file.write_text("#PSEUDOLIFE_MCP_TOKEN=\n", encoding="utf-8")
    proc = _client_files(ps, env_file, ["claude", "gemini"], hook="plugin")
    assert proc.returncode == 0, _output(proc)
    assert re.search(r"(?m)^CLAUDE=\r?$", proc.stdout)
    assert re.search(r"(?m)^GEMINI=\r?$", proc.stdout)
    assert not (ps.home / ".pseudolife-mcp").exists()
    assert not (ps.home / ".claude" / "settings.json").exists()


def test_plugin_hooks_get_the_token_file_through_claude_settings(tmp_path):
    ps = _PowerShell(tmp_path)
    env_file = tmp_path / ".env"
    env_file.write_text("PSEUDOLIFE_MCP_TOKEN=fixture-singular\n", encoding="utf-8")
    settings = ps.home / ".claude" / "settings.json"
    settings.parent.mkdir(parents=True)
    settings.write_text(json.dumps({"enabledPlugins": {"x": True}}), encoding="utf-8")
    proc = _client_files(ps, env_file, ["claude"], hook="plugin")
    assert proc.returncode == 0, _output(proc)
    assert "Claude Code plugin hook settings:" in proc.stdout
    assert "hook authentication not verified" in proc.stdout
    data = json.loads(settings.read_text(encoding="utf-8"))
    assert data["enabledPlugins"] == {"x": True}
    assert Path(data["env"]["PSEUDOLIFE_MCP_TOKEN_FILE"]) == stored_token(ps.home, "claude-code")
    assert data["env"]["PSEUDOLIFE_MCP_DAEMON_URL"] == "http://127.0.0.1:8765"


def test_plugin_hooks_keep_a_token_the_user_environment_supplies(tmp_path):
    ps = _PowerShell(tmp_path)
    env_file = tmp_path / ".env"
    env_file.write_text("PSEUDOLIFE_MCP_TOKEN=fixture-singular\n", encoding="utf-8")
    proc = _client_files(ps, env_file, ["claude"], hook="plugin",
                         extra_env={"PSEUDOLIFE_MCP_TOKEN": "fixture-singular"})
    assert proc.returncode == 0, _output(proc)
    assert not (ps.home / ".claude" / "settings.json").exists()


def _wire(ps: _PowerShell, client: str, *, token_file: str, existing: str | None = None,
          claude_json: Path | None = None, state_dir: str = r"C:\fixture\claude-code-agents",
          program: str = "function") -> tuple[subprocess.CompletedProcess[str], list[str]]:
    """Run the client-wiring loop with fake claude/gemini commands: functions,
    or with ``program`` files on PATH, a ``ps1`` (what npm installs, and what
    PowerShell then runs) or a ``native`` program (a .cmd on Windows)."""
    installed_bin = ps.tmp / "installed-bin"
    installed_bin.mkdir()
    shim = installed_bin / ("pseudolife-mcp.exe" if os.name == "nt" else "pseudolife-mcp")
    shim.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    shim.chmod(0o755)
    call_log = ps.tmp / "calls.txt"
    fakes = []
    for name in ("claude", "gemini"):
        fakes.append(f"""function global:{name} {{
    $callArgs = @($args)
    Add-Content -LiteralPath '{_q(call_log)}' -Value ('{name}|' + ($callArgs -join ' '))
    if (($callArgs[0] -eq 'mcp') -and ($callArgs[1] -eq 'add') -and ($callArgs -contains '--help')) {{
        Write-Output '  -e, --env <env...>'
        $global:LASTEXITCODE = 0
        return
    }}
    if (($callArgs[0] -eq 'mcp') -and ($callArgs[1] -eq 'get')) {{
        if ($env:FAKE_CONFIG) {{ Write-Output $env:FAKE_CONFIG; $global:LASTEXITCODE = 0; return }}
        $global:LASTEXITCODE = 1
        return
    }}
    if (($callArgs[0] -eq 'mcp') -and ($callArgs[1] -eq 'add')) {{ $global:LASTEXITCODE = 0; return }}
    $global:LASTEXITCODE = 91
}}""")
    if program != "function":
        fakes = [_client_file(installed_bin, name, program, call_log) for name in ("claude", "gemini")]
    helper = _between(INSTALL, "function Resolve-InstalledShimPath",
                      "\n}\n\n# Two env pairs") + "\n}"
    install = (ROOT / INSTALL).read_text(encoding="utf-8")
    loop = "\n".join("\n".join(_marker_block(install, section)) for section in (
        "client registration state", "client registration helpers", "client registrations"))
    gemini_file = token_file.replace("claude-code", "gemini") if token_file else ""
    config = ("pseudolife-memory\n" + existing) if existing else ""
    body = f"""$env:PATH = '{_q(installed_bin)}' + [IO.Path]::PathSeparator + $env:PATH
$env:FAKE_CONFIG = '{_q(config)}'
$env:FAKE_LAUNCHER = '{_q(shim)}'
$env:FAKE_KEEP_LAUNCHER = '1'
$clients = @('{client}')
$Transport = 'shim'
$tokenState = '{"present" if token_file else "opted-out"}'
$codexCredentialBootstrapFailed = $false
$codexConnectionConfigured = $false
$codexCredentialFile = $null
$codexCredentialUrl = $null
$codexRuntimeDefaults = $null
$mcpState = @{{}}
$script:shimInstallResult = $null
$script:shimInstallPath = $null
$script:shimUpgradeHeld = $null
$claudeTokenFile = '{_q(token_file)}'
$geminiTokenFile = '{_q(gemini_file)}'
$clientDaemonUrl = 'http://127.0.0.1:8765'
$claudeAgentStateDir = '{_q(state_dir)}'
$claudeJson = '{_q(claude_json) if claude_json else ""}'
function Set-CodexRuntimeDefaults {{ $script:codexRuntimeDefaults = 'preserved' }}
{chr(10).join(fakes)}
{helper}
{native_stub.POWERSHELL}
{_function("Register-Result($provider, $okState, $okMessage)")}
{loop}
Write-Output ("STATE=" + $mcpState['{client}'])
"""
    proc = ps.run(body)
    calls = call_log.read_text(encoding="utf-8").splitlines() if call_log.exists() else []
    return proc, calls


def _client_file(folder: Path, name: str, program: str, log: Path) -> str:
    """A client CLI as a file in ``folder``: it logs its arguments, knows no
    entry and lists its env flag. Returns nothing to define in the script."""
    if program == "ps1":
        (folder / f"{name}.ps1").write_text(
            f"Add-Content -LiteralPath '{_q(log)}' -Value ('{name}|' + ($args -join ' '))\n"
            "if ($args -contains '--help') { '  -e, --env <env...>'; exit 0 }\n"
            "if ($args[1] -eq 'get') { exit 1 }\nexit 0\n", encoding="utf-8")
    elif os.name == "nt":
        (folder / f"{name}.cmd").write_text(
            f'@echo off\r\necho {name}^|%*>>"{log}"\r\n'
            'if "%3"=="--help" echo   -e, --env\r\nif "%2"=="get" exit /b 1\r\nexit /b 0\r\n', encoding="utf-8")
    else:
        path = folder / name
        path.write_text(
            f"#!/bin/sh\nprintf '{name}|%s\\n' \"$*\" >>'{log}'\n"
            "[ \"$3\" = --help ] && echo '  -e, --env'\n[ \"$2\" = get ] && exit 1\nexit 0\n", encoding="utf-8")
        path.chmod(0o755)
    return ""


@pytest.mark.parametrize("token_file", [r"C:\fixture\claude-code.token", ""], ids=["token", "tokenless"])
@pytest.mark.parametrize("program", ["ps1", "native"])
def test_the_separator_reaches_claude_code_whatever_its_program_is(tmp_path, program, token_file):
    """Issue #2788: PowerShell keeps an unquoted `--` from a .ps1, and npm
    installs Claude Code as one, so the registration failed."""
    ps = _PowerShell(tmp_path)
    proc, calls = _wire(ps, "claude", token_file=token_file, program=program)
    assert proc.returncode == 0, _output(proc)
    [add] = _adds(calls)
    before, separator, command = add.partition(" -- ")
    assert separator and "pseudolife-mcp" in command and " -- " not in command, add
    assert before.startswith("claude|mcp add --scope user pseudolife-memory --env ")
    assert "STATE=shim-env" in proc.stdout


def _adds(calls: list[str]) -> list[str]:
    return [call for call in calls if "|mcp add" in call and "--help" not in call]


def test_fresh_claude_code_registration_carries_the_board_credential(tmp_path):
    ps = _PowerShell(tmp_path)
    proc, calls = _wire(ps, "claude", token_file=r"C:\fixture\claude-code.token")
    assert proc.returncode == 0, _output(proc)
    [add] = _adds(calls)
    assert add.startswith("claude|mcp add --scope user pseudolife-memory --env ")
    for pair in ("PSEUDOLIFE_WRITER_ID=claude-code", "PSEUDOLIFE_MCP_NO_SPAWN=1",
                 r"PSEUDOLIFE_MCP_TOKEN_FILE=C:\fixture\claude-code.token",
                 "PSEUDOLIFE_MCP_DAEMON_URL=http://127.0.0.1:8765",
                 r"PSEUDOLIFE_AGENT_STATE_DIR=C:\fixture\claude-code-agents"):
        assert f" {pair} " in add
    assert "STATE=shim-env" in proc.stdout


def test_tokenless_claude_code_registration_is_unchanged(tmp_path):
    ps = _PowerShell(tmp_path)
    proc, calls = _wire(ps, "claude", token_file="")
    assert proc.returncode == 0, _output(proc)
    [add] = _adds(calls)
    assert "PSEUDOLIFE_MCP_NO_SPAWN=1" in add
    assert "PSEUDOLIFE_MCP_TOKEN_FILE" not in add
    assert "PSEUDOLIFE_AGENT_STATE_DIR" not in add
    assert "STATE=shim-env" in proc.stdout


def test_fresh_gemini_registration_carries_the_token_file(tmp_path):
    ps = _PowerShell(tmp_path)
    proc, calls = _wire(ps, "gemini", token_file=r"C:\fixture\claude-code.token")
    assert proc.returncode == 0, _output(proc)
    [add] = _adds(calls)
    assert r"-e PSEUDOLIFE_MCP_TOKEN_FILE=C:\fixture\gemini.token " in add
    assert "-e PSEUDOLIFE_MCP_DAEMON_URL=http://127.0.0.1:8765 " in add
    assert "-e PSEUDOLIFE_MCP_NO_SPAWN=1 " in add
    assert "STATE=shim-env" in proc.stdout


def test_tokenless_gemini_registration_is_unchanged(tmp_path):
    ps = _PowerShell(tmp_path)
    proc, calls = _wire(ps, "gemini", token_file="")
    assert proc.returncode == 0, _output(proc)
    [add] = _adds(calls)
    assert "PSEUDOLIFE_MCP_TOKEN_FILE" not in add
    assert "-e PSEUDOLIFE_MCP_NO_SPAWN=1 " in add


def _existing_claude_json(ps: _PowerShell) -> Path:
    claude_json = ps.home / ".claude.json"
    claude_json.write_text(json.dumps({"mcpServers": {"pseudolife-memory": {
        "type": "stdio", "command": "pseudolife-mcp", "args": [],
        "env": {"PSEUDOLIFE_WRITER_ID": "claude-code", "PSEUDOLIFE_MCP_NO_SPAWN": "1"}}}}),
        encoding="utf-8")
    return claude_json


def test_existing_claude_code_registration_gains_the_credential_in_place(tmp_path):
    ps = _PowerShell(tmp_path)
    claude_json = _existing_claude_json(ps)
    existing = "Type: stdio\nCommand: pseudolife-mcp\nEnvironment:\n  PSEUDOLIFE_MCP_NO_SPAWN=1"
    token_file = ps.home / ".pseudolife-mcp" / "claude-code.token"
    state_dir = ps.home / ".pseudolife-mcp" / "claude-code-agents"
    proc, calls = _wire(ps, "claude", token_file=str(token_file), existing=existing,
                        claude_json=claude_json, state_dir=str(state_dir))
    assert proc.returncode == 0, _output(proc)
    assert _adds(calls) == []
    assert not any("mcp remove" in call for call in calls)
    assert "STATE=present-upgraded" in proc.stdout
    env = json.loads(claude_json.read_text(encoding="utf-8"))["mcpServers"][
        "pseudolife-memory"]["env"]
    assert Path(env["PSEUDOLIFE_MCP_TOKEN_FILE"]) == token_file
    assert Path(env["PSEUDOLIFE_AGENT_STATE_DIR"]) == state_dir
    assert env["PSEUDOLIFE_MCP_DAEMON_URL"] == "http://127.0.0.1:8765"
    assert env["PSEUDOLIFE_MCP_NO_SPAWN"] == "1"
    assert "restart" in proc.stdout.lower()
    assert "carries none" not in _output(proc)


def test_existing_custom_claude_code_registration_gets_the_manual_fix(tmp_path):
    ps = _PowerShell(tmp_path)
    claude_json = _existing_claude_json(ps)
    before = claude_json.read_text(encoding="utf-8")
    existing = ("Type: stdio\nCommand: private-bridge\nEnvironment:\n"
                "  PSEUDOLIFE_MCP_NO_SPAWN=1")
    proc, calls = _wire(ps, "claude", token_file=r"C:\fixture\claude-code.token",
                        existing=existing, claude_json=claude_json)
    assert proc.returncode == 0, _output(proc)
    assert _adds(calls) == []
    assert not any("mcp remove" in call for call in calls)
    assert claude_json.read_text(encoding="utf-8") == before
    assert "carries none" in _output(proc)
    assert r"PSEUDOLIFE_MCP_TOKEN_FILE=C:\fixture\claude-code.token" in _output(proc)


def _gemini_entry(ps: _PowerShell, env: dict) -> tuple[Path, str]:
    settings = ps.home / ".gemini" / "settings.json"
    settings.parent.mkdir(parents=True)
    text = json.dumps({"mcpServers": {"pseudolife-memory": {"command": "pseudolife-mcp", "env": env}}})
    settings.write_text(text, encoding="utf-8")
    return settings, text


def test_existing_gemini_registration_gets_the_manual_fix(tmp_path):
    # An entry whose env the client cannot read (its guard is no string): the
    # installer cannot tell whether it carries a token, so it leaves
    # settings.json alone and says how to add one. (An entry read as having no
    # credential fails the client instead:
    # test_installer_existing_upgrade_native.py, credential "missing".)
    ps = _PowerShell(tmp_path)
    settings, before = _gemini_entry(ps, {"PSEUDOLIFE_MCP_NO_SPAWN": 1})
    proc, calls = _wire(ps, "gemini", token_file=r"C:\fixture\claude-code.token")
    assert proc.returncode == 0, _output(proc)
    assert _adds(calls) == []
    assert not any("mcp remove" in call for call in calls)
    assert settings.read_text(encoding="utf-8") == before
    assert "Edit it in place in ~/.gemini/settings.json" in _output(proc)
    assert r"PSEUDOLIFE_MCP_TOKEN_FILE=C:\fixture\gemini.token" in _output(proc)


def test_tokenless_existing_gemini_registration_gets_no_token_warning(tmp_path):
    ps = _PowerShell(tmp_path)
    _gemini_entry(ps, {"PSEUDOLIFE_MCP_NO_SPAWN": "1"})
    proc, calls = _wire(ps, "gemini", token_file="")
    assert proc.returncode == 0, _output(proc)
    assert _adds(calls) == []
    assert "Edit it in place in ~/.gemini/settings.json" not in _output(proc)


def test_existing_http_registration_is_preserved_with_a_credential_warning(tmp_path):
    proc, calls = _wire(
        _PowerShell(tmp_path), "claude", token_file=r"C:\fixture\claude-code.token",
        existing="Type: http\nURL: http://127.0.0.1:8765/mcp\nHeaders: Authorization",
    )
    output = _output(proc)
    assert proc.returncode == 0, output
    assert _adds(calls) == []
    [warning] = [line for line in output.splitlines() if "WARNING:" in line]
    assert "HTTP registration was preserved" in warning
    assert "Verify the registration's bearer credential in the client." in warning
    assert "STATE=present" in proc.stdout


def _board(ps: _PowerShell, *, token_state: str, mcp_state: str = "@{}"):
    return ps.run(
        "$claudeTokenFile = $null; $geminiTokenFile = $null; $codexCredentialFile = $null\n"
        f"$clientDaemonUrl = 'http://127.0.0.1:1'; $tokenState = '{token_state}'\n"
        f"$mcpState = {mcp_state}\n"
        "function Get-DesktopTokenSource { $null }\n" + _block("board line"))


def test_final_ladder_prints_one_board_line(tmp_path):
    ps = _PowerShell(tmp_path)
    proc = _board(ps, token_state="opted-out")
    assert proc.returncode == 0, _output(proc)
    [line] = [line for line in proc.stdout.splitlines() if "Agent board" in line]
    assert re.fullmatch(r"\s*\[!\] Agent board\s+off - no bearer token.*-NoToken.*", line)
    assert "HTTP registration" not in _output(proc)


def test_board_line_warns_when_a_gated_daemon_got_an_http_registration(tmp_path):
    ps = _PowerShell(tmp_path)
    proc = _board(ps, token_state="minted", mcp_state="@{ claude = 'http' }")
    assert proc.returncode == 0, _output(proc)
    assert "HTTP registration sends no bearer token" in _output(proc)
