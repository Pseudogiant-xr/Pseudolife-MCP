"""The Python Claude shim keeps each ``claude -p`` call apart from the user's
own Claude Code setup, and still answers through a CLI too old to know the
isolation flags."""

from __future__ import annotations

import importlib.util
import logging
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location(
    "claude_shim_isolation", REPO / "evals" / "claude_shim.py")
shim = importlib.util.module_from_spec(spec)
spec.loader.exec_module(shim)

BASE = ["-p", "--model", "m", "--output-format", "json", "--strict-mcp-config",
        "--mcp-config", '{"mcpServers":{}}', "--tools", ""]
ISOLATION = ["--safe-mode", "--no-session-persistence"]
OK = b'{"result":"OK"}'


def fake_cli(refuse=(), fail_with=None):
    """A ``_run`` that records each argv and refuses the named flags the way
    the real CLI's option parser does."""
    argvs = []

    def run(argv, payload):
        argvs.append(argv[1:])
        for flag in refuse:
            if flag in argv:
                return 1, b"", f"error: unknown option '{flag}'\n".encode()
        if fail_with:
            return 1, b"", fail_with.encode()
        return 0, OK, b""
    return run, argvs


def test_each_call_passes_the_isolation_flags():
    cli = shim.ClaudeCli(Path("claude"), "m", 30.0)
    cli._run, argvs = fake_cli()
    assert cli.chat("", "hi") == "OK"
    assert cli.chat("sys", "hi", effort="low") == "OK"
    assert argvs[0] == BASE + ISOLATION
    assert argvs[1][:-1] == BASE + ISOLATION + ["--effort", "low", "--system-prompt-file"]


def test_the_batch_launcher_path_passes_them_too(monkeypatch):
    monkeypatch.setattr(shim.sys, "platform", "win32")
    cli = shim.ClaudeCli(Path("claude.cmd"), "m", 30.0)
    cli._run, argvs = fake_cli(refuse=["--safe-mode"])
    assert cli.chat("first\nsecond", "hi") == "OK"
    # The prompt file outlives the retry: both attempts name it.
    assert [a[:len(BASE)] for a in argvs] == [BASE, BASE]
    assert argvs[0][len(BASE):len(BASE) + 2] == ISOLATION
    assert argvs[1][len(BASE)] == "--no-session-persistence"
    assert argvs[0][-2] == argvs[1][-2] == "--system-prompt-file"
    assert argvs[0][-1] == argvs[1][-1]


def test_a_cli_that_refuses_a_flag_is_called_again_without_it(caplog):
    cli = shim.ClaudeCli(Path("claude"), "m", 30.0)
    cli._run, argvs = fake_cli(refuse=["--safe-mode"])
    with caplog.at_level(logging.WARNING, logger="claude_shim"):
        assert cli.chat("", "hi") == "OK"
        assert cli.chat("", "hi") == "OK"
    without = BASE + ["--no-session-persistence"]
    assert argvs == [BASE + ISOLATION, without, without]
    notices = [r.getMessage() for r in caplog.records if "does not accept" in r.getMessage()]
    assert len(notices) == 1
    assert "hooks, installed plugins and CLAUDE.md files" in notices[0]
    assert "`claude update`" in notices[0]


def test_a_refused_flag_is_offered_again_after_the_health_interval(monkeypatch):
    cli = shim.ClaudeCli(Path("claude"), "m", 30.0)
    cli._run, argvs = fake_cli(refuse=["--safe-mode"])
    assert cli.chat("", "hi") == "OK"
    monkeypatch.setattr(cli, "_HEALTH_TTL", 0.0)
    cli._run, argvs = fake_cli()        # the CLI was updated meanwhile
    assert cli.chat("", "hi") == "OK"
    assert argvs == [BASE + ISOLATION]


def test_a_cli_that_refuses_both_flags_still_answers():
    cli = shim.ClaudeCli(Path("claude"), "m", 30.0)
    cli._run, argvs = fake_cli(refuse=ISOLATION)
    assert cli.chat("", "hi") == "OK"
    assert len(argvs) == 3 and argvs[-1] == BASE


def test_a_zero_retry_interval_still_drops_the_flag_for_the_call(monkeypatch):
    # A zero interval expires a refusal at once; the call itself must not
    # offer the refused flag again, or it would loop forever.
    cli = shim.ClaudeCli(Path("claude"), "m", 30.0)
    monkeypatch.setattr(cli, "_HEALTH_TTL", 0.0)
    cli._run, argvs = fake_cli(refuse=["--safe-mode"])
    assert cli.chat("", "hi") == "OK"
    assert argvs == [BASE + ISOLATION, BASE + ["--no-session-persistence"]]


@pytest.mark.parametrize("stderr", [
    "error: unknown option '--verbose'",
    "error: unknown option '--safe-modes'",
    "error: option '--safe-mode' cannot be used with '--bare'",
    "wrapper failed; the last run said error: unknown option '--safe-mode'",
    "claude: error: unknown option '--safe-mode' (cached)",
])
def test_any_other_failure_is_not_retried(stderr):
    cli = shim.ClaudeCli(Path("claude"), "m", 30.0)
    cli._run, argvs = fake_cli(fail_with=stderr)
    with pytest.raises(shim.CliCallFailed, match="rc=1"):
        cli.chat("", "hi")
    assert argvs == [BASE + ISOLATION]


SEE_CACHING = ["-c", "import os, sys; sys.stdout.write(os.environ.get('DISABLE_PROMPT_CACHING', 'unset'))"]


def test_each_call_runs_with_prompt_caching_off():
    # A real child process: the variable must reach what the shim spawns.
    import sys
    cli = shim.ClaudeCli(Path("claude"), "m", 30.0)
    assert cli._run([sys.executable, *SEE_CACHING], b"") == (0, b"1", b"")


def test_the_shim_turns_caching_off_even_when_its_own_environment_says_otherwise(monkeypatch):
    import sys
    monkeypatch.setenv("DISABLE_PROMPT_CACHING", "0")
    cli = shim.ClaudeCli(Path("claude"), "m", 30.0)
    assert cli._run([sys.executable, *SEE_CACHING], b"")[1] == b"1"
