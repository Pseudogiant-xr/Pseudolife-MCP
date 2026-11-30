"""Which client the installers install: only the native client.

``ops/install.sh`` and ``ops/install.ps1`` run the native client's installer
(``ops/install-native.sh`` / ``ops/install-native.ps1``) with the same
arguments, unset or with ``PSEUDOLIFE_SHIM_ENGINE=native``. The Python client
is retired (maintainer ruling, 1 December 2026): ``PSEUDOLIFE_SHIM_ENGINE=python``
is refused (exit 2), and so is a Python choice an earlier install recorded in
``~/.pseudolife-mcp/client-engine`` (exit 1) unless ``=native`` moves the
machine; any other value is refused (exit 2). Each refusal runs nothing and
changes nothing. Each case runs a copy of the real script whose native
installer is a stub that logs its arguments.
"""
from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.user_path_guard import user_path_unchanged

from tests.ops_harness import find_bash

ROOT = Path(__file__).resolve().parents[1]
PWSH = shutil.which("pwsh")
BASH = find_bash() if os.name == "nt" else shutil.which("bash")
REFUSAL = "PSEUDOLIFE_SHIM_ENGINE"
RETIRED = ("PSEUDOLIFE_SHIM_ENGINE=python is retired: the Python client gets no more releases, so this installer "
           "installs only the native client.")


def _bash_path(path: Path) -> str:
    text = path.as_posix()
    if os.name == "nt" and len(text) > 1 and text[1] == ":":
        return "/" + text[0].lower() + text[2:]
    return text


def _repo(tmp_path: Path, script: str, stub: str, stub_name: str) -> Path:
    """A copy of the real installer, beside a stub native installer."""
    repo = tmp_path / "repo"
    (repo / "ops").mkdir(parents=True)
    shutil.copyfile(ROOT / "ops" / script, repo / "ops" / script)
    (repo / "ops" / stub_name).write_text(stub, encoding="utf-8", newline="\n")
    (repo / "ops" / stub_name).chmod(0o755)
    return repo


def _env(tmp_path: Path, engine: str | None) -> dict[str, str]:
    # Without PATHEXT, pwsh on Windows starts no native command at all.
    base = {key: os.environ[key] for key in ("PATH", "PATHEXT", "ComSpec", "SystemRoot", "TEMP", "TMP")
            if key in os.environ}
    home = tmp_path / "home"
    home.mkdir(parents=True, exist_ok=True)
    env = dict(base, HOME=str(home), USERPROFILE=str(home), LOCALAPPDATA=str(home / "AppData" / "Local"),
               APPDATA=str(home / "AppData" / "Roaming"), XDG_CONFIG_HOME=str(home / ".config"),
               XDG_DATA_HOME=str(home / ".local" / "share"), CODEX_HOME=str(home / ".codex"),
               CLAUDE_CONFIG_DIR=str(home / ".claude"))
    # Never the real User PATH: a layout override inside the home.
    env["PSEUDOLIFE_SHIM_RUNTIMES"] = str(home / "runtimes")
    env["PSEUDOLIFE_SHIM_LAUNCHER"] = str(home / "bin" / ("pseudolife-mcp.exe" if os.name == "nt" else "pseudolife-mcp"))
    env["NATIVE_ARGS"] = str(tmp_path / "native-args")
    env["NO_COLOR"] = "1"
    if engine is not None:
        env["PSEUDOLIFE_SHIM_ENGINE"] = engine
    return env


SH_STUB = '#!/usr/bin/env bash\nprintf "%s\\n" "$@" >"$NATIVE_ARGS"\nexit 7\n'


