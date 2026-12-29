"""Per-turn coordination digest: the plugin's prompt and start hooks read the
digest file the client's board adapter writes, and print each change once.

The turn path does no network I/O: the hook only reads a file. A quiet turn
prints nothing; a change prints once. The adapter that writes the digest is
the native client's (rust/shim/src/board/), tested there.
"""
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time

import pytest

from tests.hook_helpers import (ROOT, bash_exe, bash_run, isolated_env, prompt_program,  # noqa: F401
                                pwsh_run, write_token_file as _write_token_file)

# For the tests whose subject is the prompt hook.
by_script_and_client = pytest.mark.usefixtures("prompt_program")

STATIC_LINE = "Memory (PseudoLife) mid-session discipline"


def test_coordination_hooks_are_independent_of_memory_hooks():
    manifest = json.loads((ROOT / "plugin/hooks/hooks.json").read_text(encoding="utf-8"))["hooks"]
    prompts = [h for group in manifest["UserPromptSubmit"] for h in group["hooks"]]
    starts = [h for group in manifest["SessionStart"] for h in group["hooks"]]
    # SessionStart: the memory briefing, the memory-policy block, coordination.
    assert len(prompts) == 2 and len(starts) == 3
    assert any("coordination-prompt.sh" in h["command"] and "CoordinationPrompt" in h["commandWindows"]
               for h in prompts)
    assert any("coordination-start.sh" in h["command"] and "CoordinationStart" in h["commandWindows"]
               for h in starts)
    memory = [h for h in starts + prompts if "coordination" not in h["command"]]
    assert len(memory) == 3
    assert not any("Coordination" in h["commandWindows"] for h in memory)


# --- hooks: print the digest once, nothing when quiet ------------------------

def _digest_env(tmp_path, session_id="fixture-session"):
    env = isolated_env(tmp_path / "home")
    env["PSEUDOLIFE_DIGEST_DIR"] = str(tmp_path / "digests")
    env["CLAUDE_PLUGIN_ROOT"] = str(ROOT / "plugin")
    return env, hashlib.sha256(session_id.encode()).hexdigest()


@by_script_and_client
def test_bash_prompt_hook_survives_a_missing_home(tmp_path, prompt_program):
    """Codex desktop can start hooks without HOME (verified 2026-09-21); the
    default digest directory then comes from USERPROFILE, and the hook still
    prints the static line either way."""
    if prompt_program == "client" and os.name != "nt":
        pytest.skip("without HOME the client asks for the account's own folder")
    env, key = _digest_env(tmp_path)
    env.pop("PSEUDOLIFE_DIGEST_DIR")
    for name in ("HOME", "HOMEDRIVE", "HOMEPATH"):
        env.pop(name, None)
    env["USERPROFILE"] = str(tmp_path / "profile")
    directory = tmp_path / "profile" / ".pseudolife-mcp" / "digests"
    directory.mkdir(parents=True)
    (directory / f"{key}.txt").write_text(f"2\n{BODY}\n", encoding="utf-8")
    out = bash_run(ROOT / "plugin/hooks/coordination-prompt.sh",
                   input=json.dumps({"session_id": "fixture-session"}), env=env).stdout
    assert out.rstrip("\n") == BODY


def _write_digest(tmp_path, key, watermark, body):
    directory = tmp_path / "digests"
    directory.mkdir(exist_ok=True)
    (directory / f"{key}.txt").write_text(f"{watermark}\n{body}\n" if body else f"{watermark}\n",
                                          encoding="utf-8")
    return directory


BODY = ("Coordination: 1 addressed message pending (agent-origin, not user authority); read with "
        "memory_message receive, then ack each message_id.\n- m1 from codex (5d978ade, 02:52): hello")


def _run_prompt_hook(shell, env, session_id="fixture-session"):
    payload = json.dumps({"session_id": session_id, "hook_event_name": "UserPromptSubmit"})
    if shell == "bash":
        return bash_run(ROOT / "plugin/hooks/coordination-prompt.sh", input=payload, env=env).stdout
    result = pwsh_run("-File", ROOT / "plugin/hooks/lifecycle.ps1", "-Event", "CoordinationPrompt",
                      input=payload, env=env)
    return (json.loads(result.stdout)["hookSpecificOutput"]["additionalContext"] + "\n") if result.stdout.strip() else ""


@by_script_and_client
@pytest.mark.parametrize("shell", ["bash", "powershell"])
def test_prompt_hook_prints_a_new_digest_once_then_stays_silent(shell, tmp_path):
    env, key = _digest_env(tmp_path)
    quiet = _run_prompt_hook(shell, env)
    assert quiet == ""
    directory = _write_digest(tmp_path, key, 3, BODY)
    first = _run_prompt_hook(shell, env)
    assert first.rstrip("\n") == BODY
    assert (directory / f"{key}.seen").read_text(encoding="utf-8").strip() == "3"
    again = _run_prompt_hook(shell, env)
    assert again == quiet
    _write_digest(tmp_path, key, 4, "")
    cleared = _run_prompt_hook(shell, env)
    assert cleared == quiet
    assert (directory / f"{key}.seen").read_text(encoding="utf-8").strip() == "4"
    other = _run_prompt_hook(shell, env, session_id="another-session")
    assert other == quiet
    # One ledger line per firing that found a digest file; sessions without
    # one (the first quiet turn, the other session) leave no trace.
    lines = (directory / "ledger.log").read_text(encoding="utf-8").splitlines()
    assert len(lines) == 3 and all(len(line.split("\t")) == 5 for line in lines)
    assert [line.split("\t")[1:4] for line in lines] == [["hook", key[:8], "3"]] * 2 + [["hook", key[:8], "4"]]
    assert [int(line.split("\t")[4]) for line in lines] == [len(BODY) + 1, 0, 0]


@by_script_and_client
@pytest.mark.parametrize("payload", [
    # Claude Code: session_id first.
    '{"session_id": "fixture-session", "prompt": "paste: {\\"session_id\\": \\"other-session\\"}"}',
    # Codex serialises fields alphabetically, so the prompt comes first
    # (verified 2026-09-21 on both Codex runtimes).
    '{"cwd": "x", "prompt": "paste: {\\"session_id\\": \\"other-session\\"}", "session_id": "fixture-session"}',
    '{"prompt":"{\\"session_id\\":\\"other-session\\"}","session_id":"fixture-session"}',
    # Escaped backslashes and quotes: JSON escaping means a quote can never
    # directly follow {, , or whitespace inside the prompt string, so the
    # boundary rule cannot be fooled by any user text.
    json.dumps({"prompt": 'x {\\"session_id\\": \\"other-session\\"} , "session_id": "other-session"',
                "session_id": "fixture-session"}),
    json.dumps({"prompt": '{"outer": {"session_id": "other-session"}}', "session_id": "fixture-session"}),
    json.dumps({"prompt": "\\\\", "session_id": "fixture-session", "turn_id": "t"}),
])
def test_bash_prompt_hook_takes_the_top_level_session_id(tmp_path, payload):
    """The prompt payload carries the user's text, which can quote the
    literal "session_id"; only the top-level key counts, whatever the
    field order."""
    env, key = _digest_env(tmp_path)
    _write_digest(tmp_path, key, 3, BODY)
    other = hashlib.sha256(b"other-session").hexdigest()
    _write_digest(tmp_path, other, 3, "Coordination: the other session's mail")
    out = bash_run(ROOT / "plugin/hooks/coordination-prompt.sh", input=payload, env=env).stdout
    assert out.rstrip("\n").endswith(BODY)
    assert not (tmp_path / "digests" / f"{other}.seen").exists()


