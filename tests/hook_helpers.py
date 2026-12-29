"""Run the plugin's hook scripts in disposable homes: shared helpers.

The plugin hooks (plugin/hooks/*.sh, lifecycle.ps1) survive the Python
client, so the tests that drive them take their runners from here rather than
from an installer test module. Nothing here imports the frozen package.
"""
from __future__ import annotations

import base64
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from threading import Thread

import pytest

from rust.harness_support.private_fixture import write_owner_only

ROOT = Path(__file__).resolve().parents[1]

# A hang guard for every hook process these tests run, not a timing
# contract: on a loaded windows-latest runner process creation under Git
# Bash costs seconds per spawn (run 35603265565, 2026-09-21, measured 19 s
# wall-clock for session-end.sh, which spawns about seven processes around a
# two-second curl), and the previous 30 s guard was hit.
HOOK_PROCESS_TIMEOUT = 180

# The client that the prompt hooks find in ``isolated_env``; None installs none,
# so that the scripts do the work and no client of this machine is started.
PROMPT_CLIENT = None


@pytest.fixture(params=["script", "client"][:1 if sys.platform == "darwin" else 2])
def prompt_program(request, monkeypatch):
    """Each test runs twice: the prompt hook's work done by the script's own
    copy, and by the built client that the script starts. On macOS only the
    script, for its bash 3.2: the client's answers do not come from bash, and
    ``test_plugin_prompt_hooks.py`` starts it there."""
    if request.param == "client":
        from tests.native_client_stub import real_binary
        binary = real_binary()
        if binary is None:
            pytest.skip("set PSEUDOLIFE_NATIVE_TEST_BINARY to a built native client")
        monkeypatch.setattr(sys.modules[__name__], "PROMPT_CLIENT", binary)
    return request.param


def connection_payload(url, token_file):
    """The client's connection record, as the native client writes it."""
    def encode(value):
        return base64.b64encode(str(value).encode()).decode()

    return {"version": 1, "daemon_url": encode(url), "token_file": encode(token_file)}


def write_token_file(path, token: str) -> None:
    """An owner-only token file, as the client's credential writer leaves it."""
    write_owner_only(Path(path), token.encode("utf-8"))


def write_connection(path, payload) -> None:
    write_owner_only(Path(path), (json.dumps(payload, indent=2) + "\n").encode("utf-8"))


def isolated_env(codex_home):
    env = {key: value for key, value in os.environ.items()
           if key not in ("PSEUDOLIFE_MCP_TOKEN_FILE", "PSEUDOLIFE_MCP_TOKEN",
                           "PSEUDOLIFE_MCP_DAEMON_URL", "PSEUDOLIFE_CODEX_HOOK",
                           "PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT", "CODEX_HOME")}
    env["CODEX_HOME"] = Path(codex_home).as_posix()
    env["PSEUDOLIFE_SHIM_LAUNCHER"] = str(PROMPT_CLIENT or Path(codex_home) / "no-client")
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


def recording_daemon():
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


def hook_env(tmp_path, port):
    env = isolated_env(tmp_path / "codex-home")
    env.update({"PSEUDOLIFE_MCP_DAEMON_URL": f"http://127.0.0.1:{port}",
                "PSEUDOLIFE_MCP_TOKEN": "fixture-token"})
    return env
