"""A first install without a terminal and without a choice asks the user first.

An agent often runs the installer with its input redirected. The defaults
would then decide about many GB of disk and about where the user's notes go,
so the run changes nothing and prints the questions with the flag for each
answer. Whoever names a choice, and every rerun, goes through as before.
"""
from __future__ import annotations

import re
import shutil

import pytest

from tests.test_installer_client_only_native import BASH, ROOT, _Shell, _block
from tests.test_installer_client_only_ps_native import _PowerShell, _output, _q

MODES = ["sidecar", "claude-only", "claude-fallback", "openai-only", "openai-fallback", "endpoint",
         "endpoint-fallback"]
MANAGED = "# >>> pseudolife-mcp install (managed block — installer rewrites between markers) >>>"


def _ps_block(name):
    source = (ROOT / "ops/install-native.ps1").read_text(encoding="utf-8")
    return source.split(f"# >>> {name} >>>\n", 1)[1].split(f"# <<< {name} <<<", 1)[0]


@pytest.fixture
def checkout(tmp_path):
    """The installers without this checkout's own ops/.env, which would make the run a rerun."""
    shutil.copytree(ROOT / "ops", tmp_path / "checkout" / "ops",
                    ignore=lambda folder, names: [n for n in names if n.startswith(".env") or n == "__pycache__"])
    shutil.copy(ROOT / "pyproject.toml", tmp_path / "checkout")
    return tmp_path / "checkout"


def _tree(root):
    return sorted(str(p.relative_to(root)) for p in root.rglob("*"))


def _asked(out, flag):
    """What every question list names, in either shell's spelling of the flags."""
    assert "Nothing was changed: there is no terminal to ask on, and no choice on the command line." in out
    for mode in MODES:
        assert re.search(rf"^     {flag('extractor')} {mode}\b", out, re.M), mode
    for name in ("client", "codex-hook-trust", "codex-hooks", "client-only", "yes"):
        assert flag(name) in out, name
    # Disk, memory and where the notes go.
    for words in ("The notes stay here. About 11 GB of disk in all, and 7 GB of memory.",
                  "The notes go to Anthropic.", "The notes go to OpenAI.", "The notes go to that server."):
        assert words in out, words
    assert "outside Codex's sandbox" in out
    assert "found here: codex" in out


@BASH
@pytest.mark.parametrize("arguments", ["", "--client codex", "--codex-hook-trust yes"])
def test_sh_a_run_without_a_choice_asks_and_changes_nothing(bash, tmp_path, checkout, arguments):
    shell = _Shell(bash, tmp_path)
    for client in ("claude", "gemini"):
        (shell.bin / client).unlink()
    before = _tree(shell.home)
    # No release to download from: the run must not get that far.
    proc = shell.run(f"'{shell.path(checkout / 'ops/install.sh')}' --no-art {arguments} </dev/null\n",
                     extra_env={"PSEUDOLIFE_NATIVE_ARCHIVE_URL": "http://127.0.0.1:9/none"})
    assert proc.returncode == 2, proc.stdout + proc.stderr
    _asked(proc.stdout, lambda name: f"--{name}")
    assert "ops/install.sh --yes --client codex --extractor sidecar" in proc.stdout
    assert "Unattended install" not in proc.stdout
    assert shell.logged() == [] and _tree(shell.home) == before
    assert not (checkout / "ops/.env").exists()


@pytest.mark.parametrize("arguments", ["", "-Client codex", "-CodexHookTrust yes"])
def test_ps_a_run_without_a_choice_asks_and_changes_nothing(tmp_path, checkout, arguments):
    ps = _PowerShell(tmp_path)
    names = {"codex-hook-trust": "CodexHookTrust", "codex-hooks": "CodexHooks", "client-only": "ClientOnly"}
    ps.run("'what PowerShell itself keeps in a home folder'\n")
    before = _tree(ps.home)
    proc = ps.run("function global:codex { }\n"
                  f"& '{_q(checkout / 'ops/install.ps1')}' -NoArt {arguments}\nexit $LASTEXITCODE\n",
                  extra_env={"PSEUDOLIFE_NATIVE_ARCHIVE_URL": "http://127.0.0.1:9/none"})
    assert proc.returncode == 2, _output(proc)
    _asked(_output(proc).replace("\r\n", "\n"), lambda name: "-" + names.get(name, name.capitalize()))
    assert "Unattended install" not in _output(proc)
    assert _tree(ps.home) == before
    assert not (checkout / "ops/.env").exists()


GOES_ON = [
    pytest.param("YES=1", {}, id="yes"),
    pytest.param("EXTRACTOR=sidecar", {}, id="extractor"),
    pytest.param("", {"PSEUDOLIFE_UNATTENDED": "1"}, id="signal"),
    pytest.param("CLIENT_ONLY=1", {}, id="client-only"),
    pytest.param("DAEMON_URL=https://bank.example.com", {}, id="daemon-url"),
    pytest.param("", {"PSEUDOLIFE_MCP_DAEMON_URL": "https://bank.example.com"}, id="daemon-url-set"),
    pytest.param("INSTALLER_RERUN=1", {}, id="rerun"),
    pytest.param("printf '%s\\n' \"$ENV_BEGIN\" >\"$env_file\"", {}, id="install-from-before-the-record"),
]