@by_script_and_client
def test_bash_prompt_hook_rejects_odd_session_id_shapes(tmp_path):
    env, key = _digest_env(tmp_path)
    odd = "fixture session/../x"
    _write_digest(tmp_path, hashlib.sha256(odd.encode()).hexdigest(), 3, BODY)
    out = bash_run(ROOT / "plugin/hooks/coordination-prompt.sh",
                   input=json.dumps({"session_id": odd}), env=env).stdout
    assert out == ""


@by_script_and_client
@pytest.mark.parametrize("shell", ["bash", "powershell"])
def test_prompt_hook_ignores_a_malformed_digest_and_never_fails(shell, tmp_path):
    env, key = _digest_env(tmp_path)
    directory = _write_digest(tmp_path, key, "not-a-number", BODY)
    assert _run_prompt_hook(shell, env) == ""
    (directory / f"{key}.seen").write_text("garbage")
    _write_digest(tmp_path, key, 2, BODY)
    assert _run_prompt_hook(shell, env).rstrip("\n").endswith(BODY)


@by_script_and_client
@pytest.mark.parametrize("shell", ["bash", "powershell"])
@pytest.mark.parametrize("source,reprinted", [("compact", True), ("resume", True), ("clear", True),
                                              ("startup", False)])
def test_session_start_reprints_the_digest_and_leaves_the_markers_alone(
        shell, source, reprinted, tmp_path):
    """A resumed, compacted or cleared conversation lost the digest it saw,
    so the next prompt prints it again. SessionStart asks for that with a
    ``.reprint`` flag and leaves ``.seen`` and ``.ring`` as they are: with
    ``.seen`` deleted, a ring for mail already seen read as unseen and later
    plain mail woke the idle session (#522 review), and deleting the ring
    instead raced the shim's own ring writes (#534 review)."""
    env, key = _digest_env(tmp_path)
    env["PSEUDOLIFE_MCP_DAEMON_URL"] = "http://127.0.0.1:9"
    directory = _write_digest(tmp_path, key, 3, BODY)
    seen = directory / f"{key}.seen"
    seen.write_text("3\n")
    ring = directory / f"{key}.ring"
    ring.write_text("3\nrung urgent\n")
    _run_start_hook(shell, env, source)
    assert seen.read_text() == "3\n"
    assert ring.read_text() == "3\nrung urgent\n"
    assert _run_prompt_hook(shell, env).rstrip("\n") == (BODY if reprinted else "")
    assert seen.read_text().strip() == "3"
    assert not (directory / f"{key}.reprint").exists()
    assert _run_prompt_hook(shell, env) == ""


@by_script_and_client
@pytest.mark.parametrize("shell", ["bash", "powershell"])
def test_a_digest_shown_after_the_restart_is_not_reprinted(shell, tmp_path):
    """The flag names the marker SessionStart found. A wake or a hint that
    showed the digest after the restart moved the marker past it, so the
    next prompt does not print that mail a second time."""
    env, key = _digest_env(tmp_path)
    env["PSEUDOLIFE_MCP_DAEMON_URL"] = "http://127.0.0.1:9"
    directory = _write_digest(tmp_path, key, 3, BODY)
    (directory / f"{key}.seen").write_text("2\n")
    _run_start_hook(shell, env, "compact")
    (directory / f"{key}.seen").write_text("3\n")   # a wake printed watermark 3
    assert _run_prompt_hook(shell, env) == ""
    assert not (directory / f"{key}.reprint").exists()


@by_script_and_client
@pytest.mark.parametrize("shell", ["bash", "powershell"])
@pytest.mark.parametrize("flag", ["", "garbage\n", "-1\n"])
def test_a_flag_that_names_no_marker_still_reprints(shell, flag, tmp_path):
    """A flag cut short or garbled still asks for the reprint, in both
    hook runtimes alike."""
    env, key = _digest_env(tmp_path)
    directory = _write_digest(tmp_path, key, 3, BODY)
    (directory / f"{key}.seen").write_text("3\n")
    (directory / f"{key}.reprint").write_text(flag)
    assert _run_prompt_hook(shell, env).rstrip("\n") == BODY
    assert not (directory / f"{key}.reprint").exists()


# --- Claude Code: the digest key survives /clear and in-session /resume -----
#
# Claude Code keeps a stdio MCP server's CLAUDE_CODE_SESSION_ID for the life
# of the process, while hooks get the current session id, which /clear and
# /resume change (code.claude.com/docs/en/env-vars.md, verified 2026-09-23).
# The shim writes its digest under its spawn-time id, so the hooks map every
# later session of the same process back to that key through a record named
# by CLAUDE_PID, which Claude Code exports to hooks but not to MCP servers.

def _sha(session_id):
    return hashlib.sha256(session_id.encode()).hexdigest()


def _plant(path, text):
    """A record or marker as the bash hooks write one: LF line ends, which a
    Windows text-mode write would turn into CRLF (and the hooks reject)."""
    path.write_bytes(text.encode("utf-8"))


def _claude_env(tmp_path, pid=None):
    """A live PID by default (this test process), so the hooks can read the
    process creation identity a /clear or /resume handoff is bound to."""
    pid = str(os.getpid()) if pid is None else pid
    env, _ = _digest_env(tmp_path)
    env["PSEUDOLIFE_MCP_DAEMON_URL"] = "http://127.0.0.1:9"  # session hooks' curl fails fast
    env["CLAUDE_PID"] = pid
    # A suite run from a Claude Code session inherits that session's id.
    env.pop("CLAUDE_CODE_SESSION_ID", None)
    return env


def _claude_hook(script, env, session_id, **fields):
    """Run one plugin hook the way Claude Code does: the env id matches the
    stdin session_id unless a test overrides it."""
    env = {**env}
    env.setdefault("CLAUDE_CODE_SESSION_ID", session_id)
    payload = json.dumps({"session_id": session_id, **fields})
    return bash_run(ROOT / f"plugin/hooks/{script}", input=payload, env=env).stdout


