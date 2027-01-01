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
    assert ("Nothing was changed: there is no terminal to ask on, and neither "
            f"{flag('yes')} nor {flag('extractor')} was given.") in out
    for mode in MODES:
        assert re.search(rf"^     {flag('extractor')} {mode}\b", out, re.M), mode
    for name in ("client", "codex-hook-trust", "codex-hooks", "client-only", "yes"):
        assert flag(name) in out, name
    # Disk, memory and where the notes go.
    for words in ("The notes stay here. Needs 13 GB of free disk, and 10 GB of memory for Docker.",
                  "The notes go to Anthropic. Needs 9 GB of free disk, and 4 GB of memory for Docker.",
                  "The notes go to Anthropic.", "The notes go to OpenAI.", "The notes go to that server."):
        assert words in out, words
    assert "outside Codex's sandbox" in out
    assert "found here: codex,antigravity), or generic: any other app, for which the installer prints a configuration to paste." in out
    # What --instructions append writes beside Codex's file.
    assert "~/.claude/CLAUDE.md" in out and "~/.gemini/GEMINI.md" in out


HERE = "http://127.0.0.1:8765"  # a bank on this computer, which the run would install


@BASH
@pytest.mark.parametrize("arguments,environment,settings", [
    ("", {}, False), ("--client codex", {}, False), ("--codex-hook-trust yes", {}, False),
    (f"--daemon-url {HERE}", {}, False), ("", {"PSEUDOLIFE_MCP_DAEMON_URL": HERE}, False),
    # ops/.env copied from the example, as the configuration guide says: no install yet.
    ("", {}, True), ("", {"PSEUDOLIFE_MCP_DAEMON_URL": HERE}, True)])
def test_sh_a_run_without_a_choice_asks_and_changes_nothing(bash, tmp_path, checkout, arguments, environment, settings):
    shell = _Shell(bash, tmp_path)
    if settings:
        shutil.copy(ROOT / "ops/.env.example", checkout / "ops/.env")
    for client in ("claude", "gemini"):
        (shell.bin / client).unlink()
    (shell.home / ".gemini/config").mkdir(parents=True)
    before = _tree(shell.home)
    # No release to download from: the run must not get that far.
    proc = shell.run(f"'{shell.path(checkout / 'ops/install.sh')}' --no-art {arguments} </dev/null\n",
                     extra_env={"PSEUDOLIFE_NATIVE_ARCHIVE_URL": "http://127.0.0.1:9/none", **environment})
    assert proc.returncode == 2, proc.stdout + proc.stderr
    _asked(proc.stdout, lambda name: f"--{name}")
    assert "ops/install.sh --yes --client codex,antigravity --extractor sidecar" in proc.stdout
    assert "Unattended install" not in proc.stdout
    assert shell.logged() == [] and _tree(shell.home) == before
    assert (checkout / "ops/.env").exists() == settings


@pytest.mark.parametrize("arguments,environment,settings", [
    ("", {}, False), ("-Client codex", {}, False), ("-CodexHookTrust yes", {}, False),
    (f"-DaemonUrl {HERE}", {}, False), ("", {"PSEUDOLIFE_MCP_DAEMON_URL": HERE}, False),
    ("", {}, True), ("", {"PSEUDOLIFE_MCP_DAEMON_URL": HERE}, True)])
def test_ps_a_run_without_a_choice_asks_and_changes_nothing(tmp_path, checkout, arguments, environment, settings):
    ps = _PowerShell(tmp_path)
    if settings:
        shutil.copy(ROOT / "ops/.env.example", checkout / "ops/.env")
    names = {"codex-hook-trust": "CodexHookTrust", "codex-hooks": "CodexHooks", "client-only": "ClientOnly"}
    (ps.home / ".gemini/config").mkdir(parents=True)
    ps.run("'what PowerShell itself keeps in a home folder'\n")
    before = _tree(ps.home)
    proc = ps.run("function global:codex { }\n"
                  f"& '{_q(checkout / 'ops/install.ps1')}' -NoArt {arguments}\nexit $LASTEXITCODE\n",
                  extra_env={"PSEUDOLIFE_NATIVE_ARCHIVE_URL": "http://127.0.0.1:9/none", **environment})
    assert proc.returncode == 2, _output(proc)
    _asked(_output(proc).replace("\r\n", "\n"), lambda name: "-" + names.get(name, name.capitalize()))
    assert "Unattended install" not in _output(proc)
    assert _tree(ps.home) == before
    assert (checkout / "ops/.env").exists() == settings


