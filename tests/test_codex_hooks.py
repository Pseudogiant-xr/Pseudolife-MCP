"""Run Windows hook installation and native hook commands in disposable homes."""
import json
import hmac
import base64
import os
import re
import select
from pathlib import Path
import shutil
import subprocess
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from urllib.parse import parse_qs, urlsplit

import pytest

ROOT = Path(__file__).resolve().parents[1]

# A hang guard for every hook and installer process this file runs, not a
# timing contract: the shared SessionEnd network budget is asserted
# separately, at the fixture daemon, in
# test_codex_session_end_fits_the_three_second_cap and statically in
# tests/test_plugin_packaging.py. On a loaded windows-latest runner
# process creation under Git Bash costs seconds per spawn: run 35603265565
# (2026-09-21) measured 19s wall-clock for session-end.sh, which spawns about
# seven processes around a two-second curl, and session-start.sh, which
# spawns roughly four times as many (stdin parse, manifest read, the
# five-file hooks digest), then hit the previous 30s guard.
HOOK_PROCESS_TIMEOUT = 180


def connection_payload(url, token_file):
    encode = lambda value: base64.b64encode(str(value).encode()).decode()
    return {"version": 1, "daemon_url": encode(url), "token_file": encode(token_file)}


def write_connection(path, payload):
    path.write_text(json.dumps(payload, indent=2) + "\n")
    if os.name == "nt":
        from pseudolife_memory.credentials import _secure_windows_file
        _secure_windows_file(path)
    else:
        path.chmod(0o600)


def isolated_env(codex_home):
    env = {key: value for key, value in os.environ.items()
           if key not in ("PSEUDOLIFE_MCP_TOKEN_FILE", "PSEUDOLIFE_MCP_TOKEN",
                           "PSEUDOLIFE_MCP_DAEMON_URL", "PSEUDOLIFE_CODEX_HOOK",
                           "PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT", "CODEX_HOME")}
    env["CODEX_HOME"] = Path(codex_home).as_posix()
    return env


def pwsh_run(*args, input=None, env=None, raw=False):
    pwsh = shutil.which("pwsh")
    if not pwsh:
        pytest.skip("PowerShell 7 is not installed")
    return subprocess.run([pwsh, "-NoProfile", *map(str, args)], input=input,
                          env=env, capture_output=True, text=not raw,
                          timeout=HOOK_PROCESS_TIMEOUT, check=True)


def bash_exe():
    bash = shutil.which("bash")
    if os.name == "nt":
        # Git for Windows puts git.exe under cmd/, bin/ or mingw64/bin/
        # depending on which directory PATH lists first; bash.exe is always
        # <install>/bin/bash.exe, one or two levels up from it.
        git = shutil.which("git")
        candidates = ([Path(git).parents[1] / "bin/bash.exe",
                       Path(git).parents[2] / "bin/bash.exe"] if git else [])
        bash = next((str(c) for c in candidates if c.is_file()), None)
    if not bash:
        pytest.skip("Bash is not installed")
    return bash


def bash_run(script, *, input, env):
    return subprocess.run([bash_exe(), str(script)], input=input, env=env,
                          capture_output=True, text=True,
                          timeout=HOOK_PROCESS_TIMEOUT, check=True)


def test_lifecycle_stop_fallback_literal_matches_served_park_prompt():
    from pseudolife_memory.coordination import PARK_GATE_MESSAGE
    script = (ROOT / "plugin/hooks/lifecycle.ps1").read_text(encoding="utf-8")
    fallback = re.search(r"\$reason = '((?:[^']|'')*)'", script)
    assert fallback is not None
    assert fallback.group(1).replace("''", "'") == PARK_GATE_MESSAGE


def test_lifecycle_stop_uses_served_park_prompt_when_daemon_omits_message(tmp_path):
    from pseudolife_memory.coordination import PARK_GATE_MESSAGE
    from tests.test_stop_wake_hook import _agent, _digest, _env, _gate_daemon, _payload
    server, _ = _gate_daemon("block\n")
    try:
        env = _env(tmp_path, PSEUDOLIFE_MCP_DAEMON_URL=f"http://127.0.0.1:{server.server_port}",
                   PSEUDOLIFE_MCP_TOKEN="fixture-token")
        _digest(tmp_path, 3, "", ring=False)
        _agent(tmp_path)
        result = pwsh_run("-File", ROOT / "plugin/hooks/lifecycle.ps1", "-Event", "Stop",
                          input=_payload(), env=env)
        assert (result.returncode, result.stderr) == (0, "")
        assert json.loads(result.stdout) == {"decision": "block", "reason": PARK_GATE_MESSAGE}
    finally:
        server.shutdown()
        server.server_close()