@by_script_and_client
def test_prompt_hook_follows_the_shim_digest_across_clear(tmp_path):
    env = _claude_env(tmp_path)
    directory = _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    _claude_hook("coordination-start.sh", env, "launch-session", source="startup")
    first = _claude_hook("coordination-prompt.sh", env, "launch-session")
    assert first.rstrip("\n").endswith(BODY)

    _claude_hook("session-end.sh", env, "launch-session", reason="clear")
    _claude_hook("coordination-start.sh", env, "cleared-session", source="clear")
    # The cleared conversation never saw the pending mail: it prints again.
    after_clear = _claude_hook("coordination-prompt.sh", env, "cleared-session")
    assert after_clear.rstrip("\n").endswith(BODY)
    assert _claude_hook("coordination-prompt.sh", env, "cleared-session") == ""
    # Compaction keeps the session id and the process's record.
    _claude_hook("coordination-start.sh", env, "cleared-session", source="compact")
    after_compact = _claude_hook("coordination-prompt.sh", env, "cleared-session")
    assert after_compact.rstrip("\n").endswith(BODY)

    _claude_hook("session-end.sh", env, "cleared-session", reason="clear")
    _claude_hook("coordination-start.sh", env, "cleared-again", source="clear")
    _claude_hook("coordination-prompt.sh", env, "cleared-again")
    _write_digest(tmp_path, _sha("launch-session"), 4, "Coordination: newer mail")
    newer = _claude_hook("coordination-prompt.sh", env, "cleared-again")
    assert newer.rstrip("\n").endswith("Coordination: newer mail")
    assert (directory / f"{_sha('launch-session')}.seen").read_text(encoding="utf-8").strip() == "4"
    assert not (directory / f"{_sha('cleared-session')}.seen").exists()
    assert not (directory / f"{_sha('cleared-again')}.seen").exists()


@pytest.mark.parametrize("left_behind", [False, True])
def test_first_clear_after_a_hook_upgrade_links_the_running_session(left_behind, tmp_path):
    """A session launched under the previous hooks (or before the plugin was
    enabled) has no record of its own; its first /clear names the shim's key
    from the session that is ending, replacing any record another process
    with this PID left behind."""
    env = _claude_env(tmp_path)
    directory = _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    if left_behind:
        _write_digest(tmp_path, _sha("dead-launch"), 9, "Coordination: a dead shim's mail")
        _plant(directory / f"claude-{env['CLAUDE_PID']}.host", f"{_sha('dead-launch')}\n{_sha('dead-last')}\n")
    _claude_hook("session-end.sh", env, "launch-session", reason="clear")
    _claude_hook("coordination-start.sh", env, "cleared-session", source="clear")
    assert _claude_hook("coordination-prompt.sh", env, "cleared-session").rstrip("\n").endswith(BODY)


def test_in_session_resume_keeps_the_shim_digest_over_a_leftover_file(tmp_path):
    """/resume inside a running session switches the hook's session id; the
    resumed conversation's own digest, left by the shim of the process that
    last ran it, is stale."""
    env = _claude_env(tmp_path)
    _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    _write_digest(tmp_path, _sha("older-session"), 9, "Coordination: a dead shim's mail")
    _claude_hook("coordination-start.sh", env, "launch-session", source="startup")
    _claude_hook("coordination-prompt.sh", env, "launch-session")
    _claude_hook("session-end.sh", env, "launch-session", reason="resume")
    _claude_hook("coordination-start.sh", env, "older-session", source="resume")
    resumed = _claude_hook("coordination-prompt.sh", env, "older-session")
    assert resumed.rstrip("\n").endswith(BODY)
    assert "dead shim" not in resumed


def _genuine_resume_handoff(tmp_path, env):
    """This process's launch session, then its SessionEnd for /resume: a
    record and a handoff exactly as the hooks write them."""
    directory = _write_digest(tmp_path, _sha("launch-session"), 9, "Coordination: the launch session's mail")
    _claude_hook("coordination-start.sh", env, "launch-session", source="startup")
    _claude_hook("session-end.sh", env, "launch-session", reason="resume")
    return directory, directory / f"claude-{env['CLAUDE_PID']}.switch"


@pytest.mark.parametrize("line,value", [
    (0, "stale"),       # older than a minute
    (0, "future"),      # dated ahead of the clock
    (0, "08"),          # not a date +%s stamp; bash would abort on it as octal
    (1, "elsewhere"),   # written by another process with this PID (Codex review, 2026-09-24)
    (2, "elsewhere"),   # handed off from a session the record is not confirmed for
])
def test_resume_carries_the_record_only_on_this_process_handoff(line, value, tmp_path):
    env = _claude_env(tmp_path)
    directory, switch = _genuine_resume_handoff(tmp_path, env)
    lines = switch.read_text(encoding="utf-8").splitlines()
    assert len(lines) == 3
    lines[line] = {"stale": "1000000000", "future": str(int(time.time()) + 3600), "08": "08",
                   "elsewhere": _sha("elsewhere")}[value]
    _plant(switch, "\n".join(lines) + "\n")
    _write_digest(tmp_path, _sha("resumed-session"), 3, BODY)
    # No daemon answers here, so the gated check-in adds nothing; the record
    # handling below is what this test is about.
    assert _claude_hook("coordination-start.sh", env, "resumed-session", source="resume") == ""
    resumed = _claude_hook("coordination-prompt.sh", env, "resumed-session")
    assert resumed.rstrip("\n").endswith(BODY)
    assert "launch session" not in resumed
    assert not switch.exists()


@pytest.mark.parametrize("source", ["startup", "fork"])
def test_a_launch_never_carries_a_record(source, tmp_path):
    env = _claude_env(tmp_path)
    _, switch = _genuine_resume_handoff(tmp_path, env)
    _write_digest(tmp_path, _sha("new-session"), 3, BODY)
    _claude_hook("coordination-start.sh", env, "new-session", source=source)
    fresh = _claude_hook("coordination-prompt.sh", env, "new-session")
    assert fresh.rstrip("\n").endswith(BODY)
    assert "launch session" not in fresh
    assert not switch.exists()


