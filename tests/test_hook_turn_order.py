"""Turn order for T3 rings (docs/specs/2026-12-09-board-wake-across-hosts.md
§4.5, test 19a): the prompt hook raises ``<key>.turn-seq`` on every prompt,
and the Stop hook writes ``<key>.turn-end`` (the sequence it lets end plus
the shim marker's attachment tag) on every allowed Stop, a continuation's
Stop and StopFailure, never on a Stop the park gate blocks. When the marker
says the row's T3 route is admitted, the Stop hook also posts the end to the
daemon. The gate call carries the same sequence and tag.

Only Claude Code writes the record: no Codex row is stood down for T3 rings
in this phase, and Codex's Windows hook (lifecycle.ps1) is unchanged.
"""
import json
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread

import pytest

from tests.hook_helpers import ROOT, bash_run
from tests.test_stop_wake_hook import (  # noqa: F401 (the autouse fixture)
    SESSION, _agent, _digest, _env, _finish, _key, _no_leftover_watchers, _payload,
    _start, _start_mode, _failure_payload, _turn, _wait_until)

PROMPT = ROOT / "plugin/hooks/coordination-prompt.sh"
ATTACHMENT = "b" * 32
AGENT = "a" * 32


def _digests(tmp_path):
    return tmp_path / "digests"


def _prompt(tmp_path, env=None):
    result = bash_run(PROMPT, input=json.dumps({"session_id": SESSION, "prompt": "hi"}),
                      env=env or _env(tmp_path))
    assert result.returncode == 0


def _seq(tmp_path):
    path = _digests(tmp_path) / f"{_key()}.turn-seq"
    return path.read_text() if path.exists() else None


def _end(tmp_path):
    path = _digests(tmp_path) / f"{_key()}.turn-end"
    return path.read_text() if path.exists() else None


def _marker(tmp_path, attachment=ATTACHMENT, generation="", admitted="admitted"):
    (_digests(tmp_path) / f"{_key()}.t3").write_bytes(
        f"{attachment}\n{generation}\n{admitted}\n".encode())


def _daemon(answers=()):
    """A fixture daemon: the park gate answers from ``answers`` in turn
    (then allow); every request is recorded with its method."""
    requests = []
    queue = list(answers)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def _answer(self, body):
            data = body.encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            requests.append("GET " + self.path)
            self._answer(queue.pop(0) if queue else "allow\n")

        def do_POST(self):
            requests.append("POST " + self.path)
            self._answer("ok\n")

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    Thread(target=server.serve_forever, daemon=True).start()
    return server, requests


def _daemon_env(tmp_path, server, **extra):
    return _env(tmp_path, wait=1, PSEUDOLIFE_MCP_DAEMON_URL=f"http://127.0.0.1:{server.server_port}",
                PSEUDOLIFE_MCP_TOKEN="fixture-token", **extra)


def _stop(env, payload=None):
    code, _out, _err = _finish(_start(env, payload))
    return code


@pytest.fixture
def daemon():
    servers = []

    def start(answers=()):
        server, requests = _daemon(answers)
        servers.append(server)
        return server, requests
    yield start
    for server in servers:
        server.shutdown()
        server.server_close()


# --- the prompt hook's counter ------------------------------------------------

def test_each_prompt_raises_the_turn_sequence(tmp_path):
    _digest(tmp_path, 3, "", ring=False)
    assert _seq(tmp_path) is None
    for expected in (1, 2, 3):
        _prompt(tmp_path)
        assert _seq(tmp_path) == f"{expected}\n"


@pytest.mark.parametrize("stored", ["", "abc\n", "-4\n", "1" * 13 + "\n", "9" * 12 + "\n"])
def test_a_missing_malformed_or_exhausted_counter_starts_again_at_one(tmp_path, stored):
    _digest(tmp_path, 3, "", ring=False)
    (_digests(tmp_path) / f"{_key()}.turn-seq").write_bytes(stored.encode())
    _prompt(tmp_path)
    assert _seq(tmp_path) == "1\n"


def test_a_padded_counter_is_read_as_decimal(tmp_path):
    _digest(tmp_path, 3, "", ring=False)
    (_digests(tmp_path) / f"{_key()}.turn-seq").write_bytes(b"089\r\n")
    _prompt(tmp_path)
    assert _seq(tmp_path) == "90\n"


# --- the Stop hook's record -------------------------------------------------

def test_an_allowed_stop_records_the_turn_it_lets_end_with_the_marker_tag(tmp_path, daemon):
    server, requests = daemon()
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _prompt(tmp_path)
    _prompt(tmp_path)
    _marker(tmp_path, generation="7")
    _turn(tmp_path, 1700000000)
    assert _stop(_daemon_env(tmp_path, server)) == 0
    assert _end(tmp_path) == f"2\n{ATTACHMENT}\n7\nstop\n"
    # The gate call carries the same order.
    assert requests[0] == ("GET /api/hook/park-gate?agent=" + AGENT + "&since=1700000000"
                           + f"&turn=2&attachment={ATTACHMENT}&generation=7")