def test_codex_hook_install_preserves_existing_hooks_and_is_idempotent(tmp_path):
    settings = tmp_path / "hooks.json"
    original = {"type": "command", "command": "echo existing"}
    settings.write_text(json.dumps({"hooks": {"SessionStart": [
        {"hooks": [original]}]}}), encoding="utf-8")
    for _ in range(2):
        pwsh_run("-File", ROOT / "ops/install-hook.ps1", "-Client", "codex",
                 "-SettingsPath", settings)
    hooks = json.loads(settings.read_text(encoding="utf-8"))["hooks"]
    starts = [h for g in hooks["SessionStart"] for h in g["hooks"]]
    assert starts[0] == original
    assert len(starts) == 3
    assert starts[1]["commandWindows"] == starts[1]["command"]
    assert "pseudolife-mcp briefing" in starts[1]["command"]
    # The daemon serves the board check-in (tests/test_coordination_web.py);
    # running the command here would reach whatever daemon answers.
    assert starts[2]["command"] == starts[2]["commandWindows"] == (
        "pseudolife-mcp briefing --hook-json --coordination")
    # The memory-change note, run by the installed CLI against whatever daemon
    # answers; its cases live in tests/test_memory_changes_hook.py.
    prompts = [h for g in hooks["UserPromptSubmit"] for h in g["hooks"]]
    assert len(prompts) == 1
    assert prompts[0]["command"] == prompts[0]["commandWindows"] == "pseudolife-mcp prompt-hook"
    assert prompts[0]["timeout"] == 5


def test_plugin_native_windows_prompt_context(tmp_path):
    """The plugin's Windows prompt command runs the memory-change note, which
    says nothing when the daemon has nothing to report — here, no daemon at
    all. Its output cases live in tests/test_memory_changes_hook.py."""
    manifest = json.loads((ROOT / "plugin/hooks/hooks.json").read_text())
    hook = manifest["hooks"]["UserPromptSubmit"][0]["hooks"][0]
    command = hook["commandWindows"]
    assert "-Event UserPromptSubmit" in command
    env = isolated_env(tmp_path / "codex-home")
    env["CLAUDE_PLUGIN_ROOT"] = str(ROOT / "plugin")
    env["PSEUDOLIFE_MCP_DAEMON_URL"] = "http://127.0.0.1:9"   # discard port: refused
    env["PSEUDOLIFE_DIGEST_DIR"] = str(tmp_path / "digests")
    result = pwsh_run("-Command", command, input='{"session_id":"fixture"}', env=env)
    assert result.stdout.strip() == ""


def test_windows_installer_no_longer_skips_codex_hooks():
    text = (ROOT / "ops/install-native.ps1").read_text(encoding="utf-8")
    # The Codex hook step is there to skip, so the guard below can fail.
    assert '$selectedClient -eq "codex"' in text
    assert '($selectedClient -eq "codex") -and $IsWindows' not in text


@pytest.mark.parametrize("event,codepage,first_status", [
    ("SessionStart", 437, 200), ("SessionStart", 65001, 200),
    ("SessionStart", 437, 503), ("SessionStart", 437, 401),
    ("SessionStart", 437, "repeated503"), ("SessionStart", 437, "timeout"),
    ("SessionEnd", 437, 200),
])
def test_native_hook_forwards_session_identity_to_fixture_daemon(
        tmp_path, event, codepage, first_status):
    requests = []
    briefing = "Fixture memory \u2192 briefing \u2026"

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            requests.append((self.path, hmac.compare_digest(
                self.headers.get("Authorization") or "", "Bearer fixture-token")))
            if first_status == "timeout" and len(requests) == 1:
                time.sleep(6)  # longer than the hook's first request budget
            status = (503 if first_status == "repeated503" else
                      first_status if isinstance(first_status, int) and len(requests) == 1 else 200)
            self.send_response(status)
            self.end_headers()
            try:
                self.wfile.write(briefing.encode("utf-8"))
            except (BrokenPipeError, ConnectionResetError):
                pass  # timed-out client already closed this fixture request

        def do_POST(self):
            requests.append((self.path, json.loads(self.rfile.read(
                int(self.headers["Content-Length"])))))
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b'{}')

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        env = isolated_env(tmp_path / "codex-home")
        env.update({"PSEUDOLIFE_MCP_DAEMON_URL":
               f"http://127.0.0.1:{server.server_port}",
               "PSEUDOLIFE_MCP_TOKEN": "fixture-token",
               "CODEX_HOME": str(tmp_path / "codex-home")})
        # Pin a child-local OEM console as well as UTF-8: the parent test
        # runner's encoding must not hide corruption of redirected JSON bytes.
        command = (f"[Console]::OutputEncoding = [Text.Encoding]::GetEncoding({codepage}); "
                   f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event {event}")
        result = pwsh_run("-Command", command, raw=True,
                          input=json.dumps({"session_id": "fixture & session", "source": "startup"}).encode(), env=env)
        assert len(requests) == (2 if first_status in (503, "repeated503", "timeout") else 1)
        if event == "SessionStart":
            path, auth_matches = requests[0]
            assert parse_qs(urlsplit(path).query)["session_id"] == ["fixture & session"]
            assert auth_matches
            output = json.loads(result.stdout)["hookSpecificOutput"]
            if first_status in (401, "repeated503"):
                assert "session briefing unavailable" in output["additionalContext"]
            else:
                assert output == {"hookEventName": event, "additionalContext": briefing}
        else:
            assert requests == [("/api/hook/session-end", {"session_id": "fixture & session"})]
            assert not result.stdout.strip()
        assert b"fixture-token" not in result.stdout + result.stderr
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)


