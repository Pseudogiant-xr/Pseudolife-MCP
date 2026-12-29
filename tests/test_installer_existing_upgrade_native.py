"""The native installers (ops/install-native.*) on a host with existing client
registrations: a managed registration moved to the native client, a custom
or shadowed one preserved and warned about, and the no-spawn guard; plus the
fixture environment and user PATH guard every installer harness uses.
"""

from __future__ import annotations

import contextlib
import json
import os
import re
from pathlib import Path
import shutil
import subprocess

import pytest

from tests import installer_sandbox
from tests import native_client_stub as native_stub
from tests.installer_fragments import _bash_fixture_path, _bash_variants, _between, _marker_block
from tests.native_helper_standin import require_native_binary
from tests.user_path_guard import _inside, _path_difference, user_path_unchanged


ROOT = Path(__file__).resolve().parents[1]


CLIENTS = ("codex", "claude", "gemini")


VISIBLE_ENV_CLIENTS = ("codex", "claude")


TRUTHY_NO_SPAWN = ("1", "true", "yes", "on")


FALSEY_NO_SPAWN = ("0", "false", "", "*****")


def _fixture_env(tmp_path: Path) -> dict[str, str]:
    """Build a credential-free environment for the disposable client harness."""
    env = {
        name: os.environ[name]
        for name in (
            "COMSPEC", "LANG", "LC_ALL", "PATHEXT", "SystemRoot", "TEMP",
            "TERM", "TMP", "TMPDIR", "WINDIR",
        )
        if name in os.environ
    }
    fixture_home = tmp_path / "home"
    fixture_home.mkdir(parents=True, exist_ok=True)
    env.update({
        "CODEX_HOME": str(fixture_home / "codex"),
        "HOME": str(fixture_home),
        "USERPROFILE": str(fixture_home),
        # Set, so nothing falls back to the system's real folders.
        "LOCALAPPDATA": str(fixture_home / "AppData" / "Local"),
        "APPDATA": str(fixture_home / "AppData" / "Roaming"),
        "XDG_CONFIG_HOME": str(fixture_home / "config"),
    })
    # Every harness built on this environment runs installer code.
    installer_sandbox.require(env, tmp_path)
    return env


def _gemini_settings(command: str, **env: object) -> str:
    """Gemini CLI's settings.json, which is where the installers read its entry."""
    return json.dumps({"mcpServers": {"pseudolife-memory": {"command": command, "args": [], "env": env}}}, indent=2)


# What Gemini CLI 0.57.0 to 0.74.1 print for `gemini mcp list`: on stderr, not
# on stdout. The installers must not need it.
GEMINI_LIST = "Configured MCP servers:\n\nX pseudolife-memory: /opt/bridge  (stdio) - Disconnected"


def _managed_config(client: str, no_spawn: str = "1") -> str:
    if client == "gemini":
        return _gemini_settings("pseudolife-mcp", PSEUDOLIFE_MCP_NO_SPAWN=no_spawn)
    if client == "codex":
        return json.dumps({
            "name": "pseudolife-memory",
            "transport": {
                "type": "stdio",
                "command": "pseudolife-mcp",
                "args": [],
                "env": {"PSEUDOLIFE_MCP_NO_SPAWN": no_spawn},
            },
        }, indent=2)
    return (
        "Type: stdio\nCommand: pseudolife-mcp\nEnvironment:\n"
        f"  PSEUDOLIFE_MCP_NO_SPAWN={no_spawn}\n"
        "  PSEUDOLIFE_MCP_DAEMON_URL=http://127.0.0.1:8765"
    )


def _custom_config(client: str, command: str, no_spawn: str | None = None) -> str:
    if client == "gemini":
        return _gemini_settings(command, **({} if no_spawn is None else {"PSEUDOLIFE_MCP_NO_SPAWN": no_spawn}))
    env = ("" if no_spawn is None else
           f"\nEnvironment:\n  PSEUDOLIFE_MCP_NO_SPAWN={no_spawn}")
    return f"transport: stdio\ncommand: {command}\nargs: -m private_bridge{env}"


def _asked_to_migrate(calls: list[str], client: str) -> bool:
    name = {"claude": "claude-code"}.get(client, client)
    return any(call.startswith(f"launcher|installer migrate-registrations --client {name} ") for call in calls)


def _http_config(client: str) -> str:
    if client == "gemini":
        return json.dumps({"mcpServers": {"pseudolife-memory": {"url": "http://127.0.0.1:8765/mcp", "type": "http"}}})
    if client == "codex":
        return json.dumps({
            "name": "pseudolife-memory",
            "transport": {
                "type": "streamable_http",
                "url": "http://127.0.0.1:8765/mcp",
            },
        }, indent=2)
    return (
        "Type: http\nURL: http://127.0.0.1:8765/mcp"
    )


def _lookalike_guard_config(client: str) -> str:
    if client == "codex":
        return json.dumps({
            "name": "pseudolife-memory",
            "transport": {
                "type": "stdio",
                "command": "pseudolife-mcp",
                "args": ["--label=PSEUDOLIFE_MCP_NO_SPAWN=1"],
                "env": {"OTHER_PSEUDOLIFE_MCP_NO_SPAWN": "1"},
            },
        }, indent=2)
    return (
        "Type: stdio\nCommand: pseudolife-mcp\n"
        "Arguments: --label=PSEUDOLIFE_MCP_NO_SPAWN=1\nEnvironment:\n"
        "  OTHER_PSEUDOLIFE_MCP_NO_SPAWN=1"
    )


# Another server's address and guard say nothing about the entry of Pseudolife.
GEMINI_BESIDE_HTTP = json.dumps({"mcpServers": {
    "other-server": {"url": "http://127.0.0.1:9999/mcp", "env": {"PSEUDOLIFE_MCP_NO_SPAWN": "1"}},
    "pseudolife-memory": {"command": "pseudolife-mcp"},
}})