GOES_ON = [
    pytest.param("YES=1", {}, id="yes"),
    pytest.param("EXTRACTOR=sidecar", {}, id="extractor"),
    pytest.param("", {"PSEUDOLIFE_UNATTENDED": "1"}, id="signal"),
    pytest.param("CLIENT_ONLY=1", {}, id="client-only"),
    pytest.param("DAEMON_URL=https://bank.example.com", {}, id="daemon-url"),
    pytest.param("", {"PSEUDOLIFE_MCP_DAEMON_URL": "https://bank.example.com"}, id="daemon-url-set"),
    pytest.param("DAEMON_URL=http://localhost.example.com:8765", {}, id="a-name-like-this-computer"),
    pytest.param("DAEMON_URL=http://127.0.0.1.example.com:8765", {}, id="a-name-like-its-address"),
    pytest.param("DAEMON_URL='http://[2001:db8::1]:8765'", {}, id="daemon-url-ipv6"),
    pytest.param("printf '%s\\n' \"$ENV_BEGIN\" >\"$env_file\"", {}, id="rerun"),
    pytest.param("printf '%s\\r\\n' \"$ENV_BEGIN\" >\"$env_file\"", {}, id="rerun-with-windows-line-ends"),
]
STOPS = ["http://LOCALHOST:8765", "https://localhost/", "http://127.0.0.1", "http://[::1]:8765", "http://bank.localhost:8765",
         "http://[0:0:0:0:0:0:0:1]:8765", "http://[::ffff:127.0.0.1]:8765"]


@BASH
@pytest.mark.parametrize("url", STOPS)
def test_sh_an_address_of_this_computer_is_no_client_only_install(bash, tmp_path, url):
    shell = _Shell(bash, tmp_path)
    proc = shell.run(f"YES='' EXTRACTOR='' CLIENT_ONLY='' DAEMON_URL='{url}' ENV_BEGIN='{MANAGED}'\n"
                     f"env_file='{shell.path(tmp_path / 'none.env')}'\n"
                     + _block("unattended mode") + "\n" + _block("antigravity here") + _block("a bank on this computer") + _block("the user's answers") + "\necho WENT_ON\n",
                     strict="set -euo pipefail")
    assert proc.returncode == 2 and "  1. Where" in proc.stdout, proc.stdout + proc.stderr


@pytest.mark.parametrize("url", STOPS)
def test_ps_an_address_of_this_computer_is_no_client_only_install(tmp_path, url):
    proc = _PowerShell(tmp_path).run(
        f"$Yes = $false; $Extractor = ''; $ClientOnly = $false; $DaemonUrl = '{url}'\n"
        f"$EnvBegin = '{MANAGED}'; $envFile = '{_q(tmp_path / 'none.env')}'\n"
        + _ps_block("unattended mode") + "\n" + _ps_block("antigravity here") + _ps_block("a bank on this computer") + _ps_block("the user's answers") + "\n'WENT_ON'\n")
    assert proc.returncode == 2 and "  1. Where" in _output(proc), _output(proc)


@BASH
@pytest.mark.parametrize("given,environment", GOES_ON)
def test_sh_a_choice_or_a_rerun_goes_through(bash, tmp_path, given, environment):
    shell = _Shell(bash, tmp_path)
    proc = shell.run(f"YES='' EXTRACTOR='' CLIENT_ONLY='' DAEMON_URL='' ENV_BEGIN='{MANAGED}'\n"
                     f"env_file='{shell.path(tmp_path / 'fixture.env')}'\n{given}\n"
                     + _block("unattended mode") + "\n" + _block("antigravity here") + _block("a bank on this computer") + _block("the user's answers") + "\necho WENT_ON\n",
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
    pytest.param("$DaemonUrl = 'http://localhost.example.com:8765'", {}, id="a-name-like-this-computer"),
    pytest.param("$DaemonUrl = 'http://127.0.0.1.example.com:8765'", {}, id="a-name-like-its-address"),
    pytest.param("$DaemonUrl = 'http://[2001:db8::1]:8765'", {}, id="daemon-url-ipv6"),
    pytest.param("[IO.File]::WriteAllText($envFile, $EnvBegin + \"`n\")", {}, id="rerun"),
    pytest.param("[IO.File]::WriteAllText($envFile, $EnvBegin + \"`r`n\")", {}, id="rerun-with-windows-line-ends"),
])
def test_ps_a_choice_or_a_rerun_goes_through(tmp_path, given, environment):
    proc = _PowerShell(tmp_path).run(
        "$Yes = $false; $Extractor = ''; $ClientOnly = $false; $DaemonUrl = ''\n"
        f"$EnvBegin = '{MANAGED}'; $envFile = '{_q(tmp_path / 'fixture.env')}'\n{given}\n"
        + _ps_block("unattended mode") + "\n" + _ps_block("antigravity here") + _ps_block("a bank on this computer") + _ps_block("the user's answers") + "\n'WENT_ON'\n",
        extra_env=environment)
    assert proc.returncode == 0, _output(proc)
    assert _output(proc).count("Unattended install: no prompts;") == 1
    assert "WENT_ON" in _output(proc) and "  1. Where" not in _output(proc)