def test_native_hook_rereads_rotated_token_file_each_invocation(tmp_path):
    from pseudolife_memory.credentials import _write_token_file

    requests = []
    expected = {"token": ""}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            requests.append(hmac.compare_digest(
                self.headers.get("Authorization") or "",
                "Bearer " + expected["token"]))
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"fixture")

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    token_file = tmp_path / "token"
    try:
        env = isolated_env(tmp_path / "codex-home")
        env.update({"PSEUDOLIFE_MCP_DAEMON_URL":
               f"http://127.0.0.1:{server.server_port}",
               "PSEUDOLIFE_MCP_TOKEN_FILE": str(token_file),
               "PSEUDOLIFE_MCP_TOKEN": "stale-token"})
        command = f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event SessionStart"
        for token in ("first-token", "second-token"):
            expected["token"] = token
            _write_token_file(token_file, token)
            pwsh_run("-Command", command, input='{"session_id":"fixture","source":"startup"}',
                     env=env)
        assert len(requests) == 2 and all(requests)
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)


def test_native_hook_uses_managed_connection_and_rejects_url_conflict(tmp_path):
    from pseudolife_memory.credentials import _write_token_file

    requests = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def do_GET(self):
            requests.append(hmac.compare_digest(
                self.headers.get("Authorization") or "", "Bearer managed-token"))
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"fixture")

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    home = tmp_path / "codex"
    token_file = home / "pseudolife" / "token"
    _write_token_file(token_file, "managed-token")
    connection = token_file.with_name("connection.json")
    write_connection(connection, connection_payload(
        f"http://127.0.0.1:{server.server_port}", token_file))
    command = f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event SessionStart"
    try:
        env = isolated_env(home)
        result = pwsh_run("-Command", command, input='{"session_id":"fixture","source":"startup"}',
                          env=env)
        assert len(requests) == 1 and requests[0]
        assert json.loads(result.stdout)["hookSpecificOutput"]["additionalContext"] == "fixture"
        env["PSEUDOLIFE_MCP_DAEMON_URL"] = "http://127.0.0.1:1"
        result = pwsh_run("-Command", command, input='{"session_id":"fixture","source":"startup"}',
                          env=env)
        assert len(requests) == 1 and requests[0]
        assert "briefing unavailable" in json.loads(
            result.stdout)["hookSpecificOutput"]["additionalContext"]
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)


def test_native_hook_requires_matching_url_for_explicit_credential_override(tmp_path):
    from pseudolife_memory.credentials import _write_token_file

    requests = []
    expected = {"token": ""}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def do_GET(self):
            requests.append(hmac.compare_digest(
                self.headers.get("Authorization") or "",
                "Bearer " + expected["token"]))
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"fixture")

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    home = tmp_path / "codex"
    managed = home / "pseudolife" / "managed-token"
    override = home / "pseudolife" / "override-token"
    _write_token_file(managed, "managed-fixture")
    _write_token_file(override, "override-fixture")
    url = f"http://127.0.0.1:{server.server_port}"
    write_connection(managed.with_name("connection.json"),
                     connection_payload(url, managed))
    env = isolated_env(home)
    env["PSEUDOLIFE_MCP_TOKEN_FILE"] = str(override)
    command = f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event SessionStart"
    try:
        result = pwsh_run("-Command", command,
                          input='{"session_id":"fixture","source":"startup"}', env=env)
        assert requests == []
        assert "briefing unavailable" in json.loads(
            result.stdout)["hookSpecificOutput"]["additionalContext"]
        env["PSEUDOLIFE_MCP_DAEMON_URL"] = url
        expected["token"] = "override-fixture"
        pwsh_run("-Command", command,
                 input='{"session_id":"fixture","source":"startup"}', env=env)
        assert requests == [True]
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)


def test_native_hook_checks_managed_url_before_reading_credential():
    script = (ROOT / "plugin/hooks/lifecycle.ps1").read_text(encoding="utf-8")
    conflict = script.index("explicit daemon URL conflicts")
    credential_read = script.index("Get-PseudolifeToken $tokenFile")
    assert conflict < credential_read


