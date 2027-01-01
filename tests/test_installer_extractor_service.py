"""The installers' check of what a CLI extractor mode needs (M7 of the first
hour's list): a per-user service manager, asked for before anything is
downloaded instead of after it, and a Claude Code that is signed in. Each case
runs the installers' own blocks, with stand-ins for systemd and Docker.
"""
import shlex
import sys

import pytest

from tests.installer_fragments import ROOT, _bash_variants
from tests.test_installer_client_only_native import _Shell, _stub
from tests.test_installer_client_only_ps_native import _PowerShell, _output

NO_MANAGER = "systemctl --user does not answer in this login"
SIGNED_OUT = "Claude Code does not look signed in"
RERUN = "if this run has ended by then, rerun the installer"


# What Windows keeps for the user and for the computer, which no test may read.
KEPT = "[Environment]::GetEnvironmentVariable($name, $_)"


def _between(script, start, end):
    source = (ROOT / "ops" / script).read_text(encoding="utf-8")
    assert source.count(start) == source.count(end) == 1, start
    return source[source.index(start):source.index(end)]


def _run(tmp_path, mode="claude-only", *, manager=False, installed=False, system="Linux",
         signed_in=True, extra_env=None, missing=False, settings=None, recorded="", staged=False):
    variants = _bash_variants()
    if not variants:
        pytest.skip("Bash unavailable")
    shell = _Shell(variants[0], tmp_path)
    _stub(shell.bin / "uname", f"echo {system}\n")
    _stub(shell.bin / "systemctl", "printf 'systemctl|%s\\n' \"$*\" >>\"$CALL_LOG\"\n"
          + ("exit 0\n" if manager else "echo 'Failed to connect to bus: No medium found' >&2\nexit 1\n"))
    _stub(shell.bin / "docker", f"exit {0 if installed else 1}\n")
    claude = shell.home / ".claude"
    claude.mkdir(exist_ok=True)
    if signed_in:
        (claude / ".credentials.json").write_text("{}", encoding="utf-8")
    if settings:
        (claude / "settings.json").write_text(settings, encoding="utf-8")
    block = _between("install-native.sh", "# >>> extractor service check >>>", "# <<< extractor service check <<<")
    gone = 'command() { [ "${2:-}" != systemctl ] || return 1; builtin command "$@"; }\n' if missing else ""
    proc = shell.run(f"EXTRACTOR={mode}\nSHIM_PORT=8082\n"
                     f"claude_shim_mode={'1' if mode.startswith('claude') else ''}\n"
                     f"codex_shim_mode={'1' if mode.startswith('openai') else ''}\n"
                     + (f"{recorded}=1\n" if recorded else "")
                     + ("NATIVE_STAGED=fixture\nnative_dir=/fixture/downloads\n" if staged else "") + gone + block + "\necho AFTER\n",
                     strict="set -euo pipefail", extra_env=extra_env)
    return proc, proc.stdout + proc.stderr, shell.logged()


@pytest.mark.parametrize("mode", ["claude-only", "openai-only"])
@pytest.mark.parametrize("missing", [False, True], ids=["does-not-answer", "no-systemctl"])
def test_a_first_install_whose_extractor_could_not_run_is_refused(tmp_path, mode, missing):
    # It ended with exit 5 after 4 minutes and 3 GB of downloads.
    proc, output, _ = _run(tmp_path, mode, missing=missing)
    assert proc.returncode == 2 and "AFTER" not in output, output
    assert ("has no systemctl" if missing else NO_MANAGER) in output, output
    for way_on in ("loginctl enable-linger", "wsl --shutdown", "--extractor sidecar", "--extractor endpoint",
                   f"--extractor {mode.replace('-only', '-fallback')}, which needs several GB more on the disk and where the bundled model dreams until"):
        assert way_on in output, output
    assert output.rstrip().endswith("Nothing was changed."), output


def test_a_refusal_names_the_client_that_was_downloaded_before_it(tmp_path):
    proc, output, _ = _run(tmp_path, staged=True)
    assert proc.returncode == 2 and "Nothing was changed." not in output, output
    assert "Nothing else was changed: the download in /fixture/downloads is kept" in output, output