def test_without_a_marker_the_record_is_untagged_and_the_gate_query_is_todays(tmp_path, daemon):
    server, requests = daemon()
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _prompt(tmp_path)
    _turn(tmp_path, 1700000000)
    assert _stop(_daemon_env(tmp_path, server)) == 0
    assert _end(tmp_path) == "1\n\n\nstop\n"
    assert requests == ["GET /api/hook/park-gate?agent=" + AGENT + "&since=1700000000&turn=1"]


def test_a_marker_tag_before_its_first_attach_reply_has_no_generation(tmp_path, daemon):
    server, requests = daemon()
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _prompt(tmp_path)
    _marker(tmp_path, generation="")
    _turn(tmp_path, 1700000000)
    assert _stop(_daemon_env(tmp_path, server)) == 0
    assert _end(tmp_path) == f"1\n{ATTACHMENT}\n\nstop\n"
    assert requests[0] == ("GET /api/hook/park-gate?agent=" + AGENT + "&since=1700000000"
                           + f"&turn=1&attachment={ATTACHMENT}")


@pytest.mark.parametrize("marker", [
    "B" * 32 + "\n7\nadmitted\n",    # upper case
    "b" * 31 + "\n7\nadmitted\n",    # short
    "\n7\nadmitted\n",                # no id: a generation alone is no tag
])
def test_a_malformed_marker_is_no_tag_and_posts_nothing(tmp_path, daemon, marker):
    server, requests = daemon()
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _prompt(tmp_path)
    (_digests(tmp_path) / f"{_key()}.t3").write_bytes(marker.encode())
    assert _stop(_daemon_env(tmp_path, server)) == 0
    assert _end(tmp_path) == "1\n\n\nstop\n"
    time.sleep(1)
    assert [r for r in requests if r.startswith("POST")] == []


def test_a_continuations_stop_and_a_failed_turn_also_record_their_end(tmp_path, daemon):
    server, requests = daemon()
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _marker(tmp_path, generation="3")
    _prompt(tmp_path)
    assert _stop(_daemon_env(tmp_path, server), _payload(stop_hook_active=True)) == 0
    assert _end(tmp_path) == f"1\n{ATTACHMENT}\n3\nstop\n"
    _prompt(tmp_path)
    code, _out, _err = _finish(_start_mode(_daemon_env(tmp_path, server), "stop-failure",
                                           _failure_payload()))
    assert code == 0
    assert _end(tmp_path) == f"2\n{ATTACHMENT}\n3\nfailure\n"
    # Neither asked the gate.
    assert not [r for r in requests if r.startswith("GET")]


def test_a_stop_the_gate_blocks_writes_and_posts_nothing(tmp_path, daemon):
    """Near-miss pair: the same Stop allowed writes the record and posts."""
    server, requests = daemon(["block\nupdate your park\n"])
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _marker(tmp_path, generation="4")
    _prompt(tmp_path)
    assert _stop(_daemon_env(tmp_path, server)) == 2
    assert _end(tmp_path) is None
    time.sleep(1)
    assert [r for r in requests if r.startswith("POST")] == []
    # Allowed (the queue is now empty): written and posted.
    assert _stop(_daemon_env(tmp_path, server)) == 0
    assert _end(tmp_path) == f"1\n{ATTACHMENT}\n4\nstop\n"
    assert _wait_until(lambda: any(r.startswith("POST") for r in requests), timeout=10)


def test_the_post_goes_only_when_the_marker_says_the_route_is_admitted(tmp_path, daemon):
    server, requests = daemon()
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _prompt(tmp_path)
    _prompt(tmp_path)
    _marker(tmp_path, generation="5")
    assert _stop(_daemon_env(tmp_path, server)) == 0
    assert _wait_until(lambda: any(r.startswith("POST") for r in requests), timeout=10)
    assert [r for r in requests if r.startswith("POST")] == [
        f"POST /api/hook/turn-end?agent={AGENT}&attachment={ATTACHMENT}&generation=5&turn=2"]


def test_a_failed_turns_post_says_so(tmp_path, daemon):
    server, requests = daemon()
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _prompt(tmp_path)
    _marker(tmp_path, generation="")
    code, _out, _err = _finish(_start_mode(_daemon_env(tmp_path, server), "stop-failure",
                                           _failure_payload()))
    assert code == 0
    assert _wait_until(lambda: any(r.startswith("POST") for r in requests), timeout=10)
    assert [r for r in requests if r.startswith("POST")] == [
        f"POST /api/hook/turn-end?agent={AGENT}&attachment={ATTACHMENT}&turn=1&failure=1"]


@pytest.mark.parametrize("admitted", ["refused", "", "Admitted", "admitted-ish"])
def test_a_route_that_is_not_admitted_records_the_end_but_posts_nothing(tmp_path, daemon, admitted):
    server, requests = daemon()
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _prompt(tmp_path)
    _marker(tmp_path, generation="5", admitted=admitted)
    assert _stop(_daemon_env(tmp_path, server)) == 0
    assert _end(tmp_path) == f"1\n{ATTACHMENT}\n5\nstop\n"
    time.sleep(1)
    assert [r for r in requests if r.startswith("POST")] == []