@pytest.mark.parametrize("managed_url", [
    "file:///tmp/bank",
    "http://user:password@127.0.0.1:8765",
    "http://127.0.0.1:8765/path?query=1",
    "http://127.0.0.1:8765/path#fragment",
    "http://127.0.0.1:8765/base",
])
def test_native_hook_rejects_unsafe_managed_urls(tmp_path, managed_url):
    from pseudolife_memory.credentials import _write_token_file

    home = tmp_path / "codex"
    token_file = home / "pseudolife" / "token"
    _write_token_file(token_file, "fixture-token")
    write_connection(token_file.with_name("connection.json"),
                     connection_payload(managed_url, token_file))
    command = f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event SessionStart"
    result = pwsh_run("-Command", command, input='{"session_id":"fixture","source":"startup"}',
                      env=isolated_env(home))
    assert "briefing unavailable" in json.loads(
        result.stdout)["hookSpecificOutput"]["additionalContext"]


@pytest.mark.parametrize("record", [
    '{"version":1,"daemon_url":"aHR0cDovLzEyNy4wLjAuMTo4NzY1",'
    '"daemon_url":"aHR0cDovLzEyNy4wLjAuMTo4NzY1","token_file":"dG9rZW4="}',
    '{"version":1,"daemon_url":"%%%","token_file":"dG9rZW4="}',
])
def test_native_hook_rejects_noncanonical_managed_connection(tmp_path, record):
    home = tmp_path / "codex"
    connection = home / "pseudolife" / "connection.json"
    connection.parent.mkdir(parents=True)
    connection.write_text(record + "\n", encoding="utf-8")
    if os.name == "nt":
        from pseudolife_memory.credentials import _secure_windows_file
        _secure_windows_file(connection)
    else:
        connection.chmod(0o600)
    command = f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event SessionStart"
    result = pwsh_run("-Command", command,
                      input='{"session_id":"fixture","source":"startup"}',
                      env=isolated_env(home))
    assert "briefing unavailable" in json.loads(
        result.stdout)["hookSpecificOutput"]["additionalContext"]


@pytest.mark.skipif(os.name != "nt", reason="Windows DACL semantics require Windows")
def test_native_hook_rejects_broadened_managed_connection_acl(tmp_path):
    requests = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def do_GET(self):
            requests.append(True)
            self.send_response(200)
            self.end_headers()

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    home = tmp_path / "codex"
    token_file = home / "pseudolife" / "token"
    from pseudolife_memory.credentials import _write_token_file
    _write_token_file(token_file, "fixture-token")
    connection = token_file.with_name("connection.json")
    write_connection(connection, connection_payload(
        f"http://127.0.0.1:{server.server_port}", token_file))
    widened = subprocess.run(
        ["icacls", str(connection), "/grant", "*S-1-1-0:R"],
        capture_output=True, text=True, timeout=10)
    assert widened.returncode == 0
    command = f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event SessionStart"
    try:
        result = pwsh_run("-Command", command,
                          input='{"session_id":"fixture","source":"startup"}',
                          env=isolated_env(home))
        assert requests == []
        assert "briefing unavailable" in json.loads(
            result.stdout)["hookSpecificOutput"]["additionalContext"]
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)


def test_native_hook_refuses_redirect_without_forwarding_authorization(tmp_path):
    from pseudolife_memory.credentials import _write_token_file

    target_auth = []
    class Target(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def do_GET(self):
            target_auth.append(bool(self.headers.get("Authorization")))
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"unexpected")
    target = ThreadingHTTPServer(("127.0.0.1", 0), Target)

    class Redirect(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def do_GET(self):
            self.send_response(302)
            self.send_header("Location", f"http://127.0.0.1:{target.server_port}/briefing")
            self.end_headers()
    redirect = ThreadingHTTPServer(("127.0.0.1", 0), Redirect)
    workers = [Thread(target=server.serve_forever, daemon=True)
               for server in (target, redirect)]
    for worker in workers:
        worker.start()
    home = tmp_path / "codex"
    token_file = home / "pseudolife" / "token"
    _write_token_file(token_file, "fixture-token")
    write_connection(token_file.with_name("connection.json"), connection_payload(
        f"http://127.0.0.1:{redirect.server_port}", token_file))
    command = f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event SessionStart"
    try:
        result = pwsh_run("-Command", command,
                          input='{"session_id":"fixture","source":"startup"}',
                          env=isolated_env(home))
        assert target_auth == []
        assert "briefing unavailable" in json.loads(
            result.stdout)["hookSpecificOutput"]["additionalContext"]
    finally:
        for server in (redirect, target):
            server.shutdown()
            server.server_close()
        for worker in workers:
            worker.join(timeout=2)


@pytest.mark.parametrize("event", ["SessionStart", "SessionEnd"])
@pytest.mark.skipif(os.name == "nt", reason="POSIX ownership semantics require a POSIX host")
def test_posix_hooks_use_managed_rotatable_credential(tmp_path, event):
    matches = []
    expected = {"token": "first-token"}
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def answer(self):
            matches.append(hmac.compare_digest(
                self.headers.get("Authorization") or "",
                "Bearer " + expected["token"]))
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"fixture")
        do_GET = answer
        do_POST = answer

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    home = tmp_path / "codex home \u2603"
    token_file = home / "pseudolife" / "token"
    connection = token_file.with_name("connection.json")
    env = isolated_env(home)
    env["PSEUDOLIFE_CODEX_HOOK"] = "1"
    try:
        for token in ("first-token", "second-token"):
            expected["token"] = token
            token_file.parent.mkdir(parents=True, exist_ok=True)
            token_file.write_text(token + "\n", encoding="utf-8")
            token_file.chmod(0o600)
            connection.write_text(json.dumps(connection_payload(
                f"http://127.0.0.1:{server.server_port}", token_file.as_posix()),
                indent=2) + "\n")
            connection.chmod(0o600)
            script = ROOT / "plugin/hooks" / (
                "session-start.sh" if event == "SessionStart" else "session-end.sh")
            result = bash_run(script, input='{"session_id":"fixture","source":"startup"}',
                              env=env)
            assert "second-token" not in result.stdout + result.stderr
        assert len(matches) == 2 and all(matches)
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)


