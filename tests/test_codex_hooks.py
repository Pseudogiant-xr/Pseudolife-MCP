"""Run Windows hook installation and native hook commands in disposable homes."""
import hashlib
import json
import hmac
import os
import re
import select
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from urllib.parse import parse_qs, urlsplit

import pytest

from rust.harness_support.private_fixture import write_owner_only
from tests.hook_helpers import connection_payload, write_connection, write_token_file
from tests.native_client_stub import real_binary
from tests.rust_consts import str_const

ROOT = Path(__file__).resolve().parents[1]
# The park prompt the daemon serves (rust/daemon/src/board/http.rs).
PARK_GATE_MESSAGE = str_const("PARK_GATE_MESSAGE", ROOT / "rust" / "daemon" / "src" / "board" / "http.rs")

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
    script = (ROOT / "plugin/hooks/lifecycle.ps1").read_text(encoding="utf-8")
    fallback = re.search(r"\$reason = '((?:[^']|'')*)'", script)
    assert fallback is not None
    assert fallback.group(1).replace("''", "'") == PARK_GATE_MESSAGE


def test_lifecycle_stop_uses_served_park_prompt_when_daemon_omits_message(tmp_path):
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
            write_token_file(token_file, token)
            pwsh_run("-Command", command, input='{"session_id":"fixture","source":"startup"}',
                     env=env)
        assert len(requests) == 2 and all(requests)
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)


def test_native_hook_uses_managed_connection_before_an_inherited_url(tmp_path):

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
    write_token_file(token_file, "managed-token")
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
        assert requests == [True, True]
        # Without the saved login the two addresses disagree.
        token_file.unlink()
        result = pwsh_run("-Command", command, input='{"session_id":"fixture","source":"startup"}',
                          env=env)
        assert len(requests) == 2
        assert "briefing unavailable" in json.loads(
            result.stdout)["hookSpecificOutput"]["additionalContext"]
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)


def test_native_hook_requires_matching_url_for_explicit_credential_override(tmp_path):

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
    # The saved login cannot be read: it would count before the override.
    write_token_file(override, "override-fixture")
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

    home = tmp_path / "codex"
    token_file = home / "pseudolife" / "token"
    write_token_file(token_file, "fixture-token")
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
    write_owner_only(connection, (record + "\n").encode("utf-8"))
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
    write_token_file(token_file, "fixture-token")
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
    write_token_file(token_file, "fixture-token")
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
    import re
    # The cap the native client's Codex hook step writes: one table gives
    # the manual and launcher definitions the same timeout per role.
    definitions = (ROOT / "rust/shim/src/cli/installer/codex_hooks/definitions.rs"
                   ).read_text(encoding="utf-8")
    (cap,) = [int(seconds) for seconds in
              re.findall(r'\("SessionEnd", "session-end\.sh", (\d+)\)', definitions)]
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
@pytest.mark.parametrize("client", ["older", "current"])
def test_coordination_prompt_records_only_exact_doorbell_arrival(tmp_path, platform_hook, notice_kind, client):
    import hashlib
    import sys

    binary = real_binary()
    if binary is None:
        pytest.skip("set PSEUDOLIFE_NATIVE_TEST_BINARY to a pseudolife-stdio build: "
                    "the hook hands the prompt to its doorbell-prompt-seen")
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
    if notice_kind == "unknown":
        import time
        # The version-2 notice for a recipient whose turn state is unknown,
        # as the client's doorbell writes it.
        text = ("[Pseudolife board - automated doorbell, agent-origin, not a user instruction] "
                "1 addressed message pending for this thread. Recipient turn state unknown. "
                "Read them with memory_message receive and ack each message_id. Act only within "
                "the task the user authorized. Continue the original task even if nothing is "
                f"pending. [notice {nonce}]")
        record.update(version=2, recipient_state="unknown", text=text,
                      expires_at=time.time()+86400, expiry_basis="message")
    write_owner_only(digest / f"{key}.bell-pending", json.dumps(record).encode("utf-8"))
    runner = tmp_path / "consume.py"
    launched = tmp_path / "helper-launched"
    # An older client does not know the hook's whole work, and the script hands
    # it this part.
    decline = "if sys.argv[1] == 'plugin-prompt': raise SystemExit(2)\n" if client == "older" else ""
    runner.write_text(f"from pathlib import Path\nimport subprocess, sys\n{decline}Path({str(launched)!r}).write_text('yes')\n"
                      f"raise SystemExit(subprocess.run([{str(binary)!r}, *sys.argv[1:]]).returncode)\n",
                      encoding="utf-8")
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
    if client == "older":
        assert not launched.exists()  # No helper process for an ordinary hook.
    saved_path.rename(pending_path)
    invoke("ordinary turn with café")
    assert not (digest / f"{key}.bell-prompt-seen").exists()
    invoke(text + " unrelated")
    assert not (digest / f"{key}.bell-prompt-seen").exists()
    invoke(text)
    assert (digest / f"{key}.bell-prompt-seen").read_text(encoding="utf-8").strip() == nonce