def test_without_a_board_address_the_end_is_recorded_but_not_posted(tmp_path, daemon):
    server, requests = daemon()
    _digest(tmp_path, 3, "", ring=False)
    _prompt(tmp_path)
    _marker(tmp_path, generation="5")
    assert _stop(_daemon_env(tmp_path, server)) == 0
    assert _end(tmp_path) == f"1\n{ATTACHMENT}\n5\nstop\n"
    time.sleep(1)
    assert requests == []


def test_without_a_sequence_there_is_no_record(tmp_path, daemon):
    server, requests = daemon()
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _marker(tmp_path, generation="5")
    assert _stop(_daemon_env(tmp_path, server)) == 0
    assert _end(tmp_path) is None
    time.sleep(1)
    assert [r for r in requests if r.startswith("POST")] == []


@pytest.mark.parametrize("change", [{"PSEUDOLIFE_AGENT_WAKE_HOOK": "0"},
                                    {"PSEUDOLIFE_AGENT_COORDINATION": "off"}])
def test_a_disabled_wake_hook_writes_and_posts_nothing(tmp_path, daemon, change):
    server, requests = daemon()
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _prompt(tmp_path)
    _marker(tmp_path, generation="5")
    assert _stop(_daemon_env(tmp_path, server, **change)) == 0
    assert _end(tmp_path) is None
    time.sleep(1)
    assert requests == []


def test_codex_context_writes_no_record(tmp_path, daemon):
    server, requests = daemon()
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _prompt(tmp_path)
    _marker(tmp_path, generation="5")
    env = _daemon_env(tmp_path, server, PSEUDOLIFE_CODEX_HOOK="1")
    for name in ("CLAUDECODE", "CLAUDE_CODE_SESSION_ID"):
        env.pop(name, None)
    assert _stop(env) == 0
    assert _end(tmp_path) is None
    time.sleep(1)
    assert [r for r in requests if r.startswith("POST")] == []


# --- order under T3's continuation sequence (Appendix A, probe 27) -----------

def _closed(tmp_path):
    seq = int(_seq(tmp_path))
    end = int(_end(tmp_path).splitlines()[0])
    assert end <= seq
    return end == seq


@pytest.mark.parametrize("queued_stop", ["blocked", "allowed"])
def test_turns_close_in_step_when_a_continuation_starts_after_a_later_turns_end(
        tmp_path, daemon, queued_stop):
    """T3 recorded, for a send queued behind a running turn: the first turn's
    Stop, the queued turn's prompt and Stop, and only then the Stop-hook
    continuations, each with its own prompt and a Stop carrying
    stop_hook_active. Every recorded end names a turn that has started, and
    once the last continuation ends the session reads closed."""
    answers = ["block\nread your mail\n"]
    if queued_stop == "blocked":
        answers.append("block\nread your mail\n")
    server, requests = daemon(answers)
    env = _daemon_env(tmp_path, server)
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _marker(tmp_path, generation="2")
    _prompt(tmp_path)                       # turn 1
    assert _stop(env) == 2                  # its Stop blocked: no record
    assert _end(tmp_path) is None
    _prompt(tmp_path)                       # the queued send's turn 2
    if queued_stop == "blocked":
        assert _stop(env) == 2
        assert _end(tmp_path) is None
        continuations = 2
    else:
        assert _stop(env) == 0
        assert _end(tmp_path).splitlines()[0] == "2" and _closed(tmp_path)
        continuations = 1
    for _ in range(continuations):
        _prompt(tmp_path)                   # the continuation's own prompt
        assert not _closed(tmp_path) if _end(tmp_path) else True
        assert _stop(env, _payload(stop_hook_active=True)) == 0
        assert _closed(tmp_path)
    assert _seq(tmp_path) == f"{2 + continuations}\n"


def test_a_late_reading_stop_hook_errs_only_upward_and_does_not_stack(tmp_path, daemon):
    """The Stop hook runs asynchronously: a queued turn's prompt can raise
    the counter before turn 1's hook reads it. Turn 1's end is then recorded
    as 2 (an upward error), and turn 2's own Stop records 2 again: the two
    never add up to an end past the last started turn."""
    server, requests = daemon()
    env = _daemon_env(tmp_path, server)
    _digest(tmp_path, 3, "", ring=False)
    _agent(tmp_path)
    _marker(tmp_path, generation="2")
    _prompt(tmp_path)          # turn 1
    _prompt(tmp_path)          # turn 2, queued, starts before turn 1's hook reads
    assert _stop(env) == 0     # turn 1's late hook
    assert _end(tmp_path).splitlines()[0] == "2"
    gate_turns = [r.split("&turn=")[1].split("&")[0] for r in requests if r.startswith("GET")]
    assert gate_turns == ["2"]
    assert _stop(env) == 0     # turn 2's own
    assert _end(tmp_path).splitlines()[0] == "2" and _closed(tmp_path)