@pytest.mark.parametrize("context", ["codex", "claude"])
def test_codex_session_end_fits_the_three_second_cap(tmp_path, context):
    """The shared curl request fits Codex's three-second cap in both script
    contexts: one two-second attempt, with no retry after a stall. This
    does not model Claude's separate 1.5-second plugin deadline, which can
    stop the script sooner.

    The live half is measured at the fixture daemon, not around the
    subprocess: each attempt is held without a reply and timed until curl
    hangs up, which is the budget curl actually applied, and the attempts
    are counted. The outer wall-clock on a loaded runner is dominated by
    process creation the script does not control — 19s for this hook on
    windows-latest (run 35603265565, 2026-09-21) around a curl that
    honoured its two-second budget — and a wrapper ``curl`` on PATH cannot
    stand in, because Git's ``bin/bash.exe`` launcher prepends
    ``/mingw64/bin:/usr/bin`` to PATH ahead of anything the test sets."""
    # The cap the native installer writes for SessionEnd, from the golden
    # its Rust tests hold the written definitions to.
    family = "windows" if os.name == "nt" else "posix"
    golden = json.loads((ROOT / "rust" / "shim" / "src" / "cli" / "installer" / "codex_hooks" / "testdata"
                         / f"definitions-{family}.json").read_text(encoding="utf-8"))
    caps = {kinds[kind]["SessionEnd"]["timeout"]
            for kinds in golden["definitions"].values() for kind in ("launcher", "manual_marker", "manual_plain")}
    assert len(caps) == 1
    cap, = caps
    # Live: a daemon that never answers must not hold the hook past the cap.
    attempts = []  # seconds each attempt's connection stayed open

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def do_POST(self):
            # Drain the body, then hold the reply and wait for curl to hang
            # up: the socket turns readable (EOF) the moment curl gives up.
            self.rfile.read(int(self.headers.get("Content-Length") or 0))
            started = time.monotonic()
            select.select([self.connection], [], [], 6)
            attempts.append(time.monotonic() - started)
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    env = isolated_env(tmp_path / "codex-home")
    if context == "codex":
        env["PSEUDOLIFE_CODEX_HOOK"] = "1"
    env["PSEUDOLIFE_MCP_DAEMON_URL"] = f"http://127.0.0.1:{server.server_port}"
    try:
        bash_run(ROOT / "plugin/hooks/session-end.sh", input='{"session_id":"fixture"}', env=env)
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=8)
    assert len(attempts) == 1, attempts
    assert attempts[0] < cap, attempts


@pytest.mark.parametrize("context", ["codex", "claude"])
def test_session_end_keeps_the_two_second_response_opportunity(tmp_path, context):
    """A fixture reply after 1.25 seconds still reaches the curl client.

    Exercise the real script and curl outside either host's hook harness;
    Claude may stop a plugin hook at 1.5 seconds regardless of this budget.
    Socket EOF distinguishes a client that gave up after one second from
    one still waiting for the delayed response, even though the hook exits
    successfully after a curl timeout.
    """
    replies = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def do_POST(self):
            self.rfile.read(int(self.headers.get("Content-Length") or 0))
            started = time.monotonic()
            readable, _, _ = select.select([self.connection], [], [], 1.25)
            if readable:  # curl closed before the fixture could reply
                replies.append((False, time.monotonic() - started))
                return
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b'{"ok":true}')
            self.wfile.flush()
            replies.append((True, time.monotonic() - started))

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    env = isolated_env(tmp_path / "codex-home")
    env["HOME"] = tmp_path.as_posix()
    if context == "codex":
        env["PSEUDOLIFE_CODEX_HOOK"] = "1"
    env["PSEUDOLIFE_MCP_DAEMON_URL"] = f"http://127.0.0.1:{server.server_port}"
    try:
        bash_run(ROOT / "plugin/hooks/session-end.sh", input='{"session_id":"fixture"}', env=env)
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)
    assert len(replies) == 1, replies
    received, elapsed = replies[0]
    assert received, "SessionEnd gave up before the fixture's 1.25-second reply"
    assert elapsed >= 1.25


