"""Board and channel test helpers that live test files share.

They were defined in test files of the frozen Python package
(``test_coordination_adapter.py``, ``test_coordination_dispatch_isolation.py``,
``test_coordination_recovery.py``, ``test_coordination_roster_hygiene.py``,
``test_channel.py``, ``test_codex_doorbell.py``) and imported from there; those
files were deleted with the other frozen test files, so the helpers moved here
unchanged. Package imports stay inside the functions that need them.
"""
from __future__ import annotations

import asyncio
import json
import sys
from contextlib import asynccontextmanager
from types import SimpleNamespace

import anyio
import httpx
import pytest
from mcp import types
from mcp.server import Server
from mcp.shared.message import SessionMessage

# --- A fake daemon and an adapter on it (from test_coordination_adapter.py) ---


class FakeDaemon:
    def __init__(self):
        self.calls = []
        self.pages = []
        self.hook = None

    async def __call__(self, request):
        action = request.url.path.rsplit("/", 1)[-1]
        body = json.loads(request.content)
        self.calls.append((action, body, dict(request.headers)))
        if self.hook:
            response = self.hook(action, body)
            if response is not None:
                return response
        result = {"register": {"agent_id": "agent-a", "credential": "fixture-key"},
                  "attach": {"generation": 3, "lease_until": "later"},
                  "heartbeat": {"generation": 3, "lease_until": "later"},
                  "detach": {}, "attempt": {}}.get(action)
        if action == "receive":
            result = self.pages.pop(0) if self.pages else {"messages": [], "after": None}
        return httpx.Response(200, json=result)

    def actions(self):
        return [call[0] for call in self.calls]


def adapter(daemon, **kwargs):
    from pseudolife_memory.coordination_adapter import CoordinationAdapter
    client = httpx.AsyncClient(transport=httpx.MockTransport(daemon))
    return client, CoordinationAdapter("http://127.0.0.1:8099", "fixture-bearer",
                                       client=client, **kwargs)


def _preview(*ids):
    return [{"message_id": message_id, "sender_agent_id": "f" * 32, "sender_label": "peer",
             "created_at": 1789900000.0 + index, "excerpt": "note"}
            for index, message_id in enumerate(ids)]


def _mailbox_daemon(answers):
    """A daemon whose attach and heartbeat answers come from ``answers``:
    ``(count, preview, wake)`` per call. A callable ``wake`` is built when
    it is served, so a ``ring_at`` offset counts from that heartbeat, not
    from test setup (a slow Windows runner, 2026-10-03, spent the whole
    0.6 s offset before the first heartbeat)."""
    daemon = FakeDaemon()
    answers = iter(answers)

    def hook(action, body):
        if action not in {"attach", "heartbeat"}:
            return None
        count, preview, wake = next(answers)
        if callable(wake):
            wake = wake()
        return httpx.Response(200, json={"generation": 3, "lease_until": "later",
                                         "pending_count": count, "pending_preview": preview,
                                         "wake": wake})
    daemon.hook = hook
    return daemon


def _fail_first_ring_write(coordination):
    """Make the first ``.ring`` write fail, as a Windows sharing violation
    does while a waiter holds the marker open."""
    write = coordination._write_private
    failed = []

    def flaky(path, body):
        if path.suffix == ".ring" and not failed:
            failed.append(path)
            return False
        return write(path, body)
    coordination._write_private = flaky
    return failed


# --- A served daemon with the board on (from test_coordination_dispatch_isolation.py) ---

PRINCIPAL = "agent-user"


@pytest.fixture
def coordinating(pg_service):
    """A served daemon: memory calls initialized the service before any
    mailbox call (``pg_service`` ran ``_ensure_init``), which is what lets
    ``send`` skip the service lock too."""
    from pseudolife_memory.coordination import dispatch
    pg_service.config.coordination.enabled = True
    pg_service.config.coordination.allowed_principals = [PRINCIPAL]
    assert pg_service.coordination_tier_ready()
    # Opens the dedicated mailbox connection so the timed calls measure only
    # lock waiting.
    dispatch(pg_service, "context", {}, headers={}, principal=PRINCIPAL)
    return pg_service


# --- The recovery CLI (from test_coordination_recovery.py) ---


def settings(tmp_path, enabled=False):
    path = tmp_path / "config.yaml"
    path.write_text(f"coordination:\n  enabled: {str(enabled).lower()}\n  allowed_principals: [alice]\n")
    return path