def _sh(tmp_path: Path, engine: str | None, *args: str,
        extra: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    if BASH is None:
        pytest.skip("needs bash")
    repo = _repo(tmp_path, "install.sh", SH_STUB, "install-native.sh")
    env = dict(_env(tmp_path, engine), **(extra or {}))
    with user_path_unchanged(tmp_path):
        return subprocess.run([BASH, _bash_path(repo / "ops" / "install.sh"), *args], env=env,
                              capture_output=True, text=True, timeout=120, check=False, stdin=subprocess.DEVNULL)


def _ps_stub(ending: str = "exit 7\n") -> str:
    # A native installer with the real one's parameter block, that logs how
    # it was bound: what reaches it is what the real one would receive.
    text = (ROOT / "ops" / "install-native.ps1").read_text(encoding="utf-8").replace("\r\n", "\n") \
        if (ROOT / "ops" / "install-native.ps1").exists() else ""
    params = text[text.index("\nparam(") + 1:].split("\n)\n", 1)[0] + "\n)\n" if "\nparam(" in text else "param()\n"
    return (params
            + "Set-Content -LiteralPath $env:NATIVE_ARGS -Value 'started'\n"
            + "foreach ($key in ($PSBoundParameters.Keys | Sort-Object)) { Add-Content -LiteralPath $env:NATIVE_ARGS -Value \"$key=$($PSBoundParameters[$key])\" }\n"
            + ending)


def _ps(tmp_path: Path, engine: str | None, *args: str, ending: str = "exit 7\n") -> subprocess.CompletedProcess[str]:
    if PWSH is None:
        pytest.skip("needs pwsh")
    repo = _repo(tmp_path, "install.ps1", _ps_stub(ending), "install-native.ps1")
    env = _env(tmp_path, engine)
    with user_path_unchanged(tmp_path):
        return subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-File", str(repo / "ops" / "install.ps1"), *args],
                              env=env, capture_output=True, text=True, timeout=120, check=False,
                              stdin=subprocess.DEVNULL)


def _native_args(tmp_path: Path) -> list[str] | None:
    log = tmp_path / "native-args"
    return log.read_text(encoding="utf-8").splitlines() if log.exists() else None


def _record(tmp_path: Path, text: str) -> Path:
    record = tmp_path / "home" / ".pseudolife-mcp" / "client-engine"
    record.parent.mkdir(parents=True, exist_ok=True)
    record.write_bytes(text.encode("utf-8"))
    return record


def _nothing_changed(tmp_path: Path) -> None:
    assert _native_args(tmp_path) is None, "the native installer ran"
    home = tmp_path / "home"
    for state in ("runtimes", "bin", ".claude", ".codex", ".local"):
        assert not (home / state).exists(), state
    assert not (tmp_path / "repo" / "ops" / ".env").exists()


# -- ops/install.sh ------------------------------------------------------------

@pytest.mark.parametrize("engine", [None, "", "native"])
def test_sh_unset_or_native_runs_the_native_installer_with_every_argument(tmp_path, engine):
    proc = _sh(tmp_path, engine, "--client-only", "--daemon-url", "http://pl.example.invalid:8765", "--yes")
    # It replaces the wrapper (exec), so its exit is the run's.
    assert proc.returncode == 7, proc.stdout + proc.stderr
    assert _native_args(tmp_path) == ["--client-only", "--daemon-url", "http://pl.example.invalid:8765", "--yes"]
    assert proc.stdout == "" and proc.stderr == ""


@pytest.mark.parametrize("args", [(), ("--help",), ("--client-only", "--yes")])
def test_sh_python_is_refused_as_retired_and_changes_nothing(tmp_path, args):
    proc = _sh(tmp_path, "python", *args)
    assert proc.returncode == 2, proc.stdout + proc.stderr
    _nothing_changed(tmp_path)
    assert proc.stdout == ""
    assert proc.stderr.splitlines() == [
        RETIRED + " Unset PSEUDOLIFE_SHIM_ENGINE (or set it to native) and rerun. Nothing was changed."]
    assert not (tmp_path / "home" / ".pseudolife-mcp").exists(), "nothing is recorded"


@pytest.mark.parametrize("text", ["python\n", "python\r\n", "  python \n", "\npython\n", "python"])
def test_sh_a_recorded_python_choice_is_refused_naming_the_native_choice(tmp_path, text):
    # The same reading as the update bridge (str.strip()) and install.ps1.
    assert text.strip() == "python"
    record = _record(tmp_path, text)
    proc = _sh(tmp_path, None, "--yes")
    assert proc.returncode == 1, proc.stdout + proc.stderr
    _nothing_changed(tmp_path)
    assert proc.stdout == ""
    [line] = proc.stderr.splitlines()
    assert line.startswith("This machine recorded a Python client choice in "), line
    assert line.endswith("/.pseudolife-mcp/client-engine; the Python client is retired. To move this machine to the "
                         "native client, rerun with PSEUDOLIFE_SHIM_ENGINE=native (the record is removed then). "
                         "Nothing was changed."), line
    assert record.read_bytes() == text.encode("utf-8"), "the record is left as it was"


