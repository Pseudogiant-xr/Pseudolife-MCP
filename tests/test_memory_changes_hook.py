"""The per-turn memory-change note (UserPromptSubmit).

Until 2026-09-26 the plugin's prompt hook echoed the same 614-character
discipline line on every turn: 170 turns of one session cost about 25k
tokens and told the agent nothing new. The maintainer's decision
(2026-09-26): print only when memory changed since this session's last
note, meaning new lessons or new ``source="status"`` entries written by
other sessions. Mail keeps the coordination digest it already has.

The hook keeps the cursor (``<digest dir>/<sha256(session id)>.mark``) and
saves the daemon's next cursor only after printing, so a request the hook
gave up on is asked again next turn: a note is delivered at least once.
"""
from __future__ import annotations

import hashlib
import json
import subprocess
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from urllib.parse import parse_qs, urlsplit

import pytest

from tests import hook_helpers
from tests.hook_helpers import (HOOK_PROCESS_TIMEOUT, ROOT, bash_exe, isolated_env,
                                prompt_program, pwsh_run)  # noqa: F401

pytestmark = pytest.mark.usefixtures("prompt_program")

# ── the hook scripts ───────────────────────────────────────────────────────

class _Daemon:
    """Answers each GET with the next scripted body; records query strings
    and the Authorization header. A ``(status, location)`` tuple answers a
    redirect instead."""

    def __init__(self, bodies):
        self.bodies, self.queries, self.auth, self.senders = list(bodies), [], [], []
        daemon = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                parts = urlsplit(self.path)
                daemon.queries.append((parts.path, parse_qs(parts.query)))
                daemon.auth.append(self.headers.get("Authorization"))
                daemon.senders.append(self.headers.get("User-Agent"))
                body = daemon.bodies.pop(0) if daemon.bodies else b""
                if isinstance(body, tuple):
                    self.send_response(body[0])
                    self.send_header("Location", body[1])
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.worker = Thread(target=self.server.serve_forever, daemon=True)
        self.worker.start()

    @property
    def url(self):
        return f"http://127.0.0.1:{self.server.server_port}"

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        self.worker.join(timeout=2)


HOOKS = ["bash", "native"]


def _run_prompt_hook(hook, url, digest_dir, payload, tmp_path, **env_overrides):
    """``bash`` and ``native`` are the plugin's hooks."""
    if hook_helpers.PROMPT_CLIENT:   # without this folder the script asks no client
        digest_dir.mkdir(mode=0o700, exist_ok=True)
    env = isolated_env(tmp_path / "codex-home")
    env.update({"PSEUDOLIFE_MCP_DAEMON_URL": url, "PSEUDOLIFE_MCP_TOKEN": "fixture-token",
                "PSEUDOLIFE_DIGEST_DIR": str(digest_dir)})
    env.update(env_overrides)
    if hook == "bash":
        return subprocess.run(
            [bash_exe(), str(ROOT / "plugin/hooks/user-prompt-submit.sh")],
            input=payload, env=env, capture_output=True, text=True,
            timeout=HOOK_PROCESS_TIMEOUT, check=True).stdout
    out = pwsh_run("-Command",
                   f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event UserPromptSubmit",
                   input=payload, env=env).stdout
    if not out.strip():
        return ""
    context = json.loads(out)["hookSpecificOutput"]
    assert context["hookEventName"] == "UserPromptSubmit"
    return context["additionalContext"] + "\n"


def _mark(digest_dir, session_id):
    return digest_dir / (hashlib.sha256(session_id.encode()).hexdigest() + ".mark")


@pytest.mark.parametrize("hook", HOOKS)
def test_prompt_hook_prints_only_changes_and_advances_its_cursor(tmp_path, hook, prompt_program):
    note = "Memory changed since your last turn:\n- 1 new lesson; newest: prefer: x"
    daemon = _Daemon([b"100.500000\n", ("200.250000\n" + note + "\n").encode(),
                      b"300.000000\n"])
    digest_dir = tmp_path / "digests"
    # The prompt text quotes a session_id of its own; only the top-level key counts.
    payload = json.dumps({"prompt": 'look at "session_id":"evil-id" please',
                          "session_id": "sess-1", "hook_event_name": "UserPromptSubmit"})
    try:
        first = _run_prompt_hook(hook, daemon.url, digest_dir, payload, tmp_path)
        second = _run_prompt_hook(hook, daemon.url, digest_dir, payload, tmp_path)
        third = _run_prompt_hook(hook, daemon.url, digest_dir, payload, tmp_path)
    finally:
        daemon.close()
    assert (first, second, third) == ("", note + "\n", "")
    # The client names itself so; curl and PowerShell do not.
    assert [sender.startswith("Python-urllib/") for sender in daemon.senders] == [
        prompt_program == "client"] * 3
    paths = {path for path, _ in daemon.queries}
    assert paths == {"/api/hook/memory-changes"}
    assert [q.get("session_id") for _, q in daemon.queries] == [["sess-1"]] * 3
    assert [q.get("since") for _, q in daemon.queries] == [None, ["100.500000"], ["200.250000"]]
    assert _mark(digest_dir, "sess-1").read_text().strip() == "300.000000"