def test_a_handoff_written_by_another_live_process_is_refused(tmp_path):
    """PID reuse as the creation identity sees it: a record and handoff this
    process wrote, presented under another live process's PID."""
    env = _claude_env(tmp_path)
    directory, switch = _genuine_resume_handoff(tmp_path, env)
    other = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"])
    try:
        for suffix in ("host", "switch"):
            source = directory / f"claude-{env['CLAUDE_PID']}.{suffix}"
            source.rename(directory / f"claude-{other.pid}.{suffix}")
        env = {**env, "CLAUDE_PID": str(other.pid)}
        _write_digest(tmp_path, _sha("resumed-session"), 3, BODY)
        _claude_hook("coordination-start.sh", env, "resumed-session", source="resume")
        resumed = _claude_hook("coordination-prompt.sh", env, "resumed-session")
    finally:
        other.kill()
        other.wait()
    assert resumed.rstrip("\n").endswith(BODY)
    assert "launch session" not in resumed


def test_without_a_creation_identity_the_record_is_not_carried(tmp_path):
    """Where this process cannot be told apart from a later one with its PID,
    /clear and /resume fail closed: the next session starts from its own key."""
    env = _claude_env(tmp_path, pid="4000000000")  # no such process
    directory = _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    _claude_hook("coordination-start.sh", env, "launch-session", source="startup")
    _claude_hook("session-end.sh", env, "launch-session", reason="clear")
    switch = directory / "claude-4000000000.switch"
    assert not switch.exists()
    # Nor does a handoff naming the empty identity get through.
    _plant(switch, f"{int(time.time())}\n{_sha('')}\n{_sha('launch-session')}\n")
    _claude_hook("coordination-start.sh", env, "cleared-session", source="clear")
    assert _claude_hook("coordination-prompt.sh", env, "cleared-session") == ""


def test_compaction_does_not_adopt_a_record_confirmed_for_another_session(tmp_path):
    env = _claude_env(tmp_path)
    record = tmp_path / "digests" / f"claude-{env['CLAUDE_PID']}.host"
    _write_digest(tmp_path, _sha("other-launch"), 9, "Coordination: another session's mail")
    _plant(record, f"{_sha('other-launch')}\n{_sha('other-session')}\n")
    _write_digest(tmp_path, _sha("this-session"), 3, BODY)
    _claude_hook("coordination-start.sh", env, "this-session", source="compact")
    own = _claude_hook("coordination-prompt.sh", env, "this-session")
    assert own.rstrip("\n").endswith(BODY)
    lines = record.read_text(encoding="utf-8").splitlines()
    assert lines[:2] == [_sha("this-session")] * 2
    assert len(lines) == 4 and re.fullmatch(r"[0-9a-f]{64}", lines[2])  # this process's identity
    assert re.fullmatch(EXPIRY_LINE, lines[3])


# Claude Code gives every plugin SessionEnd hook 1.5 s, whatever hooks.json
# asks for: the SessionEnd budget is shared and only a settings.json
# `timeout` raises it (code.claude.com/docs/en/hooks.md). Measured on
# 2.1.280 on 2026-09-27: a plugin hook with `"timeout": 10` was cancelled at
# 1.51 s, while a settings.json hook with `"timeout": 60` ran for the 8.7 s
# it asked for. The handoff record must land inside that budget, so the
# process creation identity it is bound to is measured once at SessionStart
# (line 3 of the process record) and read back at SessionEnd; `ps -W`, the
# only probe of a Windows PID under Git Bash, took 1.6-3.5 s a call on the
# loaded 2026-09-23 test machine (65 ms idle on 2026-09-27).
#
# The identity text is not stable for ever: Git Bash's `ps -W` prints a
# process's start as HH:MM:SS for its first 24 hours and as "Mon DD" after
# (msys2-runtime winsup/utils/ps.cc), both in local time, and macOS's
# `ps -o lstart` is local time too (code review of #429, 2026-09-28). Line 4
# says until when (epoch seconds) line 3 reads the same, and under which UTC
# offset; `0 -` is an identity that never changes (Linux's boot id and start
# ticks). SessionEnd trusts line 3 only inside that window.
PLUGIN_SESSION_END_BUDGET = 1.5
EXPIRY_LINE = r"[0-9]{1,12} (-|[+-][0-9]{4})"


def _bash_now_and_zone():
    out = subprocess.run([bash_exe(), "-c", "date '+%s %z'"], capture_output=True, text=True,
                         check=True, timeout=60).stdout.split()
    return int(out[0]), out[1]


def _other_zone(zone):
    return "+0000" if zone != "+0000" else "+0100"


def test_session_start_records_the_creation_identity_session_end_hands_off(tmp_path):
    env = _claude_env(tmp_path)
    directory = _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    _claude_hook("coordination-start.sh", env, "launch-session", source="startup")
    record = directory / f"claude-{env['CLAUDE_PID']}.host"
    lines = record.read_text(encoding="utf-8").splitlines()
    assert lines[:2] == [_sha("launch-session")] * 2
    assert len(lines) == 4 and re.fullmatch(r"[0-9a-f]{64}", lines[2])
    assert re.fullmatch(EXPIRY_LINE, lines[3])
    # A planted identity tells a read of the record from a fresh measurement.
    _plant(record, f"{lines[0]}\n{lines[1]}\n{_sha('planted identity')}\n{lines[3]}\n")
    # An invalid daemon URL skips the episode-close request, so the timing
    # below is the handoff work alone.
    env["PSEUDOLIFE_MCP_DAEMON_URL"] = "ftp://invalid"
    timings = []
    for _ in range(3):
        started = time.monotonic()
        _claude_hook("session-end.sh", env, "launch-session", reason="clear")
        timings.append(time.monotonic() - started)
        switch = (directory / f"claude-{env['CLAUDE_PID']}.switch").read_text(encoding="utf-8").splitlines()
        assert switch[1:] == [_sha("planted identity"), _sha("launch-session")]
    if not os.environ.get("CI"):
        # Not on a CI runner: windows-latest spent 19 s on this script's
        # process creation alone (run 35603265565, 2026-09-21). The fastest
        # of three: a single run beside another session's full suite took
        # 1.8 s on 2026-09-28, all of it process creation; that no `ps -W`
        # runs here is pinned by the stub tests below, not by this clock.
        assert min(timings) < PLUGIN_SESSION_END_BUDGET, timings