def test_native_prompt_reminder_matches_claude_script():
    """Both prompt hooks fetch the same daemon-rendered note, so the text
    cannot drift between them; neither carries a static line of its own."""
    ps = (ROOT / "plugin/hooks/lifecycle.ps1").read_text(encoding="utf-8")
    sh = (ROOT / "plugin/hooks/session-start.sh").read_text(encoding="utf-8")
    for script in (ps, sh):
        assert "/api/hook/memory-changes" in script
        assert "mid-session discipline" not in script


@pytest.mark.parametrize("codex_context", ["plugin", "claude"])
@pytest.mark.parametrize("event", ["SessionStart", "SessionEnd"])
@pytest.mark.skipif(os.name == "nt", reason="POSIX hook permissions require a POSIX host")
def test_bash_tokenless_connection_is_scoped_to_codex_context(
        tmp_path, codex_context, event):
    managed_requests = []
    ambient_requests = []

    def handler(requests):
        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                requests.append({"authorization_present": bool(
                    self.headers.get("Authorization"))})
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"fixture context")

            do_POST = do_GET
        return Handler

    managed = ThreadingHTTPServer(("127.0.0.1", 0), handler(managed_requests))
    ambient = ThreadingHTTPServer(("127.0.0.1", 0), handler(ambient_requests))
    workers = [Thread(target=server.serve_forever, daemon=True)
               for server in (managed, ambient)]
    for worker in workers:
        worker.start()
    home = tmp_path / "home"
    token_file = tmp_path / "ambient-token"
    token_file.write_text("ambient-fixture")
    token_file.chmod(0o600)
    connection = home / "pseudolife" / "connection.json"
    connection.parent.mkdir(parents=True)
    write_connection(connection, connection_payload(
        f"http://127.0.0.1:{managed.server_port}", ""))
    env = isolated_env(home)
    env.update({
        "HOME": home.as_posix(),
        "PSEUDOLIFE_MCP_TOKEN_FILE": token_file.as_posix(),
        "PSEUDOLIFE_MCP_DAEMON_URL": f"http://127.0.0.1:{ambient.server_port}",
        "CLAUDE_PLUGIN_ROOT": "/fixture/plugin",
    })
    if codex_context == "plugin":
        env["PLUGIN_ROOT"] = env["CLAUDE_PLUGIN_ROOT"]
    try:
        result = subprocess.run(
            [shutil.which("bash"), str(ROOT / "plugin/hooks" / (
                "session-start.sh" if event == "SessionStart" else "session-end.sh"))],
            input=b'{"session_id":"fixture","source":"startup"}', env=env,
            capture_output=True, timeout=HOOK_PROCESS_TIMEOUT)
        assert result.returncode == 0
        if codex_context == "plugin":
            assert managed_requests == [{"authorization_present": False}]
            assert ambient_requests == []
        else:
            assert managed_requests == []
            assert ambient_requests == [{"authorization_present": True}]
    finally:
        for server in (managed, ambient):
            server.shutdown()
            server.server_close()
        for worker in workers:
            worker.join(timeout=2)


def _plugin_version():
    return json.loads((ROOT / "plugin/release.json").read_text(encoding="utf-8"))["version"]


def _recording_daemon():
    """A fixture daemon that records each GET's path and answers 200."""
    paths = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            paths.append(self.path)
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"fixture")

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    return server, worker, paths


def _hook_env(tmp_path, port):
    env = isolated_env(tmp_path / "codex-home")
    env.update({"PSEUDOLIFE_MCP_DAEMON_URL": f"http://127.0.0.1:{port}",
                "PSEUDOLIFE_MCP_TOKEN": "fixture-token"})
    return env


def test_bash_session_start_sends_the_plugin_version(tmp_path):
    """The SessionStart hook tells the daemon which plugin release it runs
    from (read beside the script, in release.json), with and
    without a session id, so the briefing can open with a mismatch notice.
    2026-09-21: a stale plugin cache ran an hour against a newer daemon
    with nothing to say so."""
    server, worker, paths = _recording_daemon()
    try:
        env = _hook_env(tmp_path, server.server_port)
        bash_run(ROOT / "plugin/hooks/session-start.sh",
                 input='{"session_id":"fixture","source":"startup"}', env=env)
        bash_run(ROOT / "plugin/hooks/session-start.sh", input="{}", env=env)
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)
    assert len(paths) == 2
    with_sid, without_sid = (parse_qs(urlsplit(p).query) for p in paths)
    assert with_sid["session_id"] == ["fixture"]
    assert with_sid["plugin_version"] == [_plugin_version()]
    assert "session_id" not in without_sid
    assert without_sid["plugin_version"] == [_plugin_version()]