@pytest.mark.parametrize("state", [
    {"mode": "claude-fallback"}, {"mode": "openai-fallback"}, {"installed": True},
    # After docker compose down the container is gone, and the install is not.
    {"recorded": "INSTALLER_RERUN"}, {"recorded": "restored_extractor"},
], ids=["claude-with-the-bundled-model", "codex-with-the-bundled-model", "rerun", "rerun-containers-down",
        "older-rerun-containers-down"])
def test_an_install_that_is_of_use_without_the_service_goes_on(tmp_path, state):
    proc, output, _ = _run(tmp_path, **state)
    assert proc.returncode == 0 and "AFTER" in output, output
    assert "WARNING: extractor mode" in output and NO_MANAGER in output, output
    assert "Where you start it by hand, go on doing so." in output, output


@pytest.mark.parametrize("state", [
    {"manager": True}, {"system": "Darwin"}, {"mode": "sidecar"}, {"mode": "endpoint"},
], ids=["service-manager", "mac", "sidecar", "endpoint"])
def test_every_other_install_goes_on_without_a_word(tmp_path, state):
    proc, output, calls = _run(tmp_path, **state)
    assert proc.returncode == 0 and "AFTER" in output, output
    assert "WARNING" not in output and "refused" not in output, output
    if state.get("mode") or state.get("system"):
        assert not any(call.startswith("systemctl") for call in calls), calls


@pytest.mark.parametrize("state, said", [
    ({}, True), ({"mode": "claude-fallback"}, True),
    # The service starts without this shell's environment.
    ({"extra_env": {"ANTHROPIC_API_KEY": "fixture"}}, True),
    ({"extra_env": {"CLAUDE_CODE_OAUTH_TOKEN": "fixture"}}, True),
    ({"settings": '{"apiKeyHelper": "/bin/key"}'}, False),
    ({"settings": '{"env": {"CLAUDE_CODE_USE_BEDROCK": "1"}}'}, False),
    ({"settings": '{"env": {"ANTHROPIC_MODEL": "fixture"}}'}, True),
    ({"mode": "openai-only"}, False), ({"mode": "sidecar"}, False),
], ids=["claude", "claude-fallback", "api-key-of-the-shell", "token-of-the-shell", "key-helper", "bedrock-in-settings",
        "settings-without-a-login", "codex", "sidecar"])
def test_a_claude_that_is_not_signed_in_is_said_before_the_download(tmp_path, state, said):
    proc, output, _ = _run(tmp_path, manager=True, signed_in=False, **state)
    assert proc.returncode == 0 and "AFTER" in output, output
    assert (SIGNED_OUT in output) == (RERUN in output) == said, output


@pytest.mark.parametrize("state, said", [
    ("signed-out", True), ("signed-in", False), ("api-key", True), ("key-helper", False), ("bedrock", False),
    ("codex", False), ("User/ANTHROPIC_API_KEY", False), ("Machine/ANTHROPIC_AUTH_TOKEN", False),
    ("User/CLAUDE_CONFIG_DIR", False), ("settings-in-use", True), ("drive-gone", True),
])
def test_powershell_says_the_same(tmp_path, state, said):
    if sys.platform == "darwin":
        pytest.skip("a Mac keeps the login in its keychain")
    ps = _PowerShell(tmp_path)
    folder = ps.home / ".claude"
    folder.mkdir(exist_ok=True)
    if state == "signed-in":
        (folder / ".credentials.json").write_text("{}", encoding="utf-8")
    if state in ("key-helper", "bedrock"):
        (folder / "settings.json").write_text({"key-helper": '{"apiKeyHelper": "key"}',
                                               "bedrock": '{"env": {"CLAUDE_CODE_USE_BEDROCK": "1"}}'}[state],
                                              encoding="utf-8")
    env = {"ANTHROPIC_API_KEY": "fixture"} if state == "api-key" else {}
    block = _between("install-native.ps1", "# >>> extractor login check >>>", "# <<< extractor login check <<<")
    assert block.count(KEPT) == 1
    block = block.replace(KEPT, '$kept["$_/$name"]')
    kept = ""
    if state == "User/CLAUDE_CONFIG_DIR":
        elsewhere = tmp_path / "another profile"
        elsewhere.mkdir()
        (elsewhere / ".credentials.json").write_text("{}", encoding="utf-8")
        kept = f"$kept['{state}'] = '{elsewhere}'\n"
    elif state == "drive-gone":
        kept = "$kept['User/CLAUDE_CONFIG_DIR'] = 'NoSuchDrive:\\claude'\n"
    elif "/" in state:
        kept = f"$kept['{state}'] = 'fixture'\n"
    elif state == "settings-in-use":
        # Claude Code may hold the file, or replace it, while this reads it.
        (folder / "settings.json").write_text("{}", encoding="utf-8")
        kept = ("function Get-Content { [CmdletBinding()] param($LiteralPath, [switch]$Raw) "
                "Write-Error 'the file is in use' }\n")
    proc = ps.run("$kept = @{}\n" + kept + f"$Extractor='claude-only'\n$claudeShimMode=${'false' if state == 'codex' else 'true'}\n" + block
                  + '\n"AFTER"\n', extra_env=env)
    output = _output(proc)
    assert proc.returncode == 0 and "AFTER" in output, output
    assert (SIGNED_OUT in output.replace("\n", " ")) == said, output
    block = block.replace("\n", " ")
    assert RERUN in block


