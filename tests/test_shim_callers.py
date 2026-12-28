"""The Python extractor shims serve the daemon under every name it is
configured with, answer a browser without running the CLI, hand the prompt
over in a private file, and keep their log and settings to their owner. The
native shim has the same rule (rust/shim/src/extractor_shim/caller.rs)."""

from __future__ import annotations

import http.client
import importlib.util
import inspect
import json
import os
import re
import stat
import sys
import threading
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]
BODY = json.dumps({"messages": [{"role": "system", "content": "known fact one"},
                                {"role": "user", "content": "hi"}]})
REPLIES = {"claude": b'{"result":"OK"}',
           "codex": b'{"type":"item.completed","item":{"type":"agent_message","text":"OK"}}'}
posix = pytest.mark.skipif(os.name == "nt", reason="POSIX file modes")


def load(relative):
    name = "shim_callers_" + Path(relative).stem
    spec = importlib.util.spec_from_file_location(name, REPO / relative)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


@pytest.fixture(params=["claude", "codex"])
def served(request):
    """(port, runs): the shim on a free port; ``runs`` holds each CLI run's
    argv, its prompt file's text and the modes of that file's folder."""
    kind = request.param
    shim = load(f"evals/{kind}_shim.py")
    cli = (shim.ClaudeCli if kind == "claude" else shim.CodexCli)(Path(kind), "m", 30.0)
    runs = []

    def run(argv, payload):
        path = Path(next(a for a in argv if "claude-shim-" in a or "codex-shim-" in a)
                    .removeprefix("model_instructions_file="))
        runs.append((argv, path.read_text(encoding="utf-8"), stat.S_IMODE(path.parent.stat().st_mode), path))
        return 0, REPLIES[kind], b""
    cli._run = run
    server = shim.ShimHTTPServer(("127.0.0.1", 0), shim.make_handler(cli))
    server.bound = "shim.example.com"
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield server.server_address[1], runs
    server.shutdown()
    server.server_close()
    thread.join(10)


def ask(port, method, path, headers, body=None):
    """One request with exactly these headers (http.client adds none)."""
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    try:
        conn.putrequest(method, path, skip_host=True, skip_accept_encoding=True)
        for name, value in headers:
            conn.putheader(name, value)
        if body is not None:
            conn.putheader("Content-Length", str(len(body)))
        conn.endheaders(body.encode() if body is not None else None)
        answer = conn.getresponse()
        return answer.status, json.loads(answer.read())
    finally:
        conn.close()


def test_the_daemons_request_is_served_under_any_name(served):
    port, runs = served
    daemon = [("Accept", "*/*"), ("Content-Type", "application/json"), ("Authorization", "Bearer fixture")]
    hosts = ["127.0.0.1:8082", "[::1]:8082", "172.17.0.1:8082", "host.docker.internal:8082",
             "workstation.example.net:8082", "shim.example.com"]
    for host in hosts:
        status, body = ask(port, "POST", "/v1/chat/completions", [("Host", host), *daemon], BODY)
        assert (status, body["choices"][0]["message"]["content"]) == (200, "OK"), host
    # Command-line tools at an address, whatever they accept.
    for agent, encoding in [("curl/8.14.1", "gzip, deflate"), ("Python-urllib/3.12", "identity"),
                            ("Mozilla/5.0 (Windows NT 10.0) WindowsPowerShell/5.1", "gzip, deflate")]:
        headers = [("Host", "localhost:8082"), ("User-Agent", agent), ("Accept-Encoding", encoding)]
        assert ask(port, "GET", "/v1/models", headers)[0] == 200, agent
    assert len(runs) == len(hosts)
    for argv, prompt, folder, path in runs:
        assert prompt == "known fact one"
        assert not any("known fact" in str(a) for a in argv)
        assert not path.exists()
        if os.name != "nt":
            assert folder == 0o700


def test_a_call_without_a_system_prompt_needs_no_file(monkeypatch):
    def full(*_a, **_k):
        raise OSError(28, "No space left on device")

    for kind, name in [("claude", "ClaudeCli"), ("codex", "CodexCli")]:
        module = load(f"evals/{kind}_shim.py")
        cli = getattr(module, name)(Path(kind), "m", 30.0)
        cli._run = lambda argv, payload, reply=REPLIES[kind]: (0, reply, b"")
        monkeypatch.setattr(module.tempfile, "TemporaryDirectory", full)
        assert cli.chat("", "hello") == "OK"
        with pytest.raises(OSError, match="No space left"):
            cli.chat("known fact one", "hello")