@pytest.mark.parametrize("text", ["native\n", "", "Python\n", "python python\n", "py thon\n", "python\npython\n"])
def test_sh_a_record_that_does_not_say_exactly_python_is_no_choice(tmp_path, text):
    assert text.strip() != "python"
    _record(tmp_path, text)
    proc = _sh(tmp_path, None, "--yes")
    assert proc.returncode == 7, proc.stdout + proc.stderr
    assert _native_args(tmp_path) == ["--yes"]


def test_sh_explicit_native_moves_past_a_recorded_python_choice(tmp_path):
    record = _record(tmp_path, "python\n")
    proc = _sh(tmp_path, "native", "--yes")
    assert proc.returncode == 7, proc.stdout + proc.stderr
    assert _native_args(tmp_path) == ["--yes"]
    # The native installer removes it once it installed the client.
    assert record.exists()


@pytest.mark.parametrize("engine", ["rust", "Native", "pip", "Python", "python "])
def test_sh_any_other_engine_is_refused_before_anything_changes(tmp_path, engine):
    proc = _sh(tmp_path, engine, "--client-only", "--daemon-url", "http://pl.example.invalid:8765")
    assert proc.returncode == 2
    _nothing_changed(tmp_path)
    [line] = [text for text in proc.stderr.splitlines() if REFUSAL in text]
    assert line == (f"PSEUDOLIFE_SHIM_ENGINE={engine} is not a client this installer installs: use native (the native "
                    "client), or unset it. Nothing was changed."), line
    assert proc.stdout == ""


def test_sh_without_the_native_installer_refuses(tmp_path):
    if BASH is None:
        pytest.skip("needs bash")
    repo = _repo(tmp_path, "install.sh", SH_STUB, "install-native.sh")
    (repo / "ops" / "install-native.sh").unlink()
    with user_path_unchanged(tmp_path):
        proc = subprocess.run([BASH, _bash_path(repo / "ops" / "install.sh"), "--yes"], env=_env(tmp_path, None),
                              capture_output=True, text=True, timeout=120, check=False, stdin=subprocess.DEVNULL)
    assert proc.returncode == 1
    [line] = proc.stderr.splitlines()
    assert "install-native.sh" in line and line.endswith(
        "it predates the native installer): update the checkout (git pull) and rerun. Nothing was changed."), line
    assert "python" not in line.lower()


# -- ops/install.ps1 -----------------------------------------------------------

@pytest.mark.parametrize("engine", [None, "", "native"])
def test_ps_unset_or_native_runs_the_native_installer_with_every_parameter(tmp_path, engine):
    proc = _ps(tmp_path, engine, "-ClientOnly", "-DaemonUrl", "http://pl.example.invalid:8765", "-Yes", "-NoArt")
    assert proc.returncode == 7, proc.stdout + proc.stderr
    assert _native_args(tmp_path) == ["started", "ClientOnly=True", "DaemonUrl=http://pl.example.invalid:8765",
                                      "NoArt=True", "Yes=True"]


def test_ps_python_is_refused_as_retired_and_changes_nothing(tmp_path):
    proc = _ps(tmp_path, "python", "-ClientOnly", "-NoArt")
    assert proc.returncode == 2, proc.stdout + proc.stderr
    _nothing_changed(tmp_path)
    assert proc.stderr.splitlines() == [
        RETIRED + " Remove it (Remove-Item Env:PSEUDOLIFE_SHIM_ENGINE, or set it to native) and rerun. "
        "Nothing was changed."]
    assert not (tmp_path / "home" / ".pseudolife-mcp").exists(), "nothing is recorded"


@pytest.mark.parametrize("text", ["python\n", "python\r\n", "  python \n", "\npython\n"])
def test_ps_a_recorded_python_choice_is_refused_naming_the_native_choice(tmp_path, text):
    record = _record(tmp_path, text)
    proc = _ps(tmp_path, None, "-ClientOnly", "-NoArt")
    assert proc.returncode == 1, proc.stdout + proc.stderr
    _nothing_changed(tmp_path)
    [line] = proc.stderr.splitlines()
    assert line == (f"This machine recorded a Python client choice in {record}; the Python client is retired. "
                    "To move this machine to the native client, rerun with $env:PSEUDOLIFE_SHIM_ENGINE = 'native' "
                    "(the record is removed then). Nothing was changed."), line
    assert record.read_bytes() == text.encode("utf-8")


@pytest.mark.parametrize("text", ["native\n", "", "Python\n", "python python\n"])
def test_ps_a_record_that_does_not_say_exactly_python_is_no_choice(tmp_path, text):
    _record(tmp_path, text)
    proc = _ps(tmp_path, None, "-NoArt")
    assert proc.returncode == 7, proc.stdout + proc.stderr
    assert _native_args(tmp_path) == ["started", "NoArt=True"]