@pytest.mark.parametrize("hook", HOOKS)
@pytest.mark.parametrize("answer", [b"", b"not-a-cursor\nnote\n"])
def test_prompt_hook_keeps_its_cursor_on_an_empty_or_malformed_answer(tmp_path, hook, answer):
    """An unauthorized hook's empty body, or garbage: print nothing and keep
    the cursor, so the next turn asks for the same window again."""
    digest_dir = tmp_path / "digests"
    digest_dir.mkdir()
    _mark(digest_dir, "sess-1").write_text("100.500000\n")
    daemon = _Daemon([answer])
    try:
        out = _run_prompt_hook(hook, daemon.url, digest_dir,
                               json.dumps({"session_id": "sess-1"}), tmp_path)
    finally:
        daemon.close()
    assert out == ""
    assert daemon.queries[0][1]["since"] == ["100.500000"]
    assert _mark(digest_dir, "sess-1").read_text().strip() == "100.500000"


@pytest.mark.parametrize("hook", HOOKS)
def test_prompt_hook_prints_nothing_when_it_cannot_save_its_cursor(tmp_path, hook):
    """A cursor that can be read but not written would repeat the same note
    on every turn; better to stay silent (2026-09-26 review)."""
    import os
    import stat
    digest_dir = tmp_path / "digests"
    digest_dir.mkdir()
    mark = _mark(digest_dir, "sess-1")
    mark.write_text("100.500000\n")
    os.chmod(mark, stat.S_IREAD)
    daemon = _Daemon([b"200.000000\nMemory changed since your last turn:\n- x\n"])
    try:
        out = _run_prompt_hook(hook, daemon.url, digest_dir,
                               json.dumps({"session_id": "sess-1"}), tmp_path)
    finally:
        daemon.close()
        os.chmod(mark, stat.S_IREAD | stat.S_IWRITE)
    assert out == ""
    assert mark.read_text().strip() == "100.500000"


@pytest.mark.parametrize("hook", HOOKS)
def test_prompt_hook_is_silent_and_keeps_its_cursor_when_the_daemon_is_down(tmp_path, hook):
    daemon = _Daemon([])
    url = daemon.url
    daemon.close()
    digest_dir = tmp_path / "digests"
    digest_dir.mkdir()
    _mark(digest_dir, "sess-1").write_text("100.500000\n")
    out = _run_prompt_hook(hook, url, digest_dir, json.dumps({"session_id": "sess-1"}),
                           tmp_path)
    assert out == ""
    assert _mark(digest_dir, "sess-1").read_text().strip() == "100.500000"


@pytest.mark.parametrize("hook", HOOKS)
@pytest.mark.parametrize("session_id", ["", "bad id", "x" * 129, "a/b"])
def test_prompt_hook_asks_nothing_for_a_missing_or_unsafe_session_id(tmp_path, hook, session_id):
    daemon = _Daemon([b"100.000000\n"])
    try:
        out = _run_prompt_hook(hook, daemon.url, tmp_path / "digests",
                               json.dumps({"session_id": session_id}), tmp_path)
    finally:
        daemon.close()
    assert out == "" and daemon.queries == []


@pytest.mark.parametrize("hook", HOOKS)
def test_a_sessions_first_note_clears_marks_idle_for_a_month(tmp_path, hook):
    import os
    digest_dir = tmp_path / "digests"
    digest_dir.mkdir()
    stale, recent = _mark(digest_dir, "sess-gone"), _mark(digest_dir, "sess-live")
    for mark in (stale, recent):
        mark.write_text("100.000000\n")
    month_ago = time.time() - 40 * 86400
    os.utime(stale, (month_ago, month_ago))
    daemon = _Daemon([b"200.000000\n"])
    try:
        _run_prompt_hook(hook, daemon.url, digest_dir,
                         json.dumps({"session_id": "sess-new"}), tmp_path)
    finally:
        daemon.close()
    assert not stale.exists() and recent.exists()
    assert _mark(digest_dir, "sess-new").read_text().strip() == "200.000000"