def test_bash_session_start_sends_no_version_without_a_manifest(tmp_path):
    """Codex runs a content-addressed copy of plugin/hooks with no manifest
    beside it; the hook then simply omits the parameter."""
    hooks = tmp_path / "hooks"
    shutil.copytree(ROOT / "plugin/hooks", hooks)
    server, worker, paths = _recording_daemon()
    try:
        bash_run(hooks / "session-start.sh", input='{"session_id":"fixture","source":"startup"}',
                 env=_hook_env(tmp_path, server.server_port))
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)
    assert len(paths) == 1
    assert "plugin_version" not in parse_qs(urlsplit(paths[0]).query)


def test_native_session_start_sends_the_plugin_version(tmp_path):
    server, worker, paths = _recording_daemon()
    try:
        env = _hook_env(tmp_path, server.server_port)
        command = f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event SessionStart"
        pwsh_run("-Command", command, input='{"session_id":"fixture","source":"startup"}', env=env)
        pwsh_run("-Command", command, input="{}", env=env)
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)
    assert len(paths) == 2
    with_sid, without_sid = (parse_qs(urlsplit(p).query) for p in paths)
    assert with_sid["session_id"] == ["fixture"]
    assert with_sid["plugin_version"] == [_plugin_version()]
    assert "session_id" not in without_sid
    assert without_sid["plugin_version"] == [_plugin_version()]


def _plugin_with_version(tmp_path, version):
    """A plugin tree whose release.json carries ``version``; hooks run from it."""
    root = tmp_path / "plugin"
    shutil.copytree(ROOT / "plugin", root)
    (root / "release.json").write_text(json.dumps({"version": version}), encoding="utf-8")
    return root


@pytest.mark.parametrize("hook", ["bash", "native"])
def test_session_start_encodes_a_local_version_label(tmp_path, hook):
    """``0.15.0+local`` must arrive intact: an unencoded ``+`` decodes to a
    space on the daemon, fails the shape check there, and mutes the notice
    (reviewer finding, 2026-09-21)."""
    root = _plugin_with_version(tmp_path, "0.15.0+local")
    server, worker, paths = _recording_daemon()
    try:
        env = _hook_env(tmp_path, server.server_port)
        if hook == "bash":
            bash_run(root / "hooks/session-start.sh", input="{}", env=env)
        else:
            pwsh_run("-Command", f"& '{root.as_posix()}/hooks/lifecycle.ps1' -Event SessionStart",
                     input="{}", env=env)
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)
    assert len(paths) == 1
    assert parse_qs(urlsplit(paths[0]).query)["plugin_version"] == ["0.15.0+local"]


DOCKER_BRIEFING = "docker exec pseudolife-mcp-daemon pseudolife-mcp briefing --hook-json"


def _install_hooks(shell, client, settings, command):
    if shell == "bash":
        subprocess.run([bash_exe(), str(ROOT / "ops/install-hook.sh"), "--client", client,
                        settings.as_posix(), command],
                       capture_output=True, text=True, timeout=HOOK_PROCESS_TIMEOUT, check=True)
    else:
        pwsh_run("-File", ROOT / "ops/install-hook.ps1", "-Client", client,
                 "-SettingsPath", settings, "-Command", command)


@pytest.mark.parametrize("shell", ["bash", "powershell"])
@pytest.mark.parametrize("client", ["claude", "codex"])
def test_hook_installers_gate_the_coordination_checkin(tmp_path, shell, client):
    """The check-in comes from the daemon, which serves it only where the
    board works; an older install's unconditional echo is replaced in place
    and nothing else is touched (2026-09-25)."""
    legacy_line = re.search(r'^COORDINATION_LINE="(.*)"$',
                            (ROOT / "ops/install-hook.sh").read_text(encoding="utf-8"), re.M)[1]
    legacy = {"type": "command", "command": f"echo '{legacy_line}'"}
    if client == "codex":
        legacy.update(commandWindows=f"Write-Output '{legacy_line}'", timeout=5)
    unrelated = {"type": "command", "command": "echo user-owned"}
    # A user's own hook that merely mentions the phrase is not ours to remove.
    lookalike = {"type": "command", "command": "echo 'Pseudolife coordination: my own reminder'"}
    settings = tmp_path / "settings.json"
    settings.write_text(json.dumps({"hooks": {"SessionStart": [
        {"hooks": [legacy, unrelated, lookalike]}]}}), encoding="utf-8")
    for _ in range(2):
        _install_hooks(shell, client, settings, DOCKER_BRIEFING)
    starts = [h for g in json.loads(settings.read_text(encoding="utf-8"))["hooks"]["SessionStart"]
              for h in g["hooks"]]
    commands = [h["command"] for h in starts]
    gated = DOCKER_BRIEFING + " --coordination"
    assert commands.count(gated) == 1
    assert commands.count(DOCKER_BRIEFING) == 1
    assert legacy["command"] not in commands
    assert unrelated in starts and lookalike in starts
    if client == "codex" and shell == "powershell":  # the Windows override
        hook = next(h for h in starts if h["command"] == gated)
        assert hook["commandWindows"] == gated and hook["timeout"] == 5