def test_the_printed_start_command_survives_a_space_in_a_path(tmp_path):
    """The way on that the refusal names: the command of a -fallback install."""
    variants = _bash_variants()
    if not variants:
        pytest.skip("Bash unavailable")
    shell = _Shell(variants[0], tmp_path)
    _stub(shell.bin / "uname", "echo Linux\n")
    _stub(shell.bin / "systemctl", "exit 1\n")
    launcher = shell.home / "my tools" / "pseudolife-mcp"
    launcher.parent.mkdir()
    _stub(launcher, "exit 1\n")
    block = _between("install-native.sh", "# >>> shim autostart >>>", "# <<< shim autostart <<<")
    proc = shell.run("step() { :; }\nensure_shim() { :; }\nCLIENT_ONLY=\nSHIM_OK=1\nEXTRACTOR=claude-fallback\n"
                     "claude_shim_mode=1\nSHIM_PORT=8082\nMODEL=fixture\nrepo='/src/my checkout'\n"
                     'SHIM_PATH="$HOME/my tools/pseudolife-mcp"\n' + block, strict="set -euo pipefail")
    output = proc.stdout + proc.stderr
    assert proc.returncode == 0, output
    for said in ("  Re-run later: ", "  Or start it manually: "):
        [line] = [line for line in output.splitlines() if line.startswith(said)]
        words = shlex.split(line.removeprefix(said))
        assert words[0].endswith("/my tools/pseudolife-mcp") and words[1] == "extractor-shim", output
        assert words[words.index("--repo") + 1] == "/src/my checkout", output


def test_powershell_prints_the_rerun_with_a_space_in_a_path(tmp_path):
    ps = _PowerShell(tmp_path)
    source = (ROOT / "ops" / "install-native.ps1").read_text(encoding="utf-8")
    lines = [line.strip() for line in source.splitlines()
             if line.strip().startswith(("$autostartArgs = ", "$typed = ", "$rerun = "))]
    assert len(lines) == 3 and source.count("& $typed $autostartArgs") == 2, lines
    proc = ps.run("$shimAutostartFamily='claude'; $ShimPort=8082; $Model='fixture'; $repo='C:\\my checkout'\n"
                  + "\n".join(lines) + "\n$rerun\n")
    assert proc.returncode == 0 and '--repo "C:\\my checkout" --port 8082' in proc.stdout, _output(proc)


def test_the_check_comes_before_every_download():
    text = (ROOT / "ops" / "install-native.sh").read_text(encoding="utf-8")
    check = text.index("# >>> extractor service check >>>")
    assert text.index('step "Extractor mode: $EXTRACTOR"') < check
    for later in ("# >>> disk check >>>", "# >>> daemon engine >>>", "# >>> create volumes >>>"):
        assert check < text.index(later), later