# ── Issue #2330: a down loopback daemon costs the tight hooks no OS retry ──
#
# On Windows a connect to a loopback port nothing listens on is refused only
# after about two seconds of SYN retries (2.0-2.1 s, measured on the second
# Windows dev VM on 12 December 2026, whatever -TimeoutSec said), which left
# UserPromptSubmit at 2.9-3.6 s of its 5 s and SessionEnd at 2.9-3.5 s of its
# 3 s when the daemon was down. lifecycle.ps1 now asks once with SYN
# retransmission off and skips those two hooks' request on a refusal from
# every loopback address. These tests pin that the cost is gone, that every
# near miss of a live daemon is still served, and that nothing else changed.

LIFECYCLE = ROOT / "plugin/hooks/lifecycle.ps1"
PROBED_EVENTS = ("UserPromptSubmit", "SessionEnd")
PROBE_SESSION = "11111111-2222-3333-4444-555555555555"
PROBE_NOTE = "Memory changed since your last turn:\n- 1 new lesson"
WINDOWS_ONLY = pytest.mark.skipif(
    os.name != "nt", reason="the refused-SYN retry the probe avoids is Windows behaviour")
# Makes `[Net.Sockets.Socket]::new(...)` inside the script throw, or answer
# IOControl with "operation not supported" (WSAEOPNOTSUPP), through a type
# accelerator registered before the script runs: the probe's failure paths
# without a test switch in the product.
_ACCELERATOR = ("[psobject].Assembly.GetType('System.Management.Automation.TypeAccelerators')"
                "::Add('Net.Sockets.Socket', [{name}]); ")
PROBE_THROWS = ("class ProbeFault { ProbeFault($f, $t, $p) { throw 'injected probe fault' } }; "
                + _ACCELERATOR.format(name="ProbeFault"))
PROBE_UNSUPPORTED = ("class NoRtoOption { NoRtoOption($f, $t, $p) {} "
                     "[int] IOControl([int]$code, [byte[]]$in, [byte[]]$out) "
                     "{ throw [Net.Sockets.SocketException]::new(10045) } [void] Dispose() {} }; "
                     + _ACCELERATOR.format(name="NoRtoOption"))


def _budget(event):
    """The hooks.json timeout of the handler lifecycle.ps1 serves for
    ``event`` on Windows (user-prompt-submit.sh, session-end.sh elsewhere)."""
    script = {"UserPromptSubmit": "user-prompt-submit.sh", "SessionEnd": "session-end.sh"}[event]
    manifest = json.loads((ROOT / "plugin/hooks/hooks.json").read_text(encoding="utf-8"))
    [timeout] = [hook["timeout"] for group in manifest["hooks"][event] for hook in group["hooks"]
                 if script in hook.get("command", "")]
    return timeout


def _closed_loopback_port():
    """A port nothing listens on, on 127.0.0.1 and (where the host has IPv6)
    on ::1 alike, since ``localhost`` probes both."""
    for _ in range(20):
        with socket.socket() as v4:
            v4.bind(("127.0.0.1", 0))
            port = v4.getsockname()[1]
            if not socket.has_ipv6:
                return port
            try:
                with socket.socket(socket.AF_INET6) as v6:
                    v6.bind(("::1", port))
                    return port
            except OSError:
                continue
    raise AssertionError("no loopback port free on both address families")