def _run_bash_existing(
    bash: str, tmp_path: Path, *, client: str, config: str, manager_exit: int,
    shadowed_path: bool = False, existing: bool = True, migrate_exit: int = 3,
    complete: bool = False, bearer: bool = False, gemini_flags: bool = False,
    gemini_list_stream: str = "stderr", inherited_credential: bool = False, requested: bool = True,
) -> subprocess.CompletedProcess[bytes]:
    """``manager_exit``: the native client install's result (0 installs);
    ``migrate_exit``: 0 makes the launcher's registration move report a
    move (native_client_stub). For Gemini CLI, ``config`` is its settings
    file and the native client that reads it is the built one;
    ``gemini_flags`` lets the stand-in's ``mcp add`` succeed."""
    if client == "gemini":
        require_native_binary()
    install = (ROOT / "ops" / "install-native.sh").read_text(encoding="utf-8")
    helper = _between("ops/install-native.sh", "resolve_installed_shim() {", "\n}\n\n# Two env pairs") + "\n}"
    loop = "\n".join("\n".join(_marker_block(install, section)) for section in (
        "client registration state", "client registration helpers", "client registrations"))
    completion = "\n".join(_marker_block(install, "client setup result")) if complete else ""
    installer_stub = native_stub.BASH
    describe = _between("ops/install-native.sh", "describe_mcp() {", "\n}\ndescribe_instr()") + "\n}"
    marker = _between("ops/install-native.sh", "mcp_marker() {", "\n}\ndescribe_mcp()") + "\n}"
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    installed_bin = tmp_path / "installed-bin"
    installed_bin.mkdir()
    installed_shim = installed_bin / "pseudolife-mcp"
    installed_shim.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    installed_shim.chmod(0o755)
    if shadowed_path:
        old_shim = fake_bin / "pseudolife-mcp"
        old_shim.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        old_shim.chmod(0o755)
    call_log = tmp_path / "calls.txt"
    for name in CLIENTS:
        answer = (
            f"if [ \"$1 $2\" = 'mcp list' ]; then printf '%s\\n' '{GEMINI_LIST}'"
            f"{' >&2' if gemini_list_stream == 'stderr' else ''}; exit 0; fi\n"
            + ("if [ \"$1 $2 $3\" = 'mcp add --help' ]; then echo '  -e, --env'; exit 0; fi\n"
               "if [ \"$1 $2\" = 'mcp add' ]; then exit 0; fi\n" if gemini_flags else "")
        ) if name == "gemini" else (
            "if [ \"$1 $2\" = 'mcp get' ]; then\n"
            "  if [ \"$FAKE_EXISTING\" = yes ]; then printf '%s\\n' \"$FAKE_CONFIG\"; exit 0; fi\n"
            "  exit 1\n"
            "fi\n"
        )
        script = (
            "#!/bin/sh\n"
            "printf '%s|%s\\n' \"$(basename \"$0\")\" \"$*\" >>\"$CALL_LOG\"\n"
            + answer + "exit 91\n"
        )
        path = fake_bin / name
        path.write_text(script, encoding="utf-8")
        path.chmod(0o755)
    repo = str(ROOT).replace("'", "'\\''")
    fixture_env = _fixture_env(tmp_path / "bash-env")
    if inherited_credential:
        fixture_env["PSEUDOLIFE_MCP_TOKEN"] = "synthetic-inherited"
    fake_bin_shell = _bash_fixture_path(bash, fake_bin, fixture_env).replace("'", "'\\''")
    installed_bin_shell = _bash_fixture_path(bash, installed_bin, fixture_env).replace("'", "'\\''")
    installed_shim_shell = _bash_fixture_path(bash, installed_shim, fixture_env).replace("'", "'\\''")
    call_log_shell = _bash_fixture_path(bash, call_log, fixture_env).replace("'", "'\\''")
    config_shell = (config if client == "gemini" else "pseudolife-memory\n" + config).replace("'", "'\\''")
    path_prefix = f"{fake_bin_shell}:{installed_bin_shell}" if shadowed_path else f"{installed_bin_shell}:{fake_bin_shell}"
    script = f"""set -u
PATH='{path_prefix}:/usr/bin:/bin'
export PATH CALL_LOG='{call_log_shell}'
FAKE_CONFIG='{config_shell}'
fixture_shim=$(cygpath -u '{installed_shim_shell}' 2>/dev/null || printf '%s' '{installed_shim_shell}')
FAKE_CONFIG=${{FAKE_CONFIG//__INSTALLED_SHIM__/$fixture_shim}}
  export FAKE_CONFIG FAKE_NATIVE_EXIT='{manager_exit}' FAKE_EXISTING='{"yes" if existing else "no"}'
export FAKE_LAUNCHER='{installed_bin_shell}/pseudolife-mcp' FAKE_MIGRATE_EXIT='{migrate_exit}'
export PSEUDOLIFE_SHIM_RUNTIMES='{installed_bin_shell}/runtimes' PSEUDOLIFE_SHIM_LAUNCHER='{installed_bin_shell}/pseudolife-mcp'
repo='{repo}'
CLIENTS='{client}'
REQUESTED_CLIENTS='{client if requested else ''}'
TRANSPORT=shim
CLIENT_DAEMON_URL=http://127.0.0.1:8765
if [ '{client}' = gemini ] && [ "$FAKE_EXISTING" = yes ]; then
    mkdir -p "$HOME/.gemini"
    printf '%s' "$FAKE_CONFIG" >"$HOME/.gemini/settings.json"
fi
TOKEN_STATE='{"present" if bearer else "opted-out"}'
CODEX_CREDENTIAL_BOOTSTRAP_FAILED=''
CODEX_CONNECTION_CONFIGURED=''
CODEX_CREDENTIAL_FILE=''
CODEX_CREDENTIAL_URL=''
CODEX_RUNTIME_DEFAULTS=''
MCP_CODEX='' MCP_CLAUDE='' MCP_GEMINI=''
SHIM_TRIED='' SHIM_OK='' SHIM_PATH='{installed_shim_shell}'
step() {{ printf 'STEP: %s\\n' "$*"; }}
configure_codex_runtime_defaults() {{ CODEX_RUNTIME_DEFAULTS=preserved; }}
{helper}
{installer_stub}
{marker}
{describe}
{loop}
case '{client}' in
  codex) state="$MCP_CODEX" ;;
  claude) state="$MCP_CLAUDE" ;;
  gemini) state="$MCP_GEMINI" ;;
esac
printf 'STATE=%s\\n' "$state"
printf 'STATUS=%s %s\\n' "$(mcp_marker "$state")" "$(describe_mcp "$state")"
{completion}
"""
    return subprocess.run(
        [bash], input=script.encode(), capture_output=True, check=False, timeout=15,
        env=fixture_env,
    )


@pytest.mark.parametrize("client", VISIBLE_ENV_CLIENTS)
@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_upgrades_managed_shim_without_rewriting_registration(
    bash: str, tmp_path: Path, client: str,
) -> None:
    proc = _run_bash_existing(
        bash, tmp_path, client=client,
        config=_managed_config(client),
        manager_exit=0,
    )
    output = proc.stdout.decode(errors="replace")
    assert proc.returncode == 0, proc.stderr.decode(errors="replace")
    calls = (tmp_path / "calls.txt").read_text(encoding="utf-8").splitlines()
    assert "native|install" in calls
    assert not any(" mcp add" in call or " mcp remove" in call for call in calls)
    assert "STATE=present-upgraded" in output
    assert "[x] already wired; it runs the native client from this release" in output