@BASH
@pytest.mark.parametrize("fails", ["exit 1", "false", "exit 5", "exit 2", "exit 0"])
@pytest.mark.parametrize("changing,maybe", [("", ""), ("1", ""), ("", "1")], ids=["before", "after", "unknown"])
def test_sh_a_failure_before_the_first_change_is_a_refusal(bash, tmp_path, fails, changing, maybe):
    source = (ROOT / "ops/install-native.sh").read_text(encoding="utf-8")
    trap = source[source.index("native_unstage() {"):source.index("native_refuse() {")]
    proc = _Shell(bash, tmp_path).run(f"NATIVE_HOST_CHANGING='{changing}' NATIVE_MAY_HAVE_CHANGED='{maybe}' NATIVE_PART_WAY_SAID='' NATIVE_INSTALLED_AT=''\n"
                                      f"{trap}\ntrap native_exit EXIT\n{fails}\n", strict="set -euo pipefail")
    plain = {"exit 1": 1, "false": 1, "exit 5": 5, "exit 2": 2, "exit 0": 0}[fails]
    # 2 says that nothing was changed, and 1 that something may be.
    assert proc.returncode == (plain if plain not in (1, 2) else 1 if changing + maybe else 2), proc.stderr
    assert ("stopped part way" in proc.stderr) == bool(changing and plain)


@pytest.mark.parametrize("script,status", [
    ("$global:pseudolifeInstallerRefused = $true; throw 'the cause'", 2),
    ("$global:pseudolifeInstallerRefused = $true; exit 1", 2),
    ("$global:pseudolifeInstallerRefused = $false; throw 'the cause'", 1),
    ("$global:pseudolifeInstallerRefused = $false; exit 1", 1),
    ("$global:pseudolifeInstallerRefused = $true; exit 2", 2),
    ("$global:pseudolifeInstallerRefused = $false; exit 2", 1),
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


@BASH
def test_sh_a_download_that_fails_in_the_engine_step_is_no_refusal(bash, tmp_path):
    """The image or a part of the models can be there by then (reviews, 2027-01-01)."""
    source = (ROOT / "ops/install-native.sh").read_text(encoding="utf-8")
    trap = source[source.index("native_unstage() {"):source.index("native_refuse() {")]
    for answer, status in (("return 1", 1), ("echo /fixture/engine.yml", 0)):
        proc = _Shell(bash, tmp_path / str(status)).run(
            "NATIVE_HOST_CHANGING='' NATIVE_MAY_HAVE_CHANGED='' NATIVE_PART_WAY_SAID='' NATIVE_INSTALLED_AT=''\n"
            f"{trap}\ntrap native_exit EXIT\nCLIENT_ONLY='' repo=/fixture engine_files=() COMPOSE_ENGINE=rust\n"
            f"engine_helper() {{ {answer}; }}\n" + _prepare_step(source, "engine_out=", "|| exit 1\n"),
            strict="set -euo pipefail")
        assert proc.returncode == status, proc.stderr


def _prepare_step(source, start, end):
    step = source[:source.index(end, source.index(start + '"$(engine_helper prepare')) + len(end)]
    return step[step.rindex("nothing falls back to Python."):].split("\n", 1)[1]


def test_ps_a_download_that_fails_in_the_engine_step_is_no_refusal():
    source = (ROOT / "ops/install-native.ps1").read_text(encoding="utf-8")
    before, after = source.split("$engineFiles = @(Invoke-EngineHelper prepare", 1)
    assert before.rstrip().endswith("$script:nativeMayHaveChanged = $true")
    assert ("$global:pseudolifeInstallerRefused = -not $script:nativeHostChanging -and "
            "-not $script:nativeMayHaveChanged\n") in after


@BASH
def test_sh_an_option_without_its_value_is_refused(bash, tmp_path, checkout):
    shell = _Shell(bash, tmp_path)
    proc = shell.run(f"'{shell.path(checkout / 'ops/install.sh')}' --yes --extractor\n")
    assert proc.returncode == 2, proc.stdout + proc.stderr
    assert "--extractor needs a value. Nothing was changed." in proc.stderr


def test_both_helps_name_the_four_exit_statuses():
    for name in ("install-native.sh", "install-native.ps1"):
        text = (ROOT / "ops" / name).read_text(encoding="utf-8")
        assert ("# Exit status: 0 everything is set up; 5 it is set up, and the list at the end\n"
                "# says what still needs you; 2 refused, nothing was changed; 1 it failed after\n"
                "# something may have changed: run it again after the fix that it names.\n") in text, name