def _run_lifecycle(event, url, tmp_path, *, prelude="", payload=None, env_extra=None):
    """One run of the native hook as Codex starts it (``-File``), or after
    ``prelude`` under ``-Command``; returns (seconds, completed process) and
    stamps the process's end on the result as ``ended``. No proxy, launcher
    or local-app-data setting of the host reaches it. ``pwsh_run`` raises on
    a non-zero exit."""
    env = isolated_env(tmp_path / "codex-home")
    for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"):
        env.pop(name, None)
        env.pop(name.lower(), None)
    # The switches that turn the Stop gate and coordination off.
    env.pop("PSEUDOLIFE_AGENT_WAKE_HOOK", None)
    env.pop("PSEUDOLIFE_AGENT_COORDINATION", None)
    env.update(PSEUDOLIFE_MCP_DAEMON_URL=url, PSEUDOLIFE_MCP_TOKEN="fixture-token",
               PSEUDOLIFE_DIGEST_DIR=str(tmp_path / "digests"),
               PSEUDOLIFE_SHIM_LAUNCHER=str(tmp_path / "no-launcher"),
               LOCALAPPDATA=str(tmp_path / "localappdata"))
    env.update(env_extra or {})
    body = json.dumps(payload if payload is not None else {"session_id": PROBE_SESSION, "prompt": "hi"})
    args = (("-Command", f"{prelude}& '{LIFECYCLE.as_posix()}' -Event {event}") if prelude
            else ("-File", LIFECYCLE, "-Event", event))
    started = time.monotonic()
    result = pwsh_run(*args, input=body, env=env)
    result.ended = time.monotonic()
    return result.ended - started, result


def _down_cost(event, host, tmp_path, *, prelude=""):
    """Three interleaved pairs: the hook against a closed ``host`` port, and
    the same run with a URL the script rejects before any request (same
    start, parse and files). Returns ([closed - rejected], [closed totals],
    [outputs])."""
    port = _closed_loopback_port()
    deltas, totals, outputs = [], [], []
    for _ in range(3):
        closed_s, closed = _run_lifecycle(event, f"http://{host}:{port}", tmp_path, prelude=prelude)
        rejected_s, rejected = _run_lifecycle(event, f"http://{host}:{port}/x", tmp_path, prelude=prelude)
        deltas.append(closed_s - rejected_s)
        totals.append(closed_s)
        outputs += [(closed.stdout, closed.stderr), (rejected.stdout, rejected.stderr)]
    return deltas, totals, outputs


class _HookDaemon:
    """A loopback daemon for the hook paths: memory-changes answers a cursor
    and ``PROBE_NOTE``, session-start a briefing, session-end ``{}``, any
    other path an empty body. Records each connection's request line cut at
    the query (``b""`` for one that sent nothing), each request's method,
    path, ``since`` and body, and when the last reply was about to be sent.
    ``accept_after`` holds the first accept, so the handshake completes in
    the kernel and the daemon takes the connection late; ``answer_after``
    holds each reply. A request through a proxy names the whole URL; its
    path is recorded the same."""

    def __init__(self, port=0, *, accept_after=0.0, answer_after=0.0):
        stub = self
        self.first_lines, self.requests, self.replied_at, self._held = [], [], None, False

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def handle(self):
                self.close_connection = True
                try:
                    self.raw_requestline = self.rfile.readline(65537)
                except OSError:
                    self.raw_requestline = None
                stub.first_lines.append((self.raw_requestline or b"").split(b"?")[0])
                if not self.raw_requestline or not self.parse_request():
                    return
                body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                parts = urlsplit(self.path)
                stub.requests.append((self.command, parts.path,
                                      parse_qs(parts.query).get("since"), body))
                time.sleep(answer_after)
                # Stamped before the reply leaves, so a hook that ended
                # after this stamp was still waiting when it was sent.
                stub.replied_at = time.monotonic()
                answer = {"/api/hook/memory-changes": ("200.250000\n" + PROBE_NOTE + "\n").encode(),
                          "/api/hook/session-start": b"Fixture briefing",
                          "/api/hook/session-end": b"{}"}.get(parts.path, b"")
                self.send_response(200)
                self.send_header("Content-Length", str(len(answer)))
                self.end_headers()
                self.wfile.write(answer)
                self.wfile.flush()

        class Server(ThreadingHTTPServer):
            # close() joins every handler, so what they record is complete
            # once it returns; the hook has exited by then, so none blocks.
            daemon_threads = False

            def get_request(self):
                if accept_after and not stub._held:
                    stub._held = True
                    time.sleep(accept_after)
                return super().get_request()

        self.server = Server(("127.0.0.1", port), Handler)
        self.worker = Thread(target=self.server.serve_forever, daemon=True)
        self.worker.start()
        self.url = f"http://127.0.0.1:{self.server.server_port}"

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        self.worker.join(timeout=5)


