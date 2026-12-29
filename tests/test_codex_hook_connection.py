"""Which connection every plugin hook uses inside Codex.

Codex gives its hooks its own environment, and `connect`, `update` and the
installers save the connection for them: an address with the token file for it,
written as a whole. While both can be read, that saved pair counts before every
variable the hooks inherit. In every other case the hooks send nothing when an
inherited address disagrees with the saved one, or when an inherited token file
has no address beside it.

The same table runs through every script that can send a login in Codex. The
unit test `cli::connect::pairs_tests` of the native client uses the same rule.
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import shutil
from threading import Thread

import pytest

from tests.hook_helpers import (ROOT, bash_run, connection_payload, isolated_env, pwsh_run,
                                write_connection, write_token_file)
from tests.native_client_stub import real_binary
from tests.test_stop_wake_hook import SESSION, _agent, _digest

HOOKS = ["session-start.sh", "coordination-start.sh", "session-end.sh", "stop-wake.sh",
         "lifecycle.ps1", "user-prompt-submit.sh by client", "lifecycle.ps1 by client"]
URL, FILE, TOKEN = ("PSEUDOLIFE_MCP_DAEMON_URL", "PSEUDOLIFE_MCP_TOKEN_FILE",
                    "PSEUDOLIFE_MCP_TOKEN")
# What Codex inherits: the address of the saved bank or of the other one, a
# token file of the other one, and a token.
INHERITED = {
    "nothing": {},
    "the other address": {URL: "other"},
    "the saved address": {URL: "saved"},
    "a file": {FILE: "other"},
    "the other pair": {URL: "other", FILE: "other"},
    "the saved address and a file": {URL: "saved", FILE: "other"},
    "a token": {TOKEN: "t-inherited"},
    "the other address and a token": {URL: "other", TOKEN: "t-inherited"},
}
# The token file of the saved connection: `None` when nothing may be sent.
READABLE = ["a private file", "a file in its bank's folder"]
UNREADABLE = ["a file that is gone", "a file for the other bank"]


def expected(saved, inherited):
    if saved in READABLE:
        return "Bearer t-saved"
    if saved == "no login":
        return None
    # The inherited pair for the saved address, and nothing else.
    return "Bearer t-other" if inherited == "the saved address and a file" else "nothing is sent"


@pytest.fixture
def banks():
    seen = {}
    servers = {}
    senders = []

    def bank(name):
        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def answer(self):
                self.rfile.read(int(self.headers.get("Content-Length") or 0))
                seen[name].append(self.headers.get("Authorization"))
                senders.append(self.headers.get("User-Agent"))
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"allow\n")

            do_GET = do_POST = answer

        seen[name] = []
        servers[name] = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        Thread(target=servers[name].serve_forever, daemon=True).start()
        return f"http://127.0.0.1:{servers[name].server_port}"

    yield {name: bank(name) for name in ("saved", "other")}, seen, senders
    for server in servers.values():
        server.shutdown()
        server.server_close()


def token_file(home, saved, urls):
    if saved == "no login":
        return ""
    folder = home / "logins"
    if saved in ("a file in its bank's folder", "a file for the other bank"):
        folder = home / "banks" / ("0123456789" * 2)
        address = urls["saved" if saved in READABLE else "other"]
        write_token_file(folder / "pseudolife-bank-address", address + "\n")
    path = folder / "codex.token"
    if saved != "a file that is gone":
        write_token_file(path, "t-saved")
    return path


def run(hook, env, tmp_path):
    payload = json.dumps({"session_id": SESSION, "source": "startup",
                          "hook_event_name": "Stop", "stop_hook_active": False})
    event = "SessionStart"
    if hook.endswith(" by client"):   # the client does the prompt hook's work
        client = real_binary()
        if client is None:
            pytest.skip("set PSEUDOLIFE_NATIVE_TEST_BINARY to a built native client")
        env["PSEUDOLIFE_SHIM_LAUNCHER"] = str(client)
        hook, event = hook.removesuffix(" by client"), "UserPromptSubmit"
    if hook == "lifecycle.ps1":
        command = f"& '{(ROOT / 'plugin/hooks' / hook).as_posix()}' -Event {event}"
        return pwsh_run("-Command", command, input=payload, env=env)
    if hook == "stop-wake.sh":
        _digest(tmp_path, 3, "", ring=False)
        _agent(tmp_path)
    return bash_run(ROOT / "plugin/hooks" / hook, input=payload, env=env)


def plain(name):
    """A test id that `rust/ci/stress.py` can select."""
    return name.replace(" ", "-").replace("'", "")


@pytest.mark.parametrize("saved", [*READABLE, *UNREADABLE, "no login"], ids=plain)
@pytest.mark.parametrize("hook", HOOKS, ids=plain)
def test_the_saved_connection_counts_while_it_can_be_read(tmp_path, banks, hook, saved):
    if os.name == "nt" and ".sh" in hook:
        pytest.skip("Codex runs lifecycle.ps1 on Windows, and Git Bash refuses these files")
    urls, seen, senders = banks
    home = tmp_path / "home"
    connection = home / "pseudolife" / "connection.json"
    path = token_file(home, saved, urls)
    # Without this folder the prompt hook's script asks no client.
    (tmp_path / "digests").mkdir(mode=0o700)
    write_connection(connection, connection_payload(
        urls["saved"], path.as_posix() if path else ""))
    other = home / "other.token"
    write_token_file(other, "t-other")
    for name, inherited in INHERITED.items():
        env = isolated_env(home)
        for key in list(env):
            if key.startswith(("CLAUDE", "PSEUDOLIFE_")):
                del env[key]
        env.update({"PSEUDOLIFE_CODEX_HOOK": "1", "HOME": str(home),
                    "PSEUDOLIFE_DIGEST_DIR": str(tmp_path / "digests"),
                    "PSEUDOLIFE_SHIM_LAUNCHER": str(home / "none")})
        env.update({key: urls[value] if key == URL else str(other) if key == FILE else value
                    for key, value in inherited.items()})
        for requests in seen.values():
            requests.clear()
        run(hook, env, tmp_path)
        want = expected(saved, name)
        got = seen["saved"][0] if seen["saved"] else "nothing is sent"
        assert got == want, (hook, saved, name)
        assert set(seen["saved"]) <= {want}, (hook, saved, name)
        assert seen["other"] == [], (hook, saved, name)
    # The client names itself so; curl and PowerShell do not. A connection that
    # cannot be used whole is the script's to weigh.
    by_client = {sender.startswith("Python-urllib/") for sender in senders}
    assert by_client == {hook.endswith(" by client") and saved not in UNREADABLE}


@pytest.mark.skipif(os.name == "nt", reason="Codex runs lifecycle.ps1 on Windows, which "
                    "reads the file once")
@pytest.mark.parametrize("hook", [hook for hook in HOOKS if hook.endswith(".sh")])
def test_the_saved_connection_is_read_once(tmp_path, banks, hook):
    urls, seen, _ = banks
    home = tmp_path / "home"
    connection = home / "pseudolife" / "connection.json"
    files = {name: home / f"{name}.token" for name in urls}
    for name, path in files.items():
        write_token_file(path, f"t-{name}")
    write_connection(connection, connection_payload(urls["saved"], files["saved"].as_posix()))
    later = tmp_path / "later.json"
    write_connection(later, connection_payload(urls["other"], files["other"].as_posix()))
    # Another whole connection is put there after the first read.
    tools = tmp_path / "tools"
    tools.mkdir()
    sed = shutil.which("sed")
    (tools / "sed").write_text(
        f'#!/bin/bash\n"{sed}" "$@"; ec=$?\n'
        f'case "$*" in *daemon_url*) mv -f "{later}" "{connection}" 2>/dev/null ;; esac\n'
        "exit $ec\n")
    (tools / "sed").chmod(0o755)
    env = isolated_env(home)
    for key in list(env):
        if key.startswith(("CLAUDE", "PSEUDOLIFE_")):
            del env[key]
    env.update({"PSEUDOLIFE_CODEX_HOOK": "1", "HOME": str(home), URL: urls["other"],
                "PSEUDOLIFE_DIGEST_DIR": str(tmp_path / "digests"),
                "PSEUDOLIFE_SHIM_LAUNCHER": str(home / "none"),
                "PATH": f"{tools}{os.pathsep}{env['PATH']}"})
    run(hook, env, tmp_path)
    assert not later.exists(), "the connection was not replaced during the run"
    assert seen["saved"] and set(seen["saved"]) == {"Bearer t-saved"}, hook
    assert seen["other"] == [], hook