def test_ps_explicit_native_moves_past_a_recorded_python_choice(tmp_path):
    _record(tmp_path, "python\n")
    proc = _ps(tmp_path, "native", "-NoArt")
    assert proc.returncode == 7, proc.stdout + proc.stderr
    assert _native_args(tmp_path) == ["started", "NoArt=True"]


def test_ps_no_global_is_left_behind(tmp_path):
    # Run as from an open pwsh session: the wrapper shares nothing with it.
    if PWSH is None:
        pytest.skip("needs pwsh")
    repo = _repo(tmp_path, "install.ps1", _ps_stub("exit 7\n"), "install-native.ps1")
    command = (f"& '{str(repo / 'ops' / 'install.ps1')}' -NoArt; "
               "'left=' + (@(Get-Variable -Name PseudolifeClient* -Scope Global -ErrorAction SilentlyContinue).Count)")
    with user_path_unchanged(tmp_path):
        proc = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", command], env=_env(tmp_path, None),
                              capture_output=True, text=True, timeout=120, check=False, stdin=subprocess.DEVNULL)
    assert "left=0" in proc.stdout.splitlines(), proc.stdout + proc.stderr


@pytest.mark.parametrize("engine, tunnel", [
    ("native", True), (None, True), ("native", False), ("python", True),
], ids=["native-with-tunnel", "default-with-tunnel", "native-without-tunnel", "python-with-tunnel"])
@pytest.mark.parametrize("shell", ["bash", "pwsh"])
def test_the_tunnel_switch_is_refused_naming_the_native_tunnel_commands(tmp_path, engine, tunnel, shell):
    # The real wrapper and the native installer's argument prologue, stopped
    # at a stand-in for its first write.
    program = BASH if shell == "bash" else PWSH
    if program is None:
        pytest.skip(f"needs {shell}")
    suffix = ".sh" if shell == "bash" else ".ps1"
    name = "install" + suffix
    native_name = "install-native" + suffix
    early = "# >>> extractor modes >>>"
    native = (ROOT / "ops" / native_name).read_text(encoding="utf-8").split(early, 1)[0]
    if shell == "bash":
        native += 'printf "%s\\n" "native install reached" >"$NATIVE_ARGS"\n'
        switch = "--tunnel"
    else:
        native += "Set-Content -LiteralPath $env:NATIVE_ARGS -Value 'native install reached'\n"
        switch = "-Tunnel"
    repo = _repo(tmp_path, name, native, native_name)
    entry = repo / "ops" / name
    command = ([program, _bash_path(entry)] if shell == "bash" else
               [program, "-NoProfile", "-NonInteractive", "-File", str(entry)])
    with user_path_unchanged(tmp_path):
        proc = subprocess.run([*command, *([switch] if tunnel else [])], env=_env(tmp_path, engine),
                              capture_output=True, text=True, timeout=120, check=False, stdin=subprocess.DEVNULL)
    output = proc.stdout + proc.stderr
    if engine == "python":
        assert proc.returncode == 2, output
        assert RETIRED in proc.stderr
        _nothing_changed(tmp_path)
    elif tunnel:
        assert proc.returncode == 1, output
        _nothing_changed(tmp_path)
        # PowerShell can create its own cache before the script is entered.
        assert not (tmp_path / "home" / ".pseudolife-mcp").exists()
        assert "The native client has no guided tunnel setup yet" in output
        assert "Nothing was changed" in output
        assert f"Rerun without {switch}" in output
        assert "pseudolife-mcp tunnel setup --daemon-url" in output
        assert "--token-file" in output and "--accept-access" in output
        assert "Python" not in output and "PSEUDOLIFE_SHIM_ENGINE" not in output
    else:
        assert proc.returncode == 0, output
        assert _native_args(tmp_path) == ["native install reached"]


# A native command that fails along the way (a probe the native installer
# expects to fail, such as schtasks /Query for a task that is not there)
# leaves $LASTEXITCODE non-zero; how the native installer ends decides.
FAILED_PROBE = ("if ($IsWindows) { & (Join-Path $env:SystemRoot 'System32' 'cmd.exe') /c 'exit 3' } "
                "else { & /bin/sh -c 'exit 3' }\n")