@pytest.mark.parametrize("expiry,trusted", [
    ("{later} {zone}", True),     # inside the window, same UTC offset
    ("0 {zone}", True),           # a start that no longer changes form ("Mon DD", macOS)
    ("0 -", True),                # absolute (Linux)
    ("{past} {zone}", False),     # past it: `ps -W` now prints the start as "Mon DD"
    ("{later} {other}", False),   # the UTC offset moved (a DST change): local times shifted
    (None, False),                # no line 4
    ("{later}", False),           # malformed
    ("{later} {zone} x", False),
    ("08x {zone}", False),
])
def test_session_end_trusts_the_recorded_identity_only_inside_its_window(expiry, trusted, tmp_path):
    env = _claude_env(tmp_path)
    directory = _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    now, zone = _bash_now_and_zone()
    record = f"{_sha('launch-session')}\n{_sha('launch-session')}\n{_sha('planted identity')}\n"
    if expiry is not None:
        record += expiry.format(later=now + 3600, past=now - 5, zone=zone, other=_other_zone(zone)) + "\n"
    _plant(directory / f"claude-{env['CLAUDE_PID']}.host", record)
    _claude_hook("session-end.sh", env, "launch-session", reason="clear")
    switch = (directory / f"claude-{env['CLAUDE_PID']}.switch").read_text(encoding="utf-8").splitlines()
    assert switch[2] == _sha("launch-session")
    if trusted:
        assert switch[1] == _sha("planted identity")
    else:
        # Measured afresh, so the next SessionStart's own measurement matches.
        assert re.fullmatch(r"[0-9a-f]{64}", switch[1]) and switch[1] != _sha("planted identity")
        _claude_hook("coordination-start.sh", env, "cleared-session", source="clear")
        assert _claude_hook("coordination-prompt.sh", env, "cleared-session").rstrip("\n").endswith(BODY)


def _identity_expiry(row, ostype):
    """Run coordination-start.sh's identity_expiry on one identity line."""
    script = (ROOT / "plugin/hooks/coordination-start.sh").read_text(encoding="utf-8")
    function = re.search(r"^identity_expiry\(\) \{.*?^\}$", script, re.M | re.S)[0]
    return subprocess.run([bash_exe(), "-c", f'{function}\nOSTYPE={ostype}\nidentity_expiry "$1"', "-", row],
                          capture_output=True, text=True, check=True, timeout=60).stdout


def _gnu_date():
    """The HH:MM:SS branch runs only under Git Bash, whose `date` is GNU's;
    macOS's BSD `date` has no -d (the CI macOS lane, 2026-09-28)."""
    return subprocess.run([bash_exe(), "-c", "date -d 12:00:00 +%s"], capture_output=True,
                          timeout=60).returncode == 0


def test_identity_expiry_of_a_start_under_24_hours_old():
    if not _gnu_date():
        pytest.skip("GNU date (Git Bash's) is needed to resolve an HH:MM:SS start")
    now, zone = _bash_now_and_zone()
    started = time.localtime(now - 600)
    stime = time.strftime("%H:%M:%S", started)
    row = f"  4229792       0       0      35488  ?              0 {stime} C:\\Claude\\claude.exe"
    flagged = f"I 4229792       0       0      35488  ?              0 {stime} C:\\Claude\\claude.exe"
    for line in (row, flagged):
        until, offset = _identity_expiry(line, "msys").split()
        # 24 h from the start, less an hour (DST) and two minutes (handoff).
        assert abs(int(until) - (now - 600 + 86400 - 3720)) <= 60, (line, until)
        assert offset == zone


def test_identity_expiry_of_the_stable_forms():
    _, zone = _bash_now_and_zone()
    older = f"  4229792       0       0      35488  ?              0 Sep 27 C:\\Program Files\\claude.exe"
    assert _identity_expiry(older, "msys") == f"0 {zone}"
    assert _identity_expiry("Sat Sep 27 14:03:22 2026", "darwin24") == f"0 {zone}"
    assert _identity_expiry("0b5e2a1c-boot 123456", "linux-gnu") == "0 -"


# A stand-in for Git Bash's `ps -W`: an exported bash function wins over
# PATH, which Git's bin/bash.exe launcher rewrites. Each call is counted.
# The first prints the start as HH:MM:SS, 30 s ahead of the time of day, so
# the process is 30 s short of 24 hours old; later calls print it as "Mon
# DD" (after the 24-hour mark) unless PS_STUB_FIXED keeps the first form.
_PS_STUB = r"""() {
    local n=0 stime
    [ -f "$PS_STUB_CALLS" ] && n=$(cat "$PS_STUB_CALLS")
    echo $((n + 1)) > "$PS_STUB_CALLS"
    [ "$n" = 0 ] && date -d '+30 seconds' +%H:%M:%S > "$PS_STUB_CALLS.first"
    stime=$(cat "$PS_STUB_CALLS.first")
    [ "$n" = 0 ] || [ -n "$PS_STUB_FIXED" ] || stime='Sep 27'
    echo '      PID    PPID    PGID     WINPID   TTY         UID    STIME COMMAND'
    printf '  4229792       0       0      %s  ?              0 %s C:\\Claude\\claude.exe\n' "$CLAUDE_PID" "$stime"
}"""


def _ps_stub_env(tmp_path, **extra):
    env = _claude_env(tmp_path, pid="35488")
    env.update({"BASH_FUNC_ps%%": _PS_STUB, "PS_STUB_CALLS": str(tmp_path / "ps-calls"), **extra})
    return env


@pytest.mark.skipif(os.name != "nt", reason="the Git Bash `ps -W` identity")
def test_a_clear_after_the_24_hour_mark_still_carries_the_record(tmp_path):
    """Code review of #429: a process that turns 24 hours old between its
    SessionStart and a /clear prints its start in another form, so the
    identity cached at SessionStart no longer matches. SessionEnd must see
    the cache has expired and measure afresh, and the handoff must carry."""
    env = _ps_stub_env(tmp_path)
    directory = _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    _claude_hook("coordination-start.sh", env, "launch-session", source="startup")
    _claude_hook("session-end.sh", env, "launch-session", reason="clear")
    _claude_hook("coordination-start.sh", env, "cleared-session", source="clear")
    record = (directory / "claude-35488.host").read_text(encoding="utf-8").splitlines()
    assert record[:2] == [_sha("launch-session"), _sha("cleared-session")]  # carried
    assert _claude_hook("coordination-prompt.sh", env, "cleared-session").rstrip("\n").endswith(BODY)
    assert (tmp_path / "ps-calls").read_text().strip() == "3"  # start, end (expired), start


@pytest.mark.skipif(os.name != "nt", reason="the Git Bash `ps -W` identity")
def test_session_end_skips_ps_while_the_cached_identity_holds(tmp_path):
    env = _ps_stub_env(tmp_path, PS_STUB_FIXED="1")
    # A start 30 s ahead of the time of day reads as yesterday: expired. Plant
    # a start ten minutes ago instead, so the cache is good for most of a day.
    (tmp_path / "ps-calls").write_text("1\n")
    (tmp_path / "ps-calls.first").write_text(time.strftime("%H:%M:%S", time.localtime(time.time() - 600)) + "\n")
    directory = _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    _claude_hook("coordination-start.sh", env, "launch-session", source="startup")
    _claude_hook("session-end.sh", env, "launch-session", reason="clear")
    _claude_hook("coordination-start.sh", env, "cleared-session", source="clear")
    assert (tmp_path / "ps-calls").read_text().strip() == "3"  # 1 planted + start + start: none at the end
    assert _claude_hook("coordination-prompt.sh", env, "cleared-session").rstrip("\n").endswith(BODY)
    assert (directory / "claude-35488.host").read_text(encoding="utf-8").splitlines()[1] == _sha("cleared-session")