@pytest.mark.parametrize("client", CLIENTS)
@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_reports_existing_shim_upgrade_failure_in_status(
    bash: str, tmp_path: Path, client: str,
) -> None:
    proc = _run_bash_existing(
        bash, tmp_path, client=client,
        config=_managed_config(client), manager_exit=7,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    assert proc.returncode == 0
    assert "STATE=failed" in output
    assert "[!] registration or shim upgrade FAILED" in output
    assert "registration was preserved" in output


@pytest.mark.parametrize("client", CLIENTS)
@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_preserves_custom_stdio_registration_and_warns(
    bash: str, tmp_path: Path, client: str,
) -> None:
    proc = _run_bash_existing(
        bash, tmp_path, client=client,
        config=_custom_config(client, "/opt/private/pseudolife-mcp"),
        manager_exit=0,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    calls = (tmp_path / "calls.txt").read_text(encoding="utf-8").splitlines()
    assert proc.returncode == 0
    assert _asked_to_migrate(calls, client)
    assert "custom registered command" in output
    assert "/opt/private/pseudolife-mcp" not in output
    assert "STATE=failed" in output
    assert "PSEUDOLIFE_MCP_NO_SPAWN=1" in output
    assert "mcp remove pseudolife-memory" not in output
    assert "mcp add pseudolife-memory --env" not in output


@pytest.mark.parametrize("client", CLIENTS)
@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_reports_shadowed_bare_shim_without_rewriting_registration(
    bash: str, tmp_path: Path, client: str,
) -> None:
    proc = _run_bash_existing(
        bash, tmp_path, client=client, config=_managed_config(client),
        manager_exit=0, shadowed_path=True,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    calls = (tmp_path / "calls.txt").read_text(encoding="utf-8").splitlines()
    assert proc.returncode == 0
    assert "STATE=failed" in output
    assert "still resolves to a different executable" in output
    assert "put the installed scripts directory first" in output
    assert not any("mcp add" in call or "mcp remove" in call for call in calls)


@pytest.mark.parametrize("client", VISIBLE_ENV_CLIENTS)
@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_rerun_upgrades_exact_manager_absolute_registration(
    bash: str, tmp_path: Path, client: str,
) -> None:
    proc = _run_bash_existing(
        bash, tmp_path, client=client,
        config=_custom_config(client, "__INSTALLED_SHIM__", "1"), manager_exit=0,
        migrate_exit=4,
    )
    output = proc.stdout.decode(errors="replace")
    assert proc.returncode == 0, proc.stderr.decode(errors="replace")
    assert "STATE=present-current\n" in output.replace("\r", "")
    assert "registration preserved; it already runs the native client" in output
    assert "custom registered command" not in output


@pytest.mark.parametrize(("migrate_exit", "state"), ((4, "present-current"), (0, "present-upgraded"), (3, "failed")))
@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_gemini_rerun_on_the_native_launcher_names_its_command(
    bash: str, tmp_path: Path, migrate_exit: int, state: str,
) -> None:
    # A rerun after a native install: the entry names the launcher.
    # The Gemini branch once read an unset registered_shim here, and the
    # installer (set -u) died with "unbound variable".
    proc = _run_bash_existing(
        bash, tmp_path, client="gemini",
        config=_custom_config("gemini", "__INSTALLED_SHIM__", "1"), manager_exit=0,
        migrate_exit=migrate_exit,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace").replace("\r", "")
    assert proc.returncode == 0, output
    assert "unbound variable" not in output
    assert f"STATE={state}\n" in output
    calls = (tmp_path / "calls.txt").read_text(encoding="utf-8").splitlines()
    assert _asked_to_migrate(calls, "gemini")
    if migrate_exit == 3:
        # The registered command, as the selected Bash spells the fixture path.
        named = re.search(r"registration names the native launcher (\S+), but the native client could not confirm it", output)
        assert named, output
        assert re.search(r"installed-bin[\\/]pseudolife-mcp$", named.group(1)), named.group(1)
        assert "nothing upgrades any more" not in output


@pytest.mark.parametrize("value", TRUTHY_NO_SPAWN)
@pytest.mark.parametrize("client", VISIBLE_ENV_CLIENTS)
@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_accepts_only_effective_no_spawn_values(
    bash: str, tmp_path: Path, client: str, value: str,
) -> None:
    proc = _run_bash_existing(
        bash, tmp_path, client=client,
        config=_managed_config(client, value), manager_exit=0,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    assert proc.returncode == 0
    assert "STATE=present-upgraded" in output
    assert "no-spawn guard is missing or cannot be verified" not in output


@pytest.mark.parametrize("value", FALSEY_NO_SPAWN)
@pytest.mark.parametrize("client", VISIBLE_ENV_CLIENTS)
@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_rejects_false_no_spawn_values_without_rewriting(
    bash: str, tmp_path: Path, client: str, value: str,
) -> None:
    proc = _run_bash_existing(
        bash, tmp_path, client=client,
        config=_managed_config(client, value), manager_exit=0,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    calls = (tmp_path / "calls.txt").read_text(encoding="utf-8").splitlines()
    assert proc.returncode == 0
    assert "STATE=failed" in output
    assert "no-spawn guard is missing or cannot be verified" in output
    assert not any("mcp remove" in call for call in calls)
    assert not any("mcp add" in call and "--help" not in call for call in calls)
    assert "mcp remove pseudolife-memory" not in output
    assert "mcp add pseudolife-memory --env" not in output


@pytest.mark.parametrize("client", VISIBLE_ENV_CLIENTS)
@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_requires_exact_no_spawn_environment_key(
    bash: str, tmp_path: Path, client: str,
) -> None:
    proc = _run_bash_existing(
        bash, tmp_path, client=client,
        config=_lookalike_guard_config(client), manager_exit=0,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    assert proc.returncode == 0
    assert "STATE=failed" in output
    assert "no-spawn guard is missing or cannot be verified" in output


@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_gemini_checks_only_pseudolife_transport(
    bash: str, tmp_path: Path,
) -> None:
    proc = _run_bash_existing(
        bash, tmp_path, client="gemini",
        config=GEMINI_BESIDE_HTTP,
        manager_exit=0,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    assert proc.returncode == 0
    assert "STATE=failed" in output
    assert "no-spawn guard is missing or cannot be verified" in output


@pytest.mark.parametrize("client", CLIENTS)
@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_http_registration_needs_no_spawn_guard(
    bash: str, tmp_path: Path, client: str,
) -> None:
    proc = _run_bash_existing(
        bash, tmp_path, client=client, config=_http_config(client), manager_exit=0,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    # An entry of Gemini CLI is read without asking the app: no call at all.
    log = tmp_path / "calls.txt"
    calls = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
    assert proc.returncode == 0
    assert "STATE=present" in output
    assert "PSEUDOLIFE_MCP_NO_SPAWN" not in output
    assert "native|install" not in calls


@pytest.mark.parametrize("client", CLIENTS)
@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_flagless_fresh_cli_fails_before_registration(
    bash: str, tmp_path: Path, client: str,
) -> None:
    proc = _run_bash_existing(
        bash, tmp_path, client=client, config="", manager_exit=0, existing=False,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    calls = (tmp_path / "calls.txt").read_text(encoding="utf-8").splitlines()
    assert proc.returncode == 0
    assert "STATE=failed" in output
    assert "no env flag" in output
    assert "registration was skipped" in output
    assert not any("mcp add" in call and "--help" not in call for call in calls)
    assert not any("mcp remove" in call for call in calls)


def _run_powershell_existing(
    tmp_path: Path, *, client: str, config: str, manager_exit: int,
    shadowed_path: bool = False, existing: bool = True, migrate_exit: int = 3,
    complete: bool = False, bearer: bool = False, gemini_flags: bool = False,
    gemini_list_stream: str = "stderr", inherited_credential: bool = False, requested: bool = True,
) -> subprocess.CompletedProcess[bytes]:
    """The arguments of ``_run_bash_existing``."""
    if client == "gemini":
        require_native_binary()
    pwsh = shutil.which("pwsh") or shutil.which("powershell")
    if not pwsh:
        pytest.skip("PowerShell is unavailable")
    helper = _between(
        "ops/install-native.ps1", "function Resolve-InstalledShimPath", "\n}\n\n# Two env pairs"
    ) + "\n}"
    install = (ROOT / "ops" / "install-native.ps1").read_text(encoding="utf-8")
    loop = "\n".join("\n".join(_marker_block(install, section)) for section in (
        "client registration state", "client registration helpers", "client registrations"))
    completion = "\n".join(_marker_block(install, "client setup result")) if complete else ""
    installer_stub = native_stub.POWERSHELL
    register = _between("ops/install-native.ps1", "function Register-Result(", "\n}\nfunction Set-CodexRuntimeDefaults") + "\n}"
    describe = _between("ops/install-native.ps1", "function Describe-Mcp($state) {", "\n}\nfunction Get-McpMarker") + "\n}"
    marker = _between("ops/install-native.ps1", "function Get-McpMarker($state) {", "\n}\nfunction Describe-Instr") + "\n}"
    log = tmp_path / "calls.txt"
    installed_bin = tmp_path / "installed-bin"
    installed_bin.mkdir()
    # A .cmd on Windows: the stub launcher must run (an .exe cannot be a script).
    shim_name = "pseudolife-mcp.cmd" if os.name == "nt" else "pseudolife-mcp"
    installed_shim = installed_bin / shim_name
    installed_shim.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    installed_shim.chmod(0o755)
    old_bin = tmp_path / "old-bin"
    old_bin.mkdir()
    if shadowed_path:
        old_shim = old_bin / shim_name
        old_shim.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        old_shim.chmod(0o755)
    escaped_log = str(log).replace("'", "''")
    escaped_repo = str(ROOT).replace("'", "''")
    if client == "gemini":
        config = config.replace("__INSTALLED_SHIM__", json.dumps(str(installed_shim))[1:-1])
    else:
        config = "pseudolife-memory\n" + config.replace("__INSTALLED_SHIM__", str(installed_shim))
    escaped_config = config.replace("'", "''")
    escaped_installed_shim = str(installed_shim).replace("'", "''")
    escaped_path_bin = str(old_bin if shadowed_path else installed_bin).replace("'", "''")
    function_defs = []
    for name in CLIENTS:
        if name == "gemini":
            # A child process prints the list, so that it reaches the real stream.
            answer = f"""if ("$($callArgs[0]) $($callArgs[1])" -eq 'mcp list') {{
        [Console]::{'Error' if gemini_list_stream == 'stderr' else 'Out'}.WriteLine('{GEMINI_LIST.replace(chr(10), " ")}')
        $global:LASTEXITCODE = 0
        return
    }}
""" + ("""    if ($callArgs -contains '--help') { $global:LASTEXITCODE = 0; return '  -e, --env' }
    if ("$($callArgs[0]) $($callArgs[1])" -eq 'mcp add') { $global:LASTEXITCODE = 0; return }
""" if gemini_flags else "")
        else:
            answer = """if (($callArgs[0] -eq 'mcp') -and ($callArgs[1] -eq 'get')) {
        if ($env:FAKE_EXISTING -eq 'yes') {
            Write-Output $env:FAKE_CONFIG
            $global:LASTEXITCODE = 0
            return
        }
        $global:LASTEXITCODE = 1
        return
    }
"""
        function_defs.append(f"""function global:{name} {{
    $callArgs = @($args)
    Add-Content -LiteralPath '{escaped_log}' -Value ('{name}|' + ($callArgs -join ' '))
    {answer}
    $global:LASTEXITCODE = 91
}}""")
    script = f"""$ErrorActionPreference = 'Stop'
$repo = '{escaped_repo}'
$clients = @('{client}')
$requestedClients = {"$clients" if requested else "@()"}
$hookState = @{{}}
$instrState = @{{}}
$tunnelExit = 0
$Transport = 'shim'
$ClientOnly = $false
$clientDaemonUrl = 'http://127.0.0.1:8765'
$tokenState = '{"present" if bearer else "opted-out"}'
$codexCredentialBootstrapFailed = $false
$codexConnectionConfigured = $false
$codexCredentialFile = $null
$codexCredentialUrl = $null
$codexRuntimeDefaults = $null
$mcpState = @{{}}
$script:shimInstallResult = $null
$script:shimInstallPath = '{escaped_installed_shim}'
$script:shimUpgradeHeld = $null
$script:shimManagerKind = $null
$env:PATH = '{escaped_path_bin}' + [IO.Path]::PathSeparator + $env:PATH
$env:FAKE_CONFIG = '{escaped_config}'
$env:FAKE_EXISTING = '{"yes" if existing else "no"}'
$env:FAKE_NATIVE_EXIT = '{manager_exit}'
$env:FAKE_MIGRATE_EXIT = '{migrate_exit}'
$env:FAKE_LAUNCHER = '{escaped_installed_shim}'
$env:CALL_LOG = '{escaped_log}'
function Step($message) {{ Write-Output "STEP: $message" }}
function Set-CodexRuntimeDefaults {{ $script:codexRuntimeDefaults = 'preserved' }}
{''.join(function_defs)}
$env:PSEUDOLIFE_SHIM_RUNTIMES = '{str(installed_bin / "runtimes").replace("'", "''")}'
$env:PSEUDOLIFE_SHIM_LAUNCHER = '{escaped_installed_shim}'
{helper}
{installer_stub}
{describe}
{marker}
{register}
{loop}
$state = $mcpState['{client}']
Write-Output "STATE=$state"
Write-Output ("STATUS=" + (Get-McpMarker $state) + " " + (Describe-Mcp $state))
{completion}
"""
    runner = tmp_path / "run-existing.ps1"
    runner.write_text(script, encoding="utf-8")
    fixture_env = _fixture_env(tmp_path / "powershell-env")
    if client == "gemini" and existing:
        settings = Path(fixture_env["HOME"]) / ".gemini" / "settings.json"
        settings.parent.mkdir()
        settings.write_text(config, encoding="utf-8", newline="")
    if inherited_credential:
        fixture_env["PSEUDOLIFE_MCP_TOKEN"] = "synthetic-inherited"
    return subprocess.run(
        [pwsh, "-NoProfile", "-NonInteractive", "-File", str(runner)],
        capture_output=True, check=False, timeout=15,
        env=fixture_env,
    )


SHELLS = pytest.mark.parametrize("shell", [*_bash_variants(), "powershell"], ids=lambda name: Path(name).name)


def _run_existing(shell: str, tmp_path: Path, **args) -> tuple[subprocess.CompletedProcess[bytes], str, list[str], Path]:
    """The run in the named shell, its output, the calls it made and Gemini
    CLI's settings file."""
    if shell == "powershell":
        proc, home = _run_powershell_existing(tmp_path, **args), tmp_path / "powershell-env" / "home"
    else:
        proc, home = _run_bash_existing(shell, tmp_path, **args), tmp_path / "bash-env" / "home"
    log = tmp_path / "calls.txt"
    calls = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
    output = (proc.stdout + proc.stderr).decode(errors="replace").replace("\r", "")
    return proc, output, calls, home / ".gemini" / "settings.json"


OTHER_BANK = json.dumps({"theme": "kept", "mcpServers": {"pseudolife-memory": {
    "command": "/opt/tools/pseudolife-mcp", "args": [], "timeout": 1234, "trust": True,
    "env": {"PSEUDOLIFE_MCP_NO_SPAWN": "1", "PSEUDOLIFE_MCP_DAEMON_URL": "https://bank.example.com", "OWN": "kept"},
}}}, indent=3) + "\n"


@pytest.mark.parametrize("stream", ["stderr", "stdout"])
@SHELLS
def test_a_rerun_keeps_the_gemini_entry_of_another_bank(tmp_path: Path, shell: str, stream: str) -> None:
    """Issue #2789: Gemini CLI prints its list to stderr, the installer found no
    entry there, and `gemini mcp add` replaced the one of another bank. That
    bank may need no token, so a missing one is no failure either."""
    proc, output, calls, settings = _run_existing(
        shell, tmp_path, client="gemini", config=OTHER_BANK, manager_exit=0, migrate_exit=4,
        complete=True, bearer=True, gemini_flags=True, gemini_list_stream=stream)
    assert proc.returncode == 0, output
    assert not [call for call in calls if call.startswith("gemini|mcp add") and "--help" not in call]
    assert settings.read_bytes() == OTHER_BANK.encode()
    assert "STATE=present-current\n" in output


@pytest.mark.parametrize("requested", [True, False], ids=["requested", "detected"])
@pytest.mark.parametrize("client", CLIENTS)
@SHELLS
def test_an_entry_whose_launcher_is_gone_is_left_and_its_fix_is_the_last_word(
    tmp_path: Path, shell: str, client: str, requested: bool,
) -> None:
    """The client says what to run. The entry has no guard either, and the
    advice for that (edit it in place) would contradict it."""
    config = _custom_config(client, "/opt/private/pseudolife-mcp")
    proc, output, calls, settings = _run_existing(
        shell, tmp_path, client=client, config=config, manager_exit=0, migrate_exit=5,
        complete=True, bearer=True, gemini_flags=True, requested=requested)
    assert proc.returncode == (5 if requested else 0), output
    label = {"claude": "Claude Code", "codex": "Codex", "gemini": "Gemini CLI"}[client]
    which = "Requested" if requested else "Detected"
    assert proc.stderr.decode().splitlines()[-1] == (
        f"{which} client setup incomplete ({label}). run the two fixture commands"), output
    assert "STATE=failed\n" in output
    assert "custom registered command" not in output and "in place" not in output
    assert not [call for call in calls if " mcp add" in call.replace("|", " ") and "--help" not in call]
    assert not [call for call in calls if "mcp remove" in call]
    if client == "gemini":
        assert settings.read_bytes() == config.encode()


@pytest.mark.parametrize("stream", ["stderr", "stdout"])
@SHELLS
def test_a_first_install_adds_the_gemini_entry(tmp_path: Path, shell: str, stream: str) -> None:
    proc, output, calls, _ = _run_existing(
        shell, tmp_path, client="gemini", config="", manager_exit=0, existing=False,
        complete=True, gemini_flags=True, gemini_list_stream=stream)
    assert proc.returncode == 0, output
    [add] = [call for call in calls if call.startswith("gemini|mcp add") and "--help" not in call]
    assert add.startswith("gemini|mcp add -s user -e PSEUDOLIFE_WRITER_ID=gemini -e PSEUDOLIFE_MCP_NO_SPAWN=1 ")
    assert "STATE=shim-env\n" in output


@pytest.mark.parametrize("config,reason", [
    ('{"mcpServers": {"pseudolife-memory": {"command": "x"},}}', "not valid JSON"),
    ("", "not valid JSON"),
    ('{"mcpServers": {"pseudolife-memory": {"timeout": 1234}}}', "neither a command nor an address"),
], ids=["broken", "empty", "no-command"])
@SHELLS
def test_a_gemini_settings_file_that_cannot_be_read_is_left_alone(
    tmp_path: Path, shell: str, config: str, reason: str,
) -> None:
    proc, output, calls, settings = _run_existing(
        shell, tmp_path, client="gemini", config=config, manager_exit=0, complete=True, gemini_flags=True)
    assert proc.returncode == 5, output
    assert not [call for call in calls if call.startswith("gemini|mcp add")]
    assert settings.read_bytes() == config.encode()
    last = proc.stderr.decode().splitlines()[-1]
    assert last.startswith("Requested client setup incomplete (Gemini CLI). Gemini CLI's settings file ")
    assert reason in last and "left as it is" in last
    assert last.endswith("Correct it, then rerun the installer.")


@pytest.mark.parametrize("guard_status, credential, inherited, exit_code", [
    ("enabled", "", False, 0),
    ("not-verified", "", False, 0),
    ("absent", "", False, 5),
    ("enabled", "missing", False, 5),
    ("enabled", "missing", True, 0),
    ("enabled", "configured", False, 0),
])
@SHELLS
def test_requested_gemini_rerun_checks_the_guard_and_the_credential(
    tmp_path: Path, shell: str, guard_status: str, credential: str, inherited: bool, exit_code: int,
) -> None:
    env: dict[str, object] = {"enabled": {"PSEUDOLIFE_MCP_NO_SPAWN": "1"}, "absent": {},
                              "not-verified": {"PSEUDOLIFE_MCP_NO_SPAWN": 1}}[guard_status]
    if credential == "configured":
        env = {**env, "PSEUDOLIFE_MCP_TOKEN": "synthetic-inherited"}
    args = dict(client="gemini", config=_gemini_settings("pseudolife-mcp", **env), manager_exit=0, migrate_exit=4,
                complete=True, bearer=bool(credential), inherited_credential=inherited)
    if shell == "powershell":
        proc = _run_powershell_existing(tmp_path, **args)
    else:
        proc = _run_bash_existing(shell, tmp_path, **args)
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    assert proc.returncode == exit_code, output
    assert ("was not verified" in output) == (guard_status == "not-verified")
    if guard_status == "not-verified":
        assert "Warnings\n" in output.replace("\r\n", "\n")
        assert "Check the pseudolife-memory entry in ~/.gemini/settings.json." in output
    assert ("Requested client setup incomplete (Gemini CLI)" in output) == (exit_code == 5)
    if exit_code == 5:
        if credential == "missing":
            reason = (
                "The daemon requires a bearer token, and the existing Gemini CLI stdio entry has no credential in "
                "its settings or this launch environment. Set PSEUDOLIFE_MCP_TOKEN_FILE in ~/.gemini/settings.json "
                "to a valid token file, then rerun."
            )
        else:
            reason = (
                "The existing stdio registration has no verifiable no-spawn guard. "
                "Set PSEUDOLIFE_MCP_NO_SPAWN=1 in the existing entry, then rerun."
            )
        assert proc.stderr.decode().splitlines()[-1] == f"Requested client setup incomplete (Gemini CLI). {reason}"
    else:
        assert "STATE=present-current" in output
    assert "synthetic-inherited" not in output
    calls = (tmp_path / "calls.txt").read_text(encoding="utf-8")
    assert "mcp add" not in calls
    assert "mcp remove" not in calls


@pytest.mark.parametrize("client", VISIBLE_ENV_CLIENTS)
def test_install_ps1_upgrades_managed_shim_without_rewriting_registration(
    tmp_path: Path, client: str,
) -> None:
    proc = _run_powershell_existing(
        tmp_path, client=client,
        config=_managed_config(client),
        manager_exit=0,
    )
    output = proc.stdout.decode(errors="replace")
    assert proc.returncode == 0, proc.stderr.decode(errors="replace")
    calls = (tmp_path / "calls.txt").read_text(encoding="utf-8").splitlines()
    assert "native|install" in calls
    assert not any("mcp add" in call or "mcp remove" in call for call in calls)
    assert "STATE=present-upgraded" in output
    assert "[x] already wired; it runs the native client from this release" in output


@pytest.mark.parametrize("client", CLIENTS)
def test_install_ps1_reports_existing_shim_upgrade_failure_in_status(
    tmp_path: Path, client: str,
) -> None:
    proc = _run_powershell_existing(
        tmp_path, client=client,
        config=_managed_config(client), manager_exit=7,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    assert proc.returncode == 0
    assert "STATE=failed" in output
    assert "[!] registration or shim upgrade FAILED" in output
    assert "registration was preserved" in output


@pytest.mark.parametrize("client", CLIENTS)
def test_install_ps1_preserves_custom_stdio_registration_and_warns(
    tmp_path: Path, client: str,
) -> None:
    proc = _run_powershell_existing(
        tmp_path, client=client,
        config=_custom_config(client, r"D:\Private\pseudolife-mcp.exe"),
        manager_exit=0,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    calls = (tmp_path / "calls.txt").read_text(encoding="utf-8").splitlines()
    assert proc.returncode == 0
    assert _asked_to_migrate(calls, client)
    assert "custom registered command" in output
    assert r"D:\Private\pseudolife-mcp.exe" not in output
    assert "STATE=failed" in output
    assert "PSEUDOLIFE_MCP_NO_SPAWN=1" in output
    assert "mcp remove pseudolife-memory" not in output
    assert "mcp add pseudolife-memory --env" not in output


@pytest.mark.parametrize("client", CLIENTS)
def test_install_ps1_reports_shadowed_bare_shim_without_rewriting_registration(
    tmp_path: Path, client: str,
) -> None:
    proc = _run_powershell_existing(
        tmp_path, client=client, config=_managed_config(client), manager_exit=0,
        shadowed_path=True,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    calls = (tmp_path / "calls.txt").read_text(encoding="utf-8").splitlines()
    assert proc.returncode == 0
    assert "STATE=failed" in output
    assert "still resolves to a different executable" in output
    assert "put the installed scripts directory first" in output
    assert not any("mcp add" in call or "mcp remove" in call for call in calls)


@pytest.mark.parametrize("client", VISIBLE_ENV_CLIENTS)
def test_install_ps1_rerun_upgrades_exact_manager_absolute_registration(
    tmp_path: Path, client: str,
) -> None:
    proc = _run_powershell_existing(
        tmp_path, client=client,
        config=_custom_config(client, "__INSTALLED_SHIM__", "1"), manager_exit=0,
        migrate_exit=4,
    )
    output = proc.stdout.decode(errors="replace")
    assert proc.returncode == 0, proc.stderr.decode(errors="replace")
    assert "STATE=present-current\n" in output.replace("\r", "")
    assert "registration preserved; it already runs the native client" in output
    assert "custom registered command" not in output


@pytest.mark.parametrize("value", TRUTHY_NO_SPAWN)
@pytest.mark.parametrize("client", VISIBLE_ENV_CLIENTS)
def test_install_ps1_accepts_only_effective_no_spawn_values(
    tmp_path: Path, client: str, value: str,
) -> None:
    proc = _run_powershell_existing(
        tmp_path, client=client,
        config=_managed_config(client, value), manager_exit=0,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    assert proc.returncode == 0
    assert "STATE=present-upgraded" in output
    assert "no-spawn guard is missing or cannot be verified" not in output


@pytest.mark.parametrize("value", FALSEY_NO_SPAWN)
@pytest.mark.parametrize("client", VISIBLE_ENV_CLIENTS)
def test_install_ps1_rejects_false_no_spawn_values_without_rewriting(
    tmp_path: Path, client: str, value: str,
) -> None:
    proc = _run_powershell_existing(
        tmp_path, client=client,
        config=_managed_config(client, value), manager_exit=0,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    calls = (tmp_path / "calls.txt").read_text(encoding="utf-8").splitlines()
    assert proc.returncode == 0
    assert "STATE=failed" in output
    assert "no-spawn guard is missing or cannot be verified" in output
    assert not any("mcp remove" in call for call in calls)
    assert not any("mcp add" in call and "--help" not in call for call in calls)
    assert "mcp remove pseudolife-memory" not in output
    assert "mcp add pseudolife-memory --env" not in output


@pytest.mark.parametrize("client", VISIBLE_ENV_CLIENTS)
def test_install_ps1_requires_exact_no_spawn_environment_key(
    tmp_path: Path, client: str,
) -> None:
    proc = _run_powershell_existing(
        tmp_path, client=client,
        config=_lookalike_guard_config(client), manager_exit=0,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    assert proc.returncode == 0
    assert "STATE=failed" in output
    assert "no-spawn guard is missing or cannot be verified" in output


def test_install_ps1_gemini_checks_only_pseudolife_transport(tmp_path: Path) -> None:
    proc = _run_powershell_existing(
        tmp_path, client="gemini",
        config=GEMINI_BESIDE_HTTP,
        manager_exit=0,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    assert proc.returncode == 0
    assert "STATE=failed" in output
    assert "no-spawn guard is missing or cannot be verified" in output


@pytest.mark.parametrize("client", CLIENTS)
def test_install_ps1_http_registration_needs_no_spawn_guard(
    tmp_path: Path, client: str,
) -> None:
    proc = _run_powershell_existing(
        tmp_path, client=client, config=_http_config(client), manager_exit=0,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    # An entry of Gemini CLI is read without asking the app: no call at all.
    log = tmp_path / "calls.txt"
    calls = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
    assert proc.returncode == 0
    assert "STATE=present" in output
    assert "PSEUDOLIFE_MCP_NO_SPAWN" not in output
    assert "native|install" not in calls


@pytest.mark.parametrize("client", CLIENTS)
def test_install_ps1_flagless_fresh_cli_fails_before_registration(
    tmp_path: Path, client: str,
) -> None:
    proc = _run_powershell_existing(
        tmp_path, client=client, config="", manager_exit=0, existing=False,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    calls = (tmp_path / "calls.txt").read_text(encoding="utf-8").splitlines()
    assert proc.returncode == 0
    assert "STATE=failed" in output
    assert "no env flag" in output
    assert "registration was skipped" in output
    assert not any("mcp add" in call and "--help" not in call for call in calls)
    assert not any("mcp remove" in call for call in calls)


@pytest.mark.parametrize("client", VISIBLE_ENV_CLIENTS)
@pytest.mark.parametrize("bash", _bash_variants(), ids=lambda p: Path(p).parent.name)
def test_install_sh_reports_a_registration_already_on_the_launcher_as_preserved(
    bash: str, tmp_path: Path, client: str,
) -> None:
    proc = _run_bash_existing(
        bash, tmp_path, client=client,
        config=_custom_config(client, "/opt/tools/pseudolife-mcp", "1"),
        manager_exit=0, migrate_exit=4,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace")
    assert proc.returncode == 0, output
    assert "STATE=present-current\n" in output
    assert "registration preserved; it already runs the native client" in output
    assert "registration moved" not in output


@pytest.mark.parametrize("client", VISIBLE_ENV_CLIENTS)
def test_install_ps1_reports_a_registration_already_on_the_launcher_as_preserved(
    tmp_path: Path, client: str,
) -> None:
    proc = _run_powershell_existing(
        tmp_path, client=client,
        config=_custom_config(client, r"D:\tools\pseudolife-mcp.exe", "1"),
        manager_exit=0, migrate_exit=4,
    )
    output = (proc.stdout + proc.stderr).decode(errors="replace").replace("\r", "")
    assert proc.returncode == 0, output
    assert "STATE=present-current\n" in output
    assert "registration preserved; it already runs the native client" in output
    assert "registration moved" not in output


# The real user PATH guard (tests/user_path_guard.py), which the whole-installer
# tests wrap their runs in: never the real registry, a fake winreg over a dict.

class _FakeWinreg:
    """Just enough of winreg for user_path_unchanged, over a dict."""

    HKEY_CURRENT_USER = "HKCU"
    KEY_SET_VALUE = 2

    def __init__(self, path):
        self.values = {} if path is None else {"Path": path}

    @contextlib.contextmanager
    def OpenKey(self, *args):
        yield self

    def QueryValueEx(self, key, name):
        if name not in self.values:
            raise FileNotFoundError(name)
        return self.values[name]

    def SetValueEx(self, key, name, reserved, kind, value):
        self.values[name] = (value, kind)

    def DeleteValue(self, key, name):
        del self.values[name]


HOME = "C:\\Users\\<user>\\AppData\\Local\\Temp\\pytest-1\\env\\home"
BEFORE = ("C:\\tools;%USERPROFILE%\\.local\\bin", 2)


def _guarded(monkeypatch, before):
    """A fake winreg (never the real registry), os.name nt, and a recorder
    of the guard's broadcasts."""
    import sys
    fake = _FakeWinreg(before)
    monkeypatch.setitem(sys.modules, "winreg", fake)
    monkeypatch.setattr(os, "name", "nt")
    announced = []
    return fake, announced, lambda: user_path_unchanged(HOME, broadcast=lambda: announced.append(1))


@pytest.mark.parametrize("before", [BEFORE, None], ids=["set", "absent"])
def test_the_user_path_guard_takes_back_only_the_tests_own_entries(monkeypatch, before):
    fake, announced, guard = _guarded(monkeypatch, before)
    with guard():
        pass
    assert announced == []
    leaked = HOME + "\\shim\\bin"
    with pytest.raises(AssertionError, match="put .* on the real user PATH; removed them again"):
        with guard():
            # What ensure_user_path writes: the directory first, the rest kept.
            fake.values["Path"] = (f"{leaked};{before[0]}" if before else leaked, 2)
    assert fake.values.get("Path") == before
    # Codex review of faea97a1a: the leak was announced, so the restore is too.
    assert announced == [1]


def test_the_user_path_guards_default_announcement_needs_no_package(monkeypatch):
    # Without a broadcast argument the guard announces the restore with its
    # own copy of the WM_SETTINGCHANGE broadcast, never the frozen package's.
    import sys
    from tests import user_path_guard

    fake, announced, _ = _guarded(monkeypatch, BEFORE)
    for name in ("pseudolife_memory", "pseudolife_memory.runtimes"):
        monkeypatch.setitem(sys.modules, name, None)
    monkeypatch.setattr(user_path_guard, "_broadcast_environment_change", lambda: announced.append("own"))
    try:
        with pytest.raises(AssertionError, match="put .* on the real user PATH; removed them again"):
            with user_path_unchanged(HOME):
                fake.values["Path"] = (HOME + "\\shim\\bin;" + BEFORE[0], 2)
    finally:
        # os.name back before a failure is reported: off Windows, pytest's
        # report builds a Path, which refuses while os.name says nt.
        monkeypatch.undo()
    assert fake.values["Path"] == BEFORE and announced == ["own"]


def test_the_user_path_guard_leaves_someone_elses_change_alone(monkeypatch):
    # The conductor's review of d4daf4358: on a shared PC another session or
    # a real installer may change the user PATH meanwhile. That is not
    # undone; the test fails naming it.
    fake, announced, guard = _guarded(monkeypatch, BEFORE)
    changed = ("C:\\someone-else\\bin;" + BEFORE[0], 2)
    with pytest.raises(AssertionError, match="in a way this test did not cause") as raised:
        with guard():
            fake.values["Path"] = changed
    assert "C:\\\\someone-else\\\\bin" in str(raised.value)
    assert fake.values["Path"] == changed and announced == []


@pytest.mark.parametrize("change", ["mixed", "removed", "type"])
def test_the_user_path_guard_touches_nothing_unless_the_change_is_only_the_leak(monkeypatch, change):
    fake, announced, guard = _guarded(monkeypatch, BEFORE)
    changed = {"mixed": (HOME + "\\shim\\bin;C:\\someone-else\\bin;" + BEFORE[0], 2),
               "removed": ("C:\\tools", 2),
               "type": (BEFORE[0], 1)}[change]
    with pytest.raises(AssertionError, match="in a way this test did not cause"):
        with guard():
            fake.values["Path"] = changed
    assert fake.values["Path"] == changed and announced == []


def test_the_user_path_guard_leaves_a_later_unrelated_change_alone(monkeypatch):
    # Codex review of d356bbb9b: the reread decides too. The leak, then
    # someone else's entry before the guard rereads: nothing is written.
    fake, announced, guard = _guarded(monkeypatch, BEFORE)
    leaked = HOME + "\\shim\\bin"
    later = ("C:\\later\\bin;" + leaked + ";" + BEFORE[0], 2)
    real_read = fake.QueryValueEx
    reads = []

    def query(key, name):
        reads.append(name)
        if len(reads) == 3:   # the reread just before any write
            fake.values["Path"] = later
        return real_read(key, name)

    fake.QueryValueEx = query
    with pytest.raises(AssertionError, match="in a way this test did not cause"):
        with guard():
            fake.values["Path"] = (leaked + ";" + BEFORE[0], 2)
    assert fake.values["Path"] == later and announced == []


@pytest.mark.parametrize("reread", ["deleted", "type", "removed"])
def test_the_user_path_guard_writes_nothing_when_the_reread_moved(monkeypatch, reread):
    fake, announced, guard = _guarded(monkeypatch, BEFORE)
    leaked = HOME + "\\shim\\bin"
    real_read = fake.QueryValueEx
    reads = []
    moved = {"deleted": None, "type": (leaked + ";" + BEFORE[0], 1), "removed": (leaked, 2)}[reread]

    def query(key, name):
        reads.append(name)
        if len(reads) == 3:
            if moved is None:
                fake.values.pop("Path", None)
            else:
                fake.values["Path"] = moved
        return real_read(key, name)

    fake.QueryValueEx = query
    with pytest.raises(AssertionError, match="in a way this test did not cause"):
        with guard():
            fake.values["Path"] = (leaked + ";" + BEFORE[0], 2)
    assert fake.values.get("Path") == moved and announced == []


def test_the_user_path_guard_keeps_an_original_duplicate(monkeypatch):
    # Codex review of d356bbb9b: a fixture entry already on the PATH and
    # added again; only the added copy may go.
    leaked = HOME + "\\shim\\bin"
    before = (leaked + ";" + BEFORE[0], 2)
    fake, announced, guard = _guarded(monkeypatch, before)
    with pytest.raises(AssertionError, match="removed them again"):
        with guard():
            fake.values["Path"] = (leaked + ";" + before[0], 2)
    assert fake.values["Path"] == before and announced == [1]


def test_entries_inside_the_fixture_home_are_matched_as_windows_paths(monkeypatch):
    monkeypatch.setenv("PL_GUARD_HOME", HOME)
    assert _inside(HOME.upper() + "/shim/bin", HOME)
    assert _inside(HOME, HOME)
    assert _inside('"' + HOME + '\\shim\\bin"', HOME)              # a quoted entry
    assert _inside("%PL_GUARD_HOME%\\shim\\bin", HOME)               # Windows expands %VAR%
    assert not _inside("$PL_GUARD_HOME\\shim\\bin", HOME)            # but not $VAR
    assert not _inside("${PL_GUARD_HOME}\\shim\\bin", HOME)
    assert not _inside(HOME + "-other\\bin", HOME)
    assert not _inside("C:\\tools", HOME) and not _inside("", HOME)


def test_the_user_path_guard_leaves_a_reorder_alone_even_beside_the_leak(monkeypatch):
    # Codex review of 4cf7cdec2: someone reordering the old entries changes
    # which program wins; with a fixture entry added too, nothing is written.
    fake, announced, guard = _guarded(monkeypatch, ("C:\\a;C:\\b", 2))
    changed = (HOME + "\\bin;C:\\b;C:\\a", 2)
    # Codex review of 721fb8c00: the failure names the reorder, not only the addition.
    with pytest.raises(AssertionError, match="did not cause .*in a different order"):
        with guard():
            fake.values["Path"] = changed
    assert fake.values["Path"] == changed and announced == []


def test_the_user_path_guard_names_a_type_change_beside_the_leak(monkeypatch):
    fake, announced, guard = _guarded(monkeypatch, BEFORE)
    changed = (HOME + "\\bin;" + BEFORE[0], 1)
    with pytest.raises(AssertionError, match="did not cause .*registry type changed from 2 to 1"):
        with guard():
            fake.values["Path"] = changed
    assert fake.values["Path"] == changed and announced == []


def test_a_variable_that_expands_to_several_entries_is_not_inside_the_home(monkeypatch):
    # Codex review of 721fb8c00: %VAR% naming a home entry and an outside one
    # must not let the guard remove the outside one.
    monkeypatch.setenv("PL_GUARD_TWO", HOME + "\\bin;C:\\other\\bin")
    assert not _inside("%PL_GUARD_TWO%", HOME)
    fake, announced, guard = _guarded(monkeypatch, BEFORE)
    changed = ("%PL_GUARD_TWO%;" + BEFORE[0], 2)
    with pytest.raises(AssertionError, match="in a way this test did not cause"):
        with guard():
            fake.values["Path"] = changed
    assert fake.values["Path"] == changed and announced == []


def test_the_user_path_guard_names_a_reorder_on_its_own(monkeypatch):
    fake, announced, guard = _guarded(monkeypatch, ("C:\\a;C:\\b", 2))
    with pytest.raises(AssertionError, match="in a different order"):
        with guard():
            fake.values["Path"] = ("C:\\b;C:\\a", 2)
    assert fake.values["Path"] == ("C:\\b;C:\\a", 2) and announced == []


def test_the_user_path_guard_restores_an_empty_original(monkeypatch):
    # Codex review of 4cf7cdec2: over an empty value ensure_user_path writes
    # just its directory, with no separator.
    fake, announced, guard = _guarded(monkeypatch, ("", 2))
    with pytest.raises(AssertionError, match="removed them again"):
        with guard():
            fake.values["Path"] = (HOME + "\\shim\\bin", 2)
    assert fake.values["Path"] == ("", 2) and announced == [1]


def test_a_variable_folded_back_by_normpath_is_not_inside_the_home(monkeypatch):
    # Codex review of 38aafbdce: "home\bin;C:\.." normalises to home itself,
    # so the separator check comes before normpath.
    monkeypatch.setenv("PL_GUARD_FOLD", HOME + "\\bin;C:\\..")
    assert not _inside("%PL_GUARD_FOLD%", HOME)


@pytest.mark.parametrize(("old", "new", "names", "not_named"), [
    # Codex review of 38aafbdce: a removed trailing duplicate is a removal, not a reorder.
    ("C:\\a;C:\\b;C:\\a", "C:\\a;C:\\b", "removed ['C:\\\\a']", "different order"),
    ("C:\\a;C:\\b;C:\\a", "C:\\b;C:\\a", "removed ['C:\\\\a']", "different order"),
    ("C:\\a;C:\\b", "C:\\b;C:\\a", "different order", "removed ['C:"),
])
def test_the_failure_names_removals_and_moves_apart(old, new, names, not_named):
    message = _path_difference((old, 2), (new, 2))
    assert names in message and not_named not in message, message


def test_the_failure_names_a_created_or_deleted_value():
    assert "the value was created" in _path_difference(None, ("", 2))
    assert "the value was deleted" in _path_difference(("", 2), None)


def test_a_plain_string_path_expands_no_variable(monkeypatch):
    # Codex review of 7519cc866: Windows expands %VAR% only in a REG_EXPAND_SZ
    # value; in a REG_SZ one the entry is the literal text, not the home.
    monkeypatch.setenv("PL_GUARD_HOME", HOME)
    assert not _inside("%PL_GUARD_HOME%\\bin", HOME, expand_vars=False)
    fake, announced, guard = _guarded(monkeypatch, ("C:\\tools", 1))
    changed = ("%PL_GUARD_HOME%\\bin;C:\\tools", 1)
    with pytest.raises(AssertionError, match="in a way this test did not cause"):
        with guard():
            fake.values["Path"] = changed
    assert fake.values["Path"] == changed and announced == []


def test_a_deletion_among_duplicates_is_not_reported_as_a_move():
    # Codex review of 7519cc866: the new entries are a subsequence of the old.
    message = _path_difference(("B;C;D;A;B;X;C;Y;D;E", 2), ("A;B;C;D;E", 2))
    assert "different order" not in message, message


def test_the_client_only_whole_installer_harnesses_use_the_fixture_environment():
    # The two tests that run a whole native installer build their environment
    # from _fixture_env and guard the user PATH around the run.
    for name in ("test_installer_client_only_native.py", "test_installer_client_only_ps_native.py"):
        source = (ROOT / "tests" / name).read_text(encoding="utf-8")
        assert "self.env = _fixture_env(" in source, name
        start = source.index("def _whole_client_only_run(")
        body = source[start:source.find("\ndef ", start + 1)]
        assert "with user_path_unchanged(" in body, name