@pytest.mark.parametrize("ending, status", [
    (FAILED_PROBE + "'installed'\n", 0),          # ends normally: success, as when run itself
    (FAILED_PROBE + "exit 0\n", 0),
    (FAILED_PROBE + "exit 5\n", 5),
    ("$ErrorActionPreference = 'Stop'\nthrow 'boom'\n", 1),
])
def test_ps_native_exits_as_the_native_installer_run_itself_would(tmp_path, ending, status):
    proc = _ps(tmp_path, "native", "-NoArt", ending=ending)
    assert proc.returncode == status, proc.stdout + proc.stderr
    assert _native_args(tmp_path) == ["started", "NoArt=True"]


def test_ps_without_the_native_installer_refuses(tmp_path):
    if PWSH is None:
        pytest.skip("needs pwsh")
    repo = _repo(tmp_path, "install.ps1", _ps_stub(), "install-native.ps1")
    (repo / "ops" / "install-native.ps1").unlink()
    with user_path_unchanged(tmp_path):
        proc = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-File", str(repo / "ops" / "install.ps1"), "-NoArt"],
                              env=_env(tmp_path, None), capture_output=True, text=True, timeout=120, check=False,
                              stdin=subprocess.DEVNULL)
    assert proc.returncode == 1
    [line] = proc.stderr.splitlines()
    assert "install-native.ps1" in line and line.endswith(
        "it predates the native installer): update the checkout (git pull) and rerun. Nothing was changed."), line
    assert "python" not in line.lower()


@pytest.mark.parametrize("engine", ["rust", "Native", "pip", "Python"])
def test_ps_any_other_engine_is_refused_before_anything_changes(tmp_path, engine):
    proc = _ps(tmp_path, engine, "-ClientOnly", "-DaemonUrl", "http://pl.example.invalid:8765", "-NoArt")
    assert proc.returncode == 2
    _nothing_changed(tmp_path)
    [line] = [text for text in (proc.stdout + proc.stderr).splitlines() if REFUSAL in text]
    assert line == (f"PSEUDOLIFE_SHIM_ENGINE={engine} is not a client this installer installs: use native (the native "
                    "client), or unset it. Nothing was changed."), line


# -- the native installers name no Python route ----------------------------------

@pytest.mark.parametrize("native, line", [
    ("install-native.sh", 'echo "Native client install."'),
    ("install-native.ps1", 'Write-Host "Native client install."'),
])
def test_the_native_installer_names_no_python_client_route(native, line):
    text = (ROOT / "ops" / native).read_text(encoding="utf-8")
    assert text.count(line) == 1
    assert text.index(line) < text.index("# >>> extractor modes >>>")
    for gone in ("PSEUDOLIFE_SHIM_ENGINE=python", "PSEUDOLIFE_SHIM_ENGINE = 'python'",
                 "PSEUDOLIFE_INSTALLER_DEFAULTED", "PSEUDOLIFE_INSTALLER_FALLBACK", "PseudolifeClientDefaulted",
                 "PseudolifeClientFallback", "native_fallback", "Stop-NativeOrFallBack", "keeps the Python client"):
        # The header may say what the wrapper refuses.
        lines = [row for row in text.splitlines() if gone in row and not row.lstrip().startswith("#")]
        assert not lines, (gone, lines)


@pytest.mark.parametrize("native", ["install-native.sh", "install-native.ps1"])
def test_the_native_installer_is_the_one_that_moves_registrations(native):
    text = (ROOT / "ops" / native).read_text(encoding="utf-8")
    assert "migrate-registrations" in text and "shim_runtime.py" not in text


@pytest.mark.parametrize("rel", sorted(str(path.relative_to(ROOT)).replace("\\", "/")
                                      for path in (ROOT / "ops").glob("*-native.ps1")))
def test_the_native_powershell_scripts_parse(rel):
    # tests/test_client_install_ux.py::test_installer_ps1_parses parses the
    # default installer's scripts; the native ones are only run, so a parse
    # error in a branch no test reaches would ship.
    if PWSH is None:
        pytest.skip("needs pwsh")
    path = str(ROOT / rel).replace("'", "''")
    script = ("$e=$null;"
              "[System.Management.Automation.Language.Parser]::ParseFile("
              f"'{path}',[ref]$null,[ref]$e)|Out-Null;"
              "if($e){$e|ForEach-Object{[Console]::Error.WriteLine($_.Message)};exit 1}")
    proc = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", script],
                          capture_output=True, text=True, timeout=120)
    assert proc.returncode == 0, f"{rel} failed to parse: {proc.stderr}"