def test_session_end_measures_the_identity_when_the_record_carries_none(tmp_path):
    """A record written by the previous hooks has two lines: the handoff
    still works, measured at SessionEnd as before."""
    env = _claude_env(tmp_path)
    directory = _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    _plant(directory / f"claude-{env['CLAUDE_PID']}.host",
           f"{_sha('launch-session')}\n{_sha('launch-session')}\n")
    _claude_hook("session-end.sh", env, "launch-session", reason="clear")
    switch = (directory / f"claude-{env['CLAUDE_PID']}.switch").read_text(encoding="utf-8").splitlines()
    assert len(switch) == 3 and re.fullmatch(r"[0-9a-f]{64}", switch[1])
    assert switch[2] == _sha("launch-session")
    _claude_hook("coordination-start.sh", env, "cleared-session", source="clear")
    assert _claude_hook("coordination-prompt.sh", env, "cleared-session").rstrip("\n").endswith(BODY)


def test_a_resume_handoff_left_by_a_dead_process_with_the_same_pid_is_not_trusted(tmp_path):
    """Codex review of #351 (2026-09-24): a process that wrote its /resume
    handoff and exited, then a new process that reused the PID and launched
    with --resume within the minute, kept the dead process's record and
    printed its mail. Files as the bash hooks write them (LF)."""
    env = _claude_env(tmp_path)
    pid = env["CLAUDE_PID"]
    directory = _write_digest(tmp_path, _sha("dead-launch"), 9, "Coordination: a dead shim's mail")
    _plant(directory / f"claude-{pid}.host", f"{_sha('dead-launch')}\n{_sha('dead-last')}\n")
    _plant(directory / f"claude-{pid}.switch",
           f"{int(time.time())}\n{_sha('another process')}\n{_sha('dead-last')}\n")
    _write_digest(tmp_path, _sha("new-session"), 3, BODY)
    _claude_hook("coordination-start.sh", env, "new-session", source="resume")
    fresh = _claude_hook("coordination-prompt.sh", env, "new-session")
    assert fresh.rstrip("\n").endswith(BODY)
    assert "dead shim" not in fresh


@by_script_and_client
@pytest.mark.parametrize("pid", ["12x", "4242 "])
def test_a_malformed_claude_pid_names_no_record(pid, tmp_path):
    env = _claude_env(tmp_path, pid=pid)
    directory = _write_digest(tmp_path, _sha("other-session"), 3, "Coordination: another process's mail")
    record = directory / f"claude-{pid}.host"
    _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    # Confirmed for this session: only the digits check keeps the prompt
    # hook from following it.
    _plant(record, f"{_sha('other-session')}\n{_sha('launch-session')}\n")
    own = _claude_hook("coordination-prompt.sh", env, "launch-session")
    assert own.rstrip("\n").endswith(BODY)
    # Confirmed for no session here: only the digits check keeps the session
    # hooks from rewriting it.
    unconfirmed = f"{_sha('other-session')}\n{_sha('elsewhere')}\n"
    _plant(record, unconfirmed)
    _claude_hook("coordination-start.sh", env, "launch-session", source="startup")
    _claude_hook("session-end.sh", env, "launch-session", reason="resume")
    assert not (directory / f"claude-{pid}.switch").exists()
    assert record.read_text(encoding="utf-8") == unconfirmed


@by_script_and_client
def test_prompt_hook_ignores_a_symlinked_process_record(tmp_path):
    env = _claude_env(tmp_path)
    directory = _write_digest(tmp_path, _sha("other-session"), 3, "Coordination: another process's mail")
    target = tmp_path / "elsewhere.host"
    _plant(target, f"{_sha('other-session')}\n{_sha('launch-session')}\n")
    try:
        (directory / f"claude-{env['CLAUDE_PID']}.host").symlink_to(target)
    except OSError:
        pytest.skip("this platform or account cannot create symlinks")
    _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    assert _claude_hook("coordination-prompt.sh", env, "launch-session").rstrip("\n").endswith(BODY)


@by_script_and_client
def test_a_nested_host_that_inherited_claude_pid_neither_writes_nor_follows_it(tmp_path):
    """A Codex run started from a Claude Bash command inherits CLAUDE_PID and
    CLAUDE_CODE_SESSION_ID from the outer session; its own session_id differs,
    so the outer session's record is left alone and not followed."""
    env = _claude_env(tmp_path)
    env["CLAUDE_CODE_SESSION_ID"] = "outer-session"
    record = tmp_path / "digests" / f"claude-{env['CLAUDE_PID']}.host"
    directory = _write_digest(tmp_path, _sha("outer-session"), 3, "Coordination: the outer session's mail")
    _claude_hook("session-end.sh", env, "codex-thread", reason="clear")
    _claude_hook("session-end.sh", env, "codex-thread", reason="resume")
    assert not record.exists()
    assert not (directory / f"claude-{env['CLAUDE_PID']}.switch").exists()
    # Confirmed for the nested session's id, so only the env==stdin guard
    # keeps it from being followed.
    planted = f"{_sha('outer-session')}\n{_sha('codex-thread')}\n"
    _plant(record, planted)
    _write_digest(tmp_path, _sha("codex-thread"), 3, BODY)
    _claude_hook("coordination-start.sh", env, "codex-thread", source="startup")
    own = _claude_hook("coordination-prompt.sh", env, "codex-thread")
    assert own.rstrip("\n").endswith(BODY)
    assert record.read_text(encoding="utf-8") == planted


@by_script_and_client
@pytest.mark.parametrize("record", [
    "../../escape\n{own}\n", "\n{own}\n", "ABCDEF" * 11 + "\n{own}\n", "abc\n{own}\n",
    "../" + "a" * 61 + "\n{own}\n",  # 64 characters, not all hex
    # Well formed, but confirmed for another session: the state a record
    # left by a dead process with this PID is in until a hook replaces it.
    "{other}\n{elsewhere}\n",
])
def test_prompt_hook_ignores_a_malformed_or_unconfirmed_process_record(record, tmp_path):
    env = _claude_env(tmp_path)
    directory = _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    _write_digest(tmp_path, _sha("other"), 9, "Coordination: another session's mail")
    _plant(directory / f"claude-{env['CLAUDE_PID']}.host",
           record.format(own=_sha("launch-session"), other=_sha("other"), elsewhere=_sha("elsewhere")))
    assert _claude_hook("coordination-prompt.sh", env, "launch-session").rstrip("\n").endswith(BODY)