@pytest.mark.parametrize("status, headers", [
    (403, [("Host", "127.0.0.1"), ("Origin", "https://example.com"), ("Content-Type", "text/plain")]),
    (403, [("Host", "127.0.0.1"), ("Sec-Fetch-Site", "cross-site")]),
    (403, [("Host", "172.17.0.1"), ("User-Agent", "Mozilla/5.0 (X11; Linux x86_64) Firefox/146.0")]),
    (421, [("Host", "pages.example.net"), ("Accept-Encoding", "gzip, deflate")]),
    (421, [("Host", "pages.example.net"), ("Accept-Encoding", "identity"), ("Range", "bytes=0-")]),
    (421, [("Host", "127.0.0.1.example.net"), ("Accept-Language", "en")]),
    (421, [("Host", "127.0.0.1"), ("Host", "pages.example.net")]),
])
def test_a_browsers_request_runs_nothing(served, status, headers):
    port, runs = served
    for method, path, body in [("POST", "/v1/chat/completions", BODY), ("GET", "/health", None),
                               ("GET", "/v1/models", None)]:
        got, answer = ask(port, method, path, headers, body)
        assert got == status, (method, path, answer)
        assert "extractor shim" in answer["error"]
    assert runs == []


def test_all_three_shims_have_one_rule_and_one_wording():
    claude, codex = load("evals/claude_shim.py"), load("evals/codex_shim.py")
    for name in ("caller_refusal", "_known_name"):
        assert inspect.getsource(getattr(claude, name)) == inspect.getsource(getattr(codex, name))
    native = (REPO / "rust/shim/src/extractor_shim/caller.rs").read_text(encoding="utf-8")
    assert claude._PROGRAMS_ONLY == codex._PROGRAMS_ONLY == re.search(r'PROGRAMS_ONLY: &str = "([^"]+)"', native)[1]
    assert "the extractor shim is not known by the name '{}'. " \
           "Use this computer's IP address in the URL instead of the name" in native


@posix
def test_the_runners_log_is_its_owners_only(tmp_path):
    runner = load("ops/shim_autostart.py")
    new, old = tmp_path / "logs/new.log", tmp_path / "old.log"
    old.write_text("earlier line\n")
    old.chmod(0o644)
    for log in (new, old):
        runner._log(str(log), "a line")
        assert stat.S_IMODE(log.stat().st_mode) == 0o600, log
    assert old.read_text().startswith("earlier line\n")
    before = os.stat("/dev/null").st_mode
    runner._log("/dev/null", "a line")
    assert os.stat("/dev/null").st_mode == before


@posix
def test_the_settings_file_is_its_owners_only(tmp_path, capsys):
    runner = load("ops/shim_autostart.py")
    env, kept = tmp_path / "ops/.env", tmp_path / "kept"
    kept.mkdir(mode=0o700)

    def write():
        runner.write_config(tmp_path, "claude", {"port": "8082"})

    write()
    assert stat.S_IMODE(env.stat().st_mode) == 0o600
    text, changed = env.read_text(), env.stat().st_mtime_ns
    write()
    assert env.stat().st_mtime_ns == changed, "unchanged settings are not written again"
    env.chmod(0o644)
    write()
    assert (stat.S_IMODE(env.stat().st_mode), env.read_text()) == (0o600, text)
    # The file is replaced, not rewritten: without a folder to do that in, the
    # earlier one stays and the answer says what to look at.
    env.chmod(0o644)
    env.parent.chmod(0o500)
    if not os.access(env.parent, os.W_OK):  # root may write anywhere
        assert runner.main(["--repo", str(tmp_path), "config", "claude", "--port", "8082"]) == 1
        assert "check that you own its folder and may write there" in capsys.readouterr().err
        assert env.read_text() == text
    # The user's own link to the file they keep elsewhere is followed.
    env.parent.chmod(0o700)
    target = kept / "settings"
    target.write_text("PSEUDOLIFE_PG_PORT=5433\n")
    env.unlink()
    env.symlink_to(target)
    write()
    assert env.is_symlink() and stat.S_IMODE(target.stat().st_mode) == 0o600
    assert "PSEUDOLIFE_PG_PORT=5433" in target.read_text() and "SHIM_PORT=8082" in target.read_text()
    assert sorted(p.name for p in kept.iterdir()) == ["settings"]