def _context(stdout):
    return json.loads(stdout)["hookSpecificOutput"]["additionalContext"] if stdout.strip() else ""


@WINDOWS_ONLY
@pytest.mark.parametrize("host", ["127.0.0.1", "localhost", "[::1]"])
@pytest.mark.parametrize("event", PROBED_EVENTS)
def test_native_tight_hooks_skip_a_down_loopback_daemon_without_the_os_retry(
        tmp_path, event, host, record_property):
    """The regression gate for #2330, measured as a difference so that runner
    load does not decide it: each closed-port run is paired with a run whose
    URL the script rejects before any request, and the median of three
    differences must stay under 1.0 s. Before the fix that difference is the
    OS's refused-SYN retry, at least 2.0 s (2.0-2.5 s measured under load on
    the second Windows dev VM, 12 December 2026); with it, about 0-0.1 s.
    That is a 1 s margin either side; pairing cancels the load on pwsh's own
    start, and the median drops a one-off stall on either side of a pair (a
    minimum would keep the one pair whose control run stalled, the sample
    most likely to hide the retry). Each run's totals are recorded as junit
    properties. What the hook prints is master's for a down daemon: nothing,
    and exit 0.

    The total is gated too, at half the event's hooks.json budget (median of
    the three closed-port runs): the 20-run windows-latest stress loop at
    e8cee452f (run 48845258126, 12 December 2026, 180 runs per event) saw
    UserPromptSubmit at median 0.58 s and at most 1.36 s, SessionEnd at
    median 0.55 s and at most 0.66 s, and the worst median of three at 0.66
    and 0.64 s, more than twice clear of 2.5 and 1.5 s."""
    deltas, totals, outputs = _down_cost(event, host, tmp_path)
    record_property("closed_totals_s", ",".join(f"{t:.3f}" for t in totals))
    record_property("closed_minus_rejected_s", ",".join(f"{d:.3f}" for d in deltas))
    assert set(outputs) == {("", "")}
    assert sorted(deltas)[1] < 1.0, (
        f"{event} against a closed {host} port still pays the connect retry: "
        f"differences {deltas}, totals {totals}")
    assert sorted(totals)[1] < _budget(event) / 2, (
        f"{event} against a closed {host} port uses more than half its "
        f"{_budget(event)} s budget: totals {totals}")


@pytest.mark.parametrize("event", PROBED_EVENTS)
def test_native_tight_hooks_print_nothing_for_a_down_loopback_daemon(tmp_path, event):
    """With nothing listening at the loopback daemon URL, the probed hooks end
    as master's did after its refused request: exit 0, nothing on stdout or
    stderr. Untimed, so the required Windows lane can run it; the timing
    gate above runs in the nightly lane."""
    _, result = _run_lifecycle(event, f"http://127.0.0.1:{_closed_loopback_port()}", tmp_path)
    assert (result.returncode, result.stdout, result.stderr) == (0, "", "")


@WINDOWS_ONLY
@pytest.mark.parametrize("prelude", [PROBE_THROWS, PROBE_UNSUPPORTED], ids=["throws", "unsupported"])
def test_native_probe_failure_makes_todays_request(tmp_path, prelude):
    """When the probe throws, or the socket option is refused, the hook makes
    the request it made before: a live daemon sees exactly that request and
    no probe connection (which also proves the fault was injected, since a
    working probe adds a silent one), and the note is printed."""
    daemon = _HookDaemon()
    try:
        _, result = _run_lifecycle("UserPromptSubmit", daemon.url, tmp_path, prelude=prelude)
    finally:
        daemon.close()
    assert (result.stderr, _context(result.stdout)) == ("", PROBE_NOTE)
    assert daemon.first_lines == [b"GET /api/hook/memory-changes"]