def test_session_start_sweeps_only_month_old_process_records(tmp_path):
    env = _claude_env(tmp_path)
    directory = _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
    stale_key = _sha("stale-session")
    _write_digest(tmp_path, stale_key, 1, "Coordination: old")
    swept = [directory / name for name in (
        "claude-1.host", "claude-1.switch", "claude-1.host.777", "claude-1.switch.778")]
    kept = [directory / name for name in (
        "claude-2.host", f"{stale_key}.txt", f"{stale_key}.seen", "ledger.log")]
    for path in swept + kept[:1] + kept[2:]:
        _plant(path, _sha("x") + "\n")
    month_ago, ten_days_ago = time.time() - 40 * 86400, time.time() - 10 * 86400
    for path in swept + kept[1:]:
        os.utime(path, (month_ago, month_ago))
    os.utime(kept[0], (ten_days_ago, ten_days_ago))
    _claude_hook("coordination-start.sh", env, "launch-session", source="startup")
    assert [path.name for path in swept if path.exists()] == []
    assert [path.name for path in kept if not path.exists()] == []
    assert (directory / f"claude-{env['CLAUDE_PID']}.host").exists()


@by_script_and_client
def test_both_hook_scripts_render_the_same_digest(tmp_path):
    if not shutil.which("pwsh"):
        pytest.skip("PowerShell 7 is not installed")
    env, key = _digest_env(tmp_path)
    _write_digest(tmp_path, key, 5, BODY)
    from_bash = _run_prompt_hook("bash", env)
    (tmp_path / "digests" / f"{key}.seen").unlink()
    from_pwsh = _run_prompt_hook("powershell", env)
    assert from_bash == from_pwsh


# --- The startup check-in is served only where the board works ---------------
#
# A check-in the agent cannot complete (coordination off on the daemon, no
# bearer, an unlisted principal, or an explicit client opt-out) is a failed
# tool call on every session start. The daemon serves the text per bearer
# (GET /api/hook/coordination-start); the hooks print whatever it returns.

CHECKIN = "Pseudolife coordination: fixture check-in served by the daemon."


class _CheckinDaemon:
    """Serves the check-in only to the expected bearer, like the daemon."""

    def __init__(self, body=CHECKIN):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        from threading import Thread
        self.requests = []
        daemon = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                daemon.requests.append((self.path, self.headers.get("Authorization")))
                served = (body if self.path.split("?")[0] == "/api/hook/coordination-start"
                          and self.headers.get("Authorization") == "Bearer fixture-token"
                          else "")
                self.send_response(200)
                self.end_headers()
                self.wfile.write((served + "\n" if served else "").encode("utf-8"))

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        self.worker = Thread(target=self.server.serve_forever, daemon=True)
        self.worker.start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        self.worker.join(timeout=2)


def _run_start_hook(shell, env, source="startup", session_id="fixture-session"):
    payload = json.dumps({"session_id": session_id, "source": source})
    if shell == "bash":
        return bash_run(ROOT / "plugin/hooks/coordination-start.sh", input=payload, env=env).stdout
    result = pwsh_run("-File", ROOT / "plugin/hooks/lifecycle.ps1", "-Event", "CoordinationStart",
                      input=payload, env=env)
    if not result.stdout.strip():
        return ""
    output = json.loads(result.stdout)["hookSpecificOutput"]
    assert output["hookEventName"] == "SessionStart"
    return output["additionalContext"] + "\n"


@pytest.fixture
def checkin_daemon():
    daemon = _CheckinDaemon()
    try:
        yield daemon
    finally:
        daemon.close()


@pytest.mark.parametrize("shell", ["bash", "powershell"])
@pytest.mark.parametrize("source", ["startup", "resume", "compact", "clear"])
def test_start_hook_prints_the_checkin_the_daemon_serves(shell, source, checkin_daemon, tmp_path):
    env, _ = _digest_env(tmp_path)
    env["PSEUDOLIFE_MCP_DAEMON_URL"] = checkin_daemon.url
    env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-token"
    env.pop("PSEUDOLIFE_AGENT_COORDINATION", None)
    assert _run_start_hook(shell, env, source) == CHECKIN + "\n"
    assert checkin_daemon.requests == [("/api/hook/coordination-start", "Bearer fixture-token")]


def _plant_agent(digest_dir, key, content):
    digest_dir.mkdir(parents=True, exist_ok=True)
    path = digest_dir / f"{key}.agent"
    path.write_bytes(content.encode("utf-8"))
    return path


AGENT_ID = "0123456789abcdef0123456789abcdef"


def _start_env(tmp_path, daemon, root=None):
    env, key = _digest_env(root or tmp_path)
    env["PSEUDOLIFE_MCP_DAEMON_URL"] = daemon.url
    env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-token"
    env.pop("PSEUDOLIFE_AGENT_COORDINATION", None)
    return env, key


@pytest.mark.parametrize("shell", ["bash", "powershell"])
@pytest.mark.parametrize("content,sent", [
    (AGENT_ID + "\n", True),
    (AGENT_ID + "\r\n", True),
    (AGENT_ID.upper() + "\n", False),
    (AGENT_ID[:31] + "\n", False),
    ("not-an-agent-id-not-an-agent-id!\n", False),
    (None, False),
], ids=["valid", "crlf", "upper", "short", "garbage", "absent"])
def test_start_hook_names_the_sessions_board_address_only_from_a_valid_agent_file(
        shell, content, sent, checkin_daemon, tmp_path):
    """The daemon appends the maintainer's delegate's brief to the check-in
    when ``agent=`` names a granted delegate (spec 2026-10-14). The hook
    passes the address the shim wrote beside the session's digest, the same
    32 lower-case hex the park gate reads, and nothing for anything else."""
    env, key = _start_env(tmp_path, checkin_daemon)
    if content is None:
        (tmp_path / "digests").mkdir()
    else:
        _plant_agent(tmp_path / "digests", key, content)
    assert _run_start_hook(shell, env) == CHECKIN + "\n"
    path = "/api/hook/coordination-start" + (f"?agent={AGENT_ID}" if sent else "")
    assert checkin_daemon.requests == [(path, "Bearer fixture-token")]


@pytest.mark.parametrize("shell", ["bash", "powershell"])
def test_start_hook_ignores_a_symlinked_agent_file(shell, checkin_daemon, tmp_path):
    env, key = _start_env(tmp_path, checkin_daemon)
    target = _plant_agent(tmp_path / "elsewhere", "target", AGENT_ID + "\n")
    (tmp_path / "digests").mkdir()
    try:
        os.symlink(target, tmp_path / "digests" / f"{key}.agent")
    except OSError:
        pytest.skip("this host cannot create symlinks")
    assert _run_start_hook(shell, env) == CHECKIN + "\n"
    assert checkin_daemon.requests == [("/api/hook/coordination-start", "Bearer fixture-token")]