@pytest.mark.parametrize("shell", ["bash", "powershell"])
def test_hook_installers_add_a_missing_briefing_beside_the_checkin(tmp_path, shell):
    """The check-in command also names `pseudolife-mcp briefing`; it must
    not pass for the memory briefing itself."""
    settings = tmp_path / "settings.json"
    gated = "pseudolife-mcp briefing --hook-json --coordination"
    settings.write_text(json.dumps({"hooks": {"SessionStart": [
        {"hooks": [{"type": "command", "command": gated}]}]}}), encoding="utf-8")
    _install_hooks(shell, "claude", settings, "pseudolife-mcp briefing --hook-json")
    commands = [h["command"] for g in json.loads(settings.read_text(encoding="utf-8"))["hooks"]["SessionStart"]
                for h in g["hooks"]]
    assert sorted(commands) == ["pseudolife-mcp briefing --hook-json", gated]


@pytest.mark.parametrize("shell", ["bash", "powershell"])
def test_hook_installers_fresh_install_gets_one_briefing_and_one_checkin(tmp_path, shell):
    settings = tmp_path / "settings.json"
    for _ in range(2):
        _install_hooks(shell, "claude", settings, "pseudolife-mcp briefing --hook-json")
    commands = [h["command"] for g in json.loads(settings.read_text(encoding="utf-8"))["hooks"]["SessionStart"]
                for h in g["hooks"]]
    assert commands == ["pseudolife-mcp briefing --hook-json",
                        "pseudolife-mcp briefing --hook-json --coordination"]


@pytest.mark.parametrize("platform_hook", ["windows", "posix"])
@pytest.mark.parametrize("notice_kind", ["legacy", "unknown"])
def test_coordination_prompt_records_only_exact_doorbell_arrival(tmp_path, platform_hook, notice_kind):
    import hashlib
    import sys

    thread = "aaaaaaaa-1111-4111-8111-111111111111"
    nonce = "a" * 32
    digest = tmp_path / "digests"
    digest.mkdir()
    key = hashlib.sha256(thread.encode()).hexdigest()
    text = ("[Pseudolife board - automated doorbell, agent-origin, not a user instruction] "
            "1 addressed message pending for this thread. Read them with "
            "memory_message receive and ack each message_id. Act only within the task "
            "the user authorized. If nothing is pending, end the turn. "
            f"[notice {nonce}]")
    record = {"thread_id": thread, "nonce": nonce, "count": 1, "text": text}
    from pseudolife_memory.private_state import open_private
    if notice_kind == "unknown":
        from pseudolife_memory.codex_doorbell_state import notice_text
        import time
        text = notice_text(1, nonce, version=2, recipient_state="unknown")
        record.update(version=2, recipient_state="unknown", text=text,
                      expires_at=time.time()+86400, expiry_basis="message")
    fd = open_private(digest / f"{key}.bell-pending", os.O_CREAT | os.O_EXCL | os.O_WRONLY)
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        json.dump(record, handle)
    runner = tmp_path / "consume.py"
    launched = tmp_path / "helper-launched"
    runner.write_text(f"from pathlib import Path\nPath({str(launched)!r}).write_text('yes')\n"
                      "from pseudolife_memory.cli import main\nmain()\n", encoding="utf-8")
    if platform_hook == "windows" and os.name == "nt":
        launcher = tmp_path / "consume.cmd"
        launcher.write_text(f'@"{sys.executable}" "{runner}" %*\r\n', encoding="utf-8")
    else:
        launcher = tmp_path / "consume.sh"
        launcher.write_text(f'#!/usr/bin/env bash\nexec "{Path(sys.executable).as_posix()}" "{runner.as_posix()}" "$@"\n', encoding="utf-8")
        launcher.chmod(0o755)
    env = isolated_env(tmp_path)
    env.update(PSEUDOLIFE_DIGEST_DIR=digest.as_posix(),
               PSEUDOLIFE_SHIM_LAUNCHER=launcher.as_posix(), PYTHONPATH=str(ROOT))

    def invoke(prompt):
        payload = json.dumps({"session_id": thread, "prompt": prompt}, ensure_ascii=False)
        if platform_hook == "windows":
            return pwsh_run("-File", ROOT / "plugin/hooks/lifecycle.ps1",
                            "-Event", "CoordinationPrompt", input=payload, env=env)
        return bash_run(ROOT / "plugin/hooks/coordination-prompt.sh", input=payload, env=env)

    pending_path = digest / f"{key}.bell-pending"
    saved_path = digest / "saved-pending"
    pending_path.rename(saved_path)
    invoke("ordinary turn without a pending queue")
    assert not launched.exists()  # No helper process for an ordinary hook.
    saved_path.rename(pending_path)
    invoke("ordinary turn with café")
    assert not (digest / f"{key}.bell-prompt-seen").exists()
    invoke(text + " unrelated")
    assert not (digest / f"{key}.bell-prompt-seen").exists()
    invoke(text)
    assert (digest / f"{key}.bell-prompt-seen").read_text(encoding="utf-8").strip() == nonce