# ── the delegate's per-turn reminder (spec 2026-10-14) ────────────────────

AGENT_ID = "0123456789abcdef0123456789abcdef"
REMINDER = "Conductor: raw output goes to a subagent; a quiet wake gets one line."


def _agent_file(digest_dir, session_id, content):
    digest_dir.mkdir(parents=True, exist_ok=True)
    path = digest_dir / (hashlib.sha256(session_id.encode()).hexdigest() + ".agent")
    path.write_bytes(content.encode("utf-8"))
    return path


@pytest.mark.parametrize("hook", ["bash", "native"])
@pytest.mark.parametrize("content,sent", [
    (AGENT_ID + "\n", True),
    (AGENT_ID + "\r\n", True),
    (AGENT_ID.upper() + "\n", False),
    (AGENT_ID + "0\n", False),
    ("x&agent=" + AGENT_ID + "\n", False),
    (None, False),
], ids=["valid", "crlf", "upper", "long", "injection", "absent"])
def test_prompt_hook_names_the_board_address_only_from_a_valid_agent_file(
        tmp_path, hook, content, sent):
    """The daemon appends the delegate's one-line reminder to the same
    per-turn answer (no new request), keyed by ``agent=``; the hook passes
    the address the shim wrote beside the session's digest."""
    digest_dir = tmp_path / "digests"
    if content is not None:
        _agent_file(digest_dir, "sess-1", content)
    daemon = _Daemon([("100.000000\n" + REMINDER + "\n").encode()])
    try:
        out = _run_prompt_hook(hook, daemon.url, digest_dir,
                               json.dumps({"session_id": "sess-1"}), tmp_path)
    finally:
        daemon.close()
    assert out == REMINDER + "\n"
    [(path, query)] = daemon.queries
    assert path == "/api/hook/memory-changes"
    assert query.get("agent") == ([AGENT_ID] if sent else None)
    assert query.get("session_id") == ["sess-1"]
    assert _mark(digest_dir, "sess-1").read_text().strip() == "100.000000"


@pytest.mark.parametrize("hook", ["bash", "native"])
def test_prompt_hook_ignores_a_symlinked_agent_file(tmp_path, hook):
    import os
    digest_dir = tmp_path / "digests"
    digest_dir.mkdir()
    target = tmp_path / "target.agent"
    target.write_bytes((AGENT_ID + "\n").encode())
    try:
        os.symlink(target, digest_dir / (hashlib.sha256(b"sess-1").hexdigest() + ".agent"))
    except OSError:
        pytest.skip("this host cannot create symlinks")
    daemon = _Daemon([b"100.000000\n"])
    try:
        _run_prompt_hook(hook, daemon.url, digest_dir, json.dumps({"session_id": "sess-1"}),
                         tmp_path)
    finally:
        daemon.close()
    assert "agent" not in daemon.queries[0][1]


def test_bash_prompt_hook_reads_the_agent_file_under_the_shims_key(tmp_path):
    """Claude Code's shim keeps its launch key across /clear; the prompt hook
    follows the process record (line 2 confirming this session) to the
    shim's .agent, as coordination-prompt.sh follows it to the digest. The
    cursor stays keyed by this session's own id."""
    import os
    digest_dir = tmp_path / "digests"
    launch = hashlib.sha256(b"launch-session").hexdigest()
    cleared = hashlib.sha256(b"cleared-session").hexdigest()
    _agent_file(digest_dir, "launch-session", AGENT_ID + "\n")
    (digest_dir / f"claude-{os.getpid()}.host").write_bytes(
        f"{launch}\n{cleared}\n".encode())
    daemon = _Daemon([b"100.000000\n", b"100.000000\n"])
    try:
        payload = json.dumps({"session_id": "cleared-session"})
        _run_prompt_hook("bash", daemon.url, digest_dir, payload, tmp_path,
                         CLAUDE_PID=str(os.getpid()), CLAUDE_CODE_SESSION_ID="cleared-session")
        # A host run from a Bash command inherits another session's id: no record.
        _run_prompt_hook("bash", daemon.url, digest_dir, payload, tmp_path,
                         CLAUDE_PID=str(os.getpid()), CLAUDE_CODE_SESSION_ID="outer-session")
    finally:
        daemon.close()
    assert [q.get("agent") for _, q in daemon.queries] == [[AGENT_ID], None]
    assert _mark(digest_dir, "cleared-session").read_text().strip() == "100.000000"