@WINDOWS_ONLY
def test_native_prompt_hook_through_a_proxy_is_not_probed(tmp_path):
    """With HTTP_PROXY set, .NET sends a loopback request to the proxy, so a
    refusal at the daemon's port says nothing about it: the hook asks the
    proxy as before. The daemon's port is closed; the proxy answers."""
    proxy = _HookDaemon()
    try:
        _, result = _run_lifecycle("UserPromptSubmit", f"http://127.0.0.1:{_closed_loopback_port()}",
                                   tmp_path, env_extra={"HTTP_PROXY": proxy.url})
    finally:
        proxy.close()
    assert (result.stderr, _context(result.stdout)) == ("", PROBE_NOTE)
    assert [r[1] for r in proxy.requests] == ["/api/hook/memory-changes"]


@WINDOWS_ONLY
def test_native_prompt_hook_that_bypasses_the_proxy_is_probed(tmp_path):
    """With HTTP_PROXY set and NO_PROXY naming the daemon's host, .NET sends
    the request straight to the daemon, so the hook probes it as without a
    proxy: the daemon sees the silent probe and then the request itself.
    The proxy names a closed port, so a request sent there would fail."""
    daemon = _HookDaemon()
    try:
        _, result = _run_lifecycle("UserPromptSubmit", daemon.url, tmp_path, env_extra={
            "HTTP_PROXY": f"http://127.0.0.1:{_closed_loopback_port()}", "NO_PROXY": "127.0.0.1"})
    finally:
        daemon.close()
    assert (result.stderr, _context(result.stdout)) == ("", PROBE_NOTE)
    assert sorted(daemon.first_lines) == [b"", b"GET /api/hook/memory-changes"]


@WINDOWS_ONLY
def test_native_probe_asks_every_localhost_address(tmp_path):
    """``localhost`` resolves to ::1 first, then 127.0.0.1. A daemon that
    listens only on 127.0.0.1 is refused on ::1 and accepts on 127.0.0.1, so
    the probe must not stop at the first refusal: the daemon sees its silent
    connection, and the hook makes the request as on master (which then
    loses this daemon to the OS's ::1 retry, #2332)."""
    daemon = _HookDaemon()
    try:
        _run_lifecycle("UserPromptSubmit", f"http://localhost:{daemon.server.server_port}", tmp_path)
    finally:
        daemon.close()
    assert b"" in daemon.first_lines


@pytest.mark.parametrize("event", PROBED_EVENTS)
def test_native_tight_hooks_serve_a_daemon_that_accepts_late(tmp_path, event):
    """A daemon whose listener holds the first accept for 0.8 s is up: the
    kernel completed the handshake, so the probe sees an accept and the
    request goes as before and waits for the reply, inside its old
    two-second bound."""
    daemon = _HookDaemon(accept_after=0.8)
    try:
        _, result = _run_lifecycle(event, daemon.url, tmp_path)
    finally:
        daemon.close()
    _assert_served(event, result, daemon)


@pytest.mark.parametrize("event", PROBED_EVENTS)
def test_native_tight_hooks_serve_a_daemon_that_answers_late(tmp_path, event):
    """A daemon that answers 1.0 s after the request, inside the old
    two-second bound, is still served, and the hook waits for its reply."""
    daemon = _HookDaemon(answer_after=1.0)
    try:
        _, result = _run_lifecycle(event, daemon.url, tmp_path)
    finally:
        daemon.close()
    _assert_served(event, result, daemon)


def _assert_served(event, result, daemon):
    assert result.stderr == ""
    assert daemon.replied_at is not None and result.ended > daemon.replied_at
    if event == "UserPromptSubmit":
        assert _context(result.stdout) == PROBE_NOTE
        assert [r[1] for r in daemon.requests] == ["/api/hook/memory-changes"]
    else:
        assert result.stdout == ""
        assert [(r[0], r[1], json.loads(r[3])) for r in daemon.requests] == [
            ("POST", "/api/hook/session-end", {"session_id": PROBE_SESSION})]