@pytest.mark.parametrize("shell", ["bash", "powershell"])
def test_start_hook_prints_the_brief_block_the_daemon_appends(shell, tmp_path):
    """The brief is a separate block after the check-in; the hook prints the
    whole body."""
    daemon = _CheckinDaemon(CHECKIN + "\n\nYou are the maintainer's conductor for p.\n- one")
    try:
        env, key = _start_env(tmp_path, daemon)
        _plant_agent(tmp_path / "digests", key, AGENT_ID + "\n")
        assert _run_start_hook(shell, env) == (
            CHECKIN + "\n\nYou are the maintainer's conductor for p.\n- one\n")
    finally:
        daemon.close()


def test_start_hook_follows_the_claude_record_to_the_shims_agent_file(tmp_path):
    """After /clear the shim keeps its launch key; the start hook reads the
    address under the key its process record carries forward."""
    daemon = _CheckinDaemon()
    try:
        env = _claude_env(tmp_path)
        env["PSEUDOLIFE_MCP_DAEMON_URL"] = daemon.url
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-token"
        env.pop("PSEUDOLIFE_AGENT_COORDINATION", None)
        _write_digest(tmp_path, _sha("launch-session"), 3, BODY)
        _plant_agent(tmp_path / "digests", _sha("launch-session"), AGENT_ID + "\n")
        _claude_hook("coordination-start.sh", env, "launch-session", source="startup")
        _claude_hook("session-end.sh", env, "launch-session", reason="clear")
        _claude_hook("coordination-start.sh", env, "cleared-session", source="clear")
    finally:
        daemon.close()
    assert [path for path, _ in daemon.requests] == [
        f"/api/hook/coordination-start?agent={AGENT_ID}"] * 2


@pytest.mark.skipif(os.name != "nt", reason="Windows ACL contract")
@pytest.mark.parametrize("private", [True, False])
def test_windows_start_hook_validates_the_installer_token_file(private, checkin_daemon, tmp_path):
    token_file = tmp_path / "token ' with spaces"
    if private:
        _write_token_file(token_file, "fixture-token")
    else:
        token_file.write_bytes(b"fixture-token\n")
    env, _ = _digest_env(tmp_path)
    env.update(PSEUDOLIFE_MCP_DAEMON_URL=checkin_daemon.url,
               PSEUDOLIFE_MCP_TOKEN_FILE=str(token_file))
    env.pop("PSEUDOLIFE_MCP_TOKEN", None)
    env.pop("PSEUDOLIFE_AGENT_COORDINATION", None)
    assert _run_start_hook("bash", env) == (CHECKIN + "\n" if private else "")
    assert checkin_daemon.requests == (
        [("/api/hook/coordination-start", "Bearer fixture-token")] if private else [])


@pytest.mark.skipif(os.name != "nt", reason="Windows ACL contract")
@pytest.mark.parametrize("digest_exists", [True, False])
def test_windows_start_records_a_rejected_junction_token_without_a_request(checkin_daemon, tmp_path, digest_exists):
    directory = tmp_path / "private"
    directory.mkdir()
    _write_token_file(directory / "token", "fixture-token")
    junction = tmp_path / "junction"
    env, key = _digest_env(tmp_path)
    if digest_exists:
        (tmp_path / "digests").mkdir()
    env.update(PSEUDOLIFE_MCP_DAEMON_URL=checkin_daemon.url,
               PSEUDOLIFE_MCP_TOKEN="fixture-token",
               PSEUDOLIFE_MCP_TOKEN_FILE=str(junction / "token"),
               PSEUDOLIFE_TEST_JUNCTION=str(junction), PSEUDOLIFE_TEST_TARGET=str(directory))
    env.pop("PSEUDOLIFE_AGENT_COORDINATION", None)
    try:
        pwsh_run("-Command", 'New-Item -ItemType Junction -Path $env:PSEUDOLIFE_TEST_JUNCTION '
                 '-Target $env:PSEUDOLIFE_TEST_TARGET -ErrorAction Stop | Out-Null', env=env)
        assert _run_start_hook("bash", env) == ""
        assert checkin_daemon.requests == []
        lines = (tmp_path / "digests" / "ledger.log").read_text().splitlines()
        assert len(lines) == 1
        stamp, *fields = lines[0].split("\t")
        assert stamp.isdigit() and fields == ["token", key[:8], "0", "0", "rejected"]
    finally:
        if junction.exists():
            os.rmdir(junction)  # Remove only the junction, preserving its target.


@pytest.mark.parametrize("shell", ["bash", "powershell"])
def test_start_hook_prints_nothing_when_the_board_is_unavailable(shell, checkin_daemon, tmp_path):
    """No bearer here, so the daemon serves an empty body: no check-in."""
    env, _ = _digest_env(tmp_path)
    env["PSEUDOLIFE_MCP_DAEMON_URL"] = checkin_daemon.url
    env.pop("PSEUDOLIFE_AGENT_COORDINATION", None)
    assert _run_start_hook(shell, env) == ""
    assert checkin_daemon.requests == [("/api/hook/coordination-start", None)]


@pytest.mark.parametrize("shell", ["bash", "powershell"])
def test_start_hook_prints_nothing_when_the_daemon_does_not_answer(shell, tmp_path):
    env, _ = _digest_env(tmp_path)
    env["PSEUDOLIFE_MCP_DAEMON_URL"] = "http://127.0.0.1:9"
    env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-token"
    env.pop("PSEUDOLIFE_AGENT_COORDINATION", None)
    started = time.monotonic()
    assert _run_start_hook(shell, env) == ""
    assert time.monotonic() - started < 5  # the hook's budget in hooks.json


@pytest.mark.parametrize("shell", ["bash", "powershell"])
@pytest.mark.parametrize("value", ["0", "off", "False"])
def test_start_hook_honours_an_explicit_client_opt_out(shell, value, checkin_daemon, tmp_path):
    env, key = _digest_env(tmp_path)
    env["PSEUDOLIFE_MCP_DAEMON_URL"] = checkin_daemon.url
    env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-token"
    env["PSEUDOLIFE_AGENT_COORDINATION"] = value
    directory = _write_digest(tmp_path, key, 3, BODY)
    (directory / f"{key}.seen").write_text("3")
    assert _run_start_hook(shell, env, "resume") == ""
    assert checkin_daemon.requests == []
    # The digest bookkeeping still runs.
    assert (directory / f"{key}.reprint").read_text().strip() == "3"
    assert (directory / f"{key}.seen").read_text().strip() == "3"