def invoke(monkeypatch, pg_url, config, action, *options):
    from pseudolife_memory.coordination_recovery import main
    monkeypatch.setenv("PSEUDOLIFE_MCP_DATABASE_URL", pg_url)
    return main([action, "--config", str(config), "--confirm-daemon-stopped", *options])


# --- Roster helpers (from test_coordination_roster_hygiene.py) ---


async def _wait_for(condition, timeout=2.0):
    deadline = asyncio.get_running_loop().time() + timeout
    while not condition():
        if asyncio.get_running_loop().time() > deadline:
            raise TimeoutError("fixture condition never held")
        await asyncio.sleep(0.005)


def _heartbeats(daemon):
    return [body for action, body, _ in daemon.calls if action == "heartbeat"]


def _proxy_fixture(monkeypatch, seen):
    from mcp import types
    from mcp.client import session, streamable_http
    from mcp.server import Server, stdio

    @asynccontextmanager
    async def http_client(**kwargs):
        seen.setdefault("headers", []).append(dict(kwargs.get("headers") or {}))
        yield object()

    @asynccontextmanager
    async def transport(*args, **kwargs):
        yield object(), object()

    class Remote:
        def __init__(self, *args): self._tool_output_schemas = {}
        async def __aenter__(self): return self
        async def __aexit__(self, *args): pass
        async def initialize(self): return SimpleNamespace(instructions="fixture")
        async def call_tool(self, name, arguments):
            seen["calls"].append(name)
            return types.CallToolResult(content=[], is_error=False)

    monkeypatch.setattr(streamable_http, "create_mcp_http_client", http_client)
    monkeypatch.setattr(streamable_http, "streamable_http_client", transport)
    monkeypatch.setattr(session, "ClientSession", Remote)
    monkeypatch.setattr(stdio, "stdio_server", transport)
    return Server, types


# --- The MCP channel on in-memory streams (from test_channel.py) ---


def request(method, request_id=1, params=None):
    return SessionMessage(types.JSONRPCRequest(
        jsonrpc="2.0", id=request_id, method=method, params=params))


def initialized():
    return SessionMessage(types.JSONRPCNotification(
        jsonrpc="2.0", method="notifications/initialized"))


@asynccontextmanager
async def channel_wire(inbox, server=None):
    from pseudolife_memory.channel import serve_channel

    incoming, read = anyio.create_memory_object_stream(8)
    write, outgoing = anyio.create_memory_object_stream(8)
    task = asyncio.create_task(serve_channel(
        server or Server("fixture"), read, write, inbox))
    try:
        yield incoming, outgoing
    finally:
        await incoming.aclose()
        await asyncio.wait_for(task, 2)
        await outgoing.aclose()


async def handshake(incoming, outgoing, version="2025-11-25"):
    await incoming.send(request("initialize", params={
        "protocolVersion": version, "capabilities": {},
        "clientInfo": {"name": "fixture", "version": "1"}}))
    return (await outgoing.receive()).message.model_dump(by_alias=True)


# --- A stub codex CLI for the doorbell (from test_codex_doorbell.py) ---

THREAD = "aaaaaaaa-1111-4111-8111-111111111111"
STUB = """import json, os, sys, time
with open({log!r}, "a", encoding="utf-8") as handle:
    handle.write(json.dumps({{"argv": sys.argv[1:], "env": {{
        key: value for key, value in os.environ.items()
        if key.startswith("PSEUDOLIFE_") or key == "CODEX_HOME"}}}}) + "\\n")
end = time.monotonic() + {sleep}
while time.monotonic() < end:           # a tick every 0.1 s shows it is alive
    with open({log!r} + ".ticks", "a", encoding="utf-8") as handle:
        handle.write(".")
    time.sleep(0.1)
with open({log!r} + ".done", "a", encoding="utf-8") as handle:
    handle.write("done\\n")
sys.exit({code})
"""


def _stub(tmp_path, *, code=0, sleep=0.0):
    log = tmp_path / "codex-calls.log"
    script = tmp_path / "fake_codex.py"
    script.write_text(STUB.format(log=str(log), sleep=sleep, code=code), encoding="utf-8")
    return [sys.executable, str(script)], log


def _calls(log):
    if not log.exists():
        return []
    return [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()]


async def _settle(bell):
    await asyncio.gather(*list(bell._tasks))