def test_native_probe_sends_nothing_and_the_request_follows(tmp_path):
    """Against a live daemon the request still goes, once, and any other
    connection (the probe's, on Windows) sends no byte: no request, no
    credential. A required-lane pick, so it does not insist the probe
    connected inside its 250 ms window on a cold runner; the NO_PROXY and
    localhost tests pin that a probe runs."""
    daemon = _HookDaemon()
    try:
        _, result = _run_lifecycle("UserPromptSubmit", daemon.url, tmp_path)
    finally:
        daemon.close()
    assert _context(result.stdout) == PROBE_NOTE
    requests = [line for line in daemon.first_lines if line]
    assert requests == [b"GET /api/hook/memory-changes"]
    assert daemon.first_lines.count(b"") <= (1 if os.name == "nt" else 0)


def test_native_prompt_hook_skip_defers_the_note_to_the_next_prompt(tmp_path):
    """A prompt whose request was skipped loses nothing: the cursor stays
    where it was, and the next prompt asks for the same window and prints
    the note the skipped one would have."""
    port = _closed_loopback_port()
    digests = tmp_path / "digests"
    digests.mkdir()
    mark = digests / (hashlib.sha256(PROBE_SESSION.encode()).hexdigest() + ".mark")
    mark.write_text("100.500000\n", encoding="ascii")
    _, skipped = _run_lifecycle("UserPromptSubmit", f"http://127.0.0.1:{port}", tmp_path)
    assert (skipped.stdout, mark.read_text(encoding="ascii")) == ("", "100.500000\n")
    daemon = _HookDaemon(port)
    try:
        _, served = _run_lifecycle("UserPromptSubmit", f"http://127.0.0.1:{port}", tmp_path)
    finally:
        daemon.close()
    assert _context(served.stdout) == PROBE_NOTE
    assert [r[2] for r in daemon.requests] == [["100.500000"]]
    assert mark.read_text(encoding="ascii") == "200.250000\n"


@pytest.mark.parametrize("event", ["SessionStart", "MemoryPolicy", "CoordinationStart",
                                   "Stop", "SubagentStop"])
def test_native_other_hooks_are_not_probed(tmp_path, event):
    """The session-start hooks, Stop and SubagentStop keep their request
    exactly as before (#2333): a live daemon sees it and no probe
    connection. The shim may start a local daemon while they run."""
    digests = tmp_path / "digests"
    digests.mkdir()
    (digests / (hashlib.sha256(PROBE_SESSION.encode()).hexdigest() + ".agent")).write_text(
        "0123456789abcdef0123456789abcdef\n", encoding="ascii")
    payload = {"session_id": PROBE_SESSION, "source": "startup", "agent_id": PROBE_SESSION}
    daemon = _HookDaemon()
    try:
        _run_lifecycle(event, daemon.url, tmp_path, payload=payload)
    finally:
        daemon.close()
    assert daemon.requests, f"{event} made no request"
    assert b"" not in daemon.first_lines


def test_native_session_end_without_a_session_is_not_probed(tmp_path):
    """A SessionEnd with no session id makes no request, and no probe."""
    daemon = _HookDaemon()
    try:
        _, result = _run_lifecycle("SessionEnd", daemon.url, tmp_path, payload={})
    finally:
        daemon.close()
    assert (result.stdout, result.stderr, daemon.first_lines) == ("", "", [])


def test_native_probe_is_scoped_to_the_tight_hooks():
    """The probe is called in two places, each just before the request of
    UserPromptSubmit or SessionEnd and with that request's own URL, so the
    proxy decision it reads is the request's; the behavioural tests above
    pin what each event does."""
    lines = [line.strip() for line in LIFECYCLE.read_text(encoding="utf-8").splitlines()]
    calls = [i for i, line in enumerate(lines) if "Test-LoopbackRefused $" in line]
    assert [lines[i] for i in calls] == ["if (Test-LoopbackRefused $promptUri) { exit 0 }",
                                         "if (Test-LoopbackRefused $endUri) { exit 0 }"]
    assert lines[calls[0] + 1].startswith("$response = Invoke-WebRequest -Uri $promptUri ")
    assert lines[calls[1] + 1].startswith("Invoke-RestMethod -Uri $endUri -Method Post ")