@BASH
@pytest.mark.parametrize("given,environment", GOES_ON)
def test_sh_a_choice_or_a_rerun_goes_through(bash, tmp_path, given, environment):
    shell = _Shell(bash, tmp_path)
    proc = shell.run(f"YES='' EXTRACTOR='' CLIENT_ONLY='' DAEMON_URL='' INSTALLER_RERUN='' ENV_BEGIN='{MANAGED}'\n"
                     f"env_file='{shell.path(tmp_path / 'fixture.env')}'\n{given}\n"
                     + _block("unattended mode") + "\n" + _block("the user's answers") + "\necho WENT_ON\n",
                     strict="set -euo pipefail", extra_env=environment)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert proc.stdout.count("Unattended install: no prompts;") == 1
    assert proc.stdout.endswith("WENT_ON\n") and "  1. Where" not in proc.stdout


@pytest.mark.parametrize("given,environment", [
    pytest.param("$Yes = $true", {}, id="yes"),
    pytest.param("$Extractor = 'sidecar'", {}, id="extractor"),
    pytest.param("", {"PSEUDOLIFE_UNATTENDED": "1"}, id="signal"),
    pytest.param("$ClientOnly = $true", {}, id="client-only"),
    pytest.param("$DaemonUrl = 'https://bank.example.com'", {}, id="daemon-url"),
    pytest.param("", {"PSEUDOLIFE_MCP_DAEMON_URL": "https://bank.example.com"}, id="daemon-url-set"),
    pytest.param("$script:installerRerun = $true", {}, id="rerun"),
    pytest.param("[IO.File]::WriteAllText($envFile, $EnvBegin + \"`n\")", {}, id="install-from-before-the-record"),
])
def test_ps_a_choice_or_a_rerun_goes_through(tmp_path, given, environment):
    proc = _PowerShell(tmp_path).run(
        "$Yes = $false; $Extractor = ''; $ClientOnly = $false; $DaemonUrl = ''; $script:installerRerun = $false\n"
        f"$EnvBegin = '{MANAGED}'; $envFile = '{_q(tmp_path / 'fixture.env')}'\n{given}\n"
        + _ps_block("unattended mode") + "\n" + _ps_block("the user's answers") + "\n'WENT_ON'\n",
        extra_env=environment)
    assert proc.returncode == 0, _output(proc)
    assert _output(proc).count("Unattended install: no prompts;") == 1
    assert "WENT_ON" in _output(proc) and "  1. Where" not in _output(proc)


@BASH
@pytest.mark.parametrize("fails", ["exit 1", "false", "exit 5", "exit 2", "exit 0"])
@pytest.mark.parametrize("changing", ["", "1"])
def test_sh_a_failure_before_the_first_change_is_a_refusal(bash, tmp_path, fails, changing):
    source = (ROOT / "ops/install-native.sh").read_text(encoding="utf-8")
    trap = source[source.index("native_unstage() {"):source.index("native_refuse() {")]
    proc = _Shell(bash, tmp_path).run(f"NATIVE_HOST_CHANGING='{changing}' NATIVE_PART_WAY_SAID='' NATIVE_INSTALLED_AT=''\n"
                                      f"{trap}\ntrap native_exit EXIT\n{fails}\n", strict="set -euo pipefail")
    plain = {"exit 1": 1, "false": 1, "exit 5": 5, "exit 2": 2, "exit 0": 0}[fails]
    assert proc.returncode == (2 if plain == 1 and not changing else plain), proc.stderr
    assert ("stopped part way" in proc.stderr) == bool(changing and plain)


@pytest.mark.parametrize("script,status", [
    ("$global:pseudolifeInstallerRefused = $true; throw 'the cause'", 2),
    ("$global:pseudolifeInstallerRefused = $true; exit 1", 2),
    ("$global:pseudolifeInstallerRefused = $false; throw 'the cause'", 1),
    ("$global:pseudolifeInstallerRefused = $false; exit 1", 1),
    ("$global:pseudolifeInstallerRefused = $false; exit 5", 5),
    ("$global:pseudolifeInstallerRefused = $true; exit 3", 3),
    ("Write-Host 'the cause'", 0),
])
def test_ps_the_exit_status_says_whether_anything_changed(tmp_path, script, status):
    ops = tmp_path / "ops"
    ops.mkdir()
    (ops / "install.ps1").write_bytes((ROOT / "ops/install.ps1").read_bytes())
    (ops / "install-native.ps1").write_text(script + "\n", encoding="utf-8")
    proc = _PowerShell(tmp_path).run(f"& '{_q(ops / 'install.ps1')}' -Yes\nexit $LASTEXITCODE\n")
    assert proc.returncode == status, _output(proc)
    assert "the cause" in _output(proc) or "exit" in script


def test_both_helps_name_the_four_exit_statuses():
    for name in ("install-native.sh", "install-native.ps1"):
        text = (ROOT / "ops" / name).read_text(encoding="utf-8")
        assert ("# Exit status: 0 everything is set up; 5 it is set up, and the list at the end\n"
                "# says what still needs you; 2 refused, nothing was changed; 1 it stopped part\n"
                "# way, and a rerun finishes it.\n") in text, name
