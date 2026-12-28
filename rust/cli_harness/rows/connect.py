"""CLI-CONNECT: ``pseudolife-mcp connect`` for the JSON-file clients.

Canonical argv (the producers: ``ops/install-native.sh`` / ``ops/install-native.ps1``'s
client-only connect block, ``docs/guide/remote-bank.md``, ``move_cli``):
``connect <url> [--token-file P] [--read-token] [--client NAMES] [--dry-run]
[--yes] [--json]``, the URL first, each option at most once with its value
as the next argument. Pairing (``--code`` / ``--read-code``), a Codex
``config.toml``, the Windows variables, the unattended-update
schedules and the terminal prompts are native, covered by the Rust tests
(``rust/shim/tests/cli_connect_contract.rs``, ``cli_connect_pairing.rs``,
``src/cli/connect/native_tests.rs``, ``src/cli/update/unattended/reschedule.rs``)
and the pseudo-terminal cases in ``test_pair_terminal.py``. Native
``connect`` re-creates a schedule the oracle only reports, so no case here
installs one. This row compares answered cases only, and refuses to run on
a Windows host whose User- or Machine-scope environment sets
``PSEUDOLIFE_MCP_DAEMON_URL`` or that has an unattended-update scheduled
task: the native arm's ``--yes`` cases would re-point or re-create a real
one.

Contract per arm: exit code, both streams byte-exact, every file under the
home (written configs, backups, created token files), and the requests the
stand-in daemon received: connect's own requests (attributed by the client
process holding each connection: the arm's process, or its interpreter child
when the oracle's ``python.exe`` is a venv launcher) in order, each with method, target, every
header field by name (repeats flagged) and the body, and of its handshake
child, whose transport is the shim's own
row, the ``Authorization`` values its MCP posts carried. The fixture
credentials are generated per process and replaced by placeholders in
each arm's observation (``redact_credentials``). Named rules:
``connect-backup-stamp`` (the UTC stamp in a backup's name, validated
against the arm's own clock window), ``connect-restart-pid`` (the pid of
the process a case starts inside the runtimes root) and
``shim-handshake-cache-name`` (the cache file's per-port name). The
handshake shim's cache content is compared byte for byte.

Safety: every client-locating variable is set to the disposable home or
removed (HOME, USERPROFILE, APPDATA, LOCALAPPDATA by the harness; CODEX_HOME,
XDG_*, CLAUDE_CONFIG_DIR, the shim layout overrides, HOMEDRIVE/HOMEPATH
here), the arm's cwd is inside the home, the daemon is a fixture, and every
case's ``after`` hook fails the run if this user's real client
configuration (or a backup or temporary file beside it, or a token file in
the real ``~/.pseudolife-mcp``) changed, or if a path the arm reported lies
outside its home.

A daemon "on another machine" uses ``127.1`` on Linux and ``localhost.``
on Windows: both spellings retain strict non-loopback classification. Linux's
numeric form avoids DNS; Windows resolves localhost. but rejects 127.1.
"""

from __future__ import annotations

import base64
import functools
import hashlib
import datetime
import json
import os
import re
import secrets
import shutil
import socket
import subprocess
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import psutil  # attributes each request to connect or to its handshake child

from .. import credential_files, normalize
from ..core import WINDOWS, Case, _inside
from . import _handshake_cache  # noqa: F401 (registers shim-handshake-cache-name)

# Fixture credentials, generated per harness process so that neither the
# source nor a golden ever holds one. Each observation replaces exactly
# these values by their placeholders before it is compared or recorded
# (redact_credentials); any other credential stays as sent.
GOOD = "good-" + secrets.token_hex(16)
OTHER = "other-" + secrets.token_hex(16)
CREDENTIALS = {GOOD: "<credential:good>", OTHER: "<credential:other>"}
SERVER = "pseudolife-memory"
DESKTOP = "pseudolife-desktop"
URL_KEY = "PSEUDOLIFE_MCP_DAEMON_URL"
FILE_KEY = "PSEUDOLIFE_MCP_TOKEN_FILE"
TOKEN_KEY = "PSEUDOLIFE_MCP_TOKEN"
NO_SPAWN = "PSEUDOLIFE_MCP_NO_SPAWN"
OLD_URL = "http://100.64.0.1:8765"
# The person's word that the bank of OLD_URL is at the new address now.
MOVED = ["--leaving", OLD_URL]
# An old address that connect may ask: nothing listens there.
GONE_URL = "http://127.0.0.1:9"
SEP = os.sep

TOOLS = [
    {"name": "memory_search", "description": "Search memory.",
     "inputSchema": {"type": "object", "properties": {"query": {"type": "string"}}},
     "annotations": {"readOnlyHint": True}},
    {"name": "memory_store", "description": "Store a memory.",
     "inputSchema": {"type": "object", "properties": {"content": {"type": "string"}}},
     "annotations": {"readOnlyHint": False}},
    {"name": "memory_stats", "description": "Bank statistics.",
     "inputSchema": {"type": "object", "properties": {}},
     "annotations": {"readOnlyHint": True}},
]


# ── the stand-in daemon ────────────────────────────────────────────────────

class Daemon:
    """``/health``, the bearer-checked ``/api/episodes`` probe, the board
    check-in, streamable-HTTP ``/mcp`` (JSON answers) and the episode posts,
    on 127.0.0.1 and ::1 at one port."""

    def __init__(self, port: int, *, url: str, auth=True, accept=(GOOD,), board="on",
                 health=None, health_after_board=None, tools=None,
                 instructions="Fixture daemon instructions.", health_status=200,
                 health_redirect=False, board_body=None):
        self.url = url
        self.health_status = health_status
        self.health_redirect = health_redirect
        self.board_body = board_body
        self.health = health if health is not None else {
            "status": "ok", "auth": auth, "version": "0.0.0-fixture"}
        self.auth = auth
        self.accept = set(accept)
        self.board = board
        self.health_after_board = health_after_board
        self.tools = TOOLS if tools is None else tools
        self.instructions = instructions
        self.board_seen = False
        self.port = port
        self.arm_pid: int | None = None
        # Whether the arm's executable runs its interpreter as a child
        # (``_redirects``), which then holds connect's own sockets.
        self.arm_redirects = False
        self.arm_error: Exception | None = None
        self._seen: list[tuple[int | None, int | None, dict]] = []
        self._lock = threading.Lock()
        daemon = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def _token(self) -> str:
                return (self.headers.get("Authorization") or "").removeprefix("Bearer ")

            def _allowed(self) -> bool:
                return not daemon.auth or self._token() in daemon.accept

            def _record(self, body: bytes = b"") -> None:
                """The request as it arrived, in the harness's wire shape:
                every header field as received (values as http.server
                decodes them, Latin-1) and the body. The comparison
                (``normalize.wire``) takes the fields by name."""
                owner = daemon._owner(self.client_address[1])
                entry = {"method": self.command, "target": self.path,
                         "headers": [[name, value] for name, value in self.headers.items()],
                         "body": body.decode("utf-8", "backslashreplace")}
                with daemon._lock:
                    daemon._seen.append((owner, _parent(owner), entry))

            def _send(self, status, body=b"", headers=()):
                self.send_response(status)
                for name, value in headers:
                    self.send_header(name, value)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                if body:
                    self.wfile.write(body)

            def _json(self, status, value, headers=()):
                self._send(status, json.dumps(value).encode(),
                           (("Content-Type", "application/json"), *headers))

            def do_GET(self):
                self._record()
                if self.path == "/health" and daemon.health_redirect:
                    self._send(302, b"", (("Location", "/health/live"),))
                elif self.path in ("/health", "/health/live"):
                    health = daemon.health
                    if daemon.health_after_board is not None and daemon.board_seen:
                        health = daemon.health_after_board
                    self._json(daemon.health_status, health)
                elif self.path.startswith(("/api/episodes", "/api/facts")):
                    if self._allowed():
                        self._json(200, {"episodes": [], "entries": []})
                    else:
                        self._json(401, {"error": "unauthorized"})
                elif self.path.startswith("/api/hook/coordination-start"):
                    daemon.board_seen = True
                    body = daemon.board_body
                    if body is None:
                        body = b"check-in" if daemon.board == "on" else b""
                    headers = (("X-PL-Board", daemon.board),) if daemon.board is not None else ()
                    self._send(200, body, headers)
                elif self.path.startswith("/mcp"):
                    self._send(405, b"", (("Allow", "POST, DELETE"),))
                else:
                    self._json(404, {"error": "not_found"})

            def do_DELETE(self):
                self._record()
                self._send(200 if self.path.startswith("/mcp") else 404)

            def do_POST(self):
                body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                self._record(body)
                if self.path.startswith("/api/episode"):
                    self._json(200, {"ok": True})
                    return
                if not self.path.startswith("/mcp"):
                    self._json(404, {"error": "not_found"})
                    return
                if not self._allowed():
                    self._json(401, {"error": "unauthorized"})
                    return
                try:
                    message = json.loads(body)
                except ValueError:
                    self._json(400, {"error": "bad json"})
                    return
                if not isinstance(message, dict) or "id" not in message:
                    self._send(202)
                    return
                ident, method = message["id"], message.get("method")
                if method == "initialize":
                    params = message.get("params") or {}
                    result = {"protocolVersion": params.get("protocolVersion", "2025-06-18"),
                              "capabilities": {"tools": {"listChanged": False}},
                              "serverInfo": {"name": "pseudolife-memory",
                                             "version": "0.0.0-fixture"}}
                    if daemon.instructions is not None:
                        result["instructions"] = daemon.instructions
                    self._json(200, {"jsonrpc": "2.0", "id": ident, "result": result},
                               (("Mcp-Session-Id", "fixture-session"),))
                elif method == "tools/list":
                    self._json(200, {"jsonrpc": "2.0", "id": ident,
                                     "result": {"tools": daemon.tools}})
                elif method == "ping":
                    self._json(200, {"jsonrpc": "2.0", "id": ident, "result": {}})
                else:
                    self._json(200, {"jsonrpc": "2.0", "id": ident,
                                     "error": {"code": -32601, "message": "Method not found"}})

        class V4Server(ThreadingHTTPServer):
            def handle_error(self, request, client_address):
                pass  # a client closing a kept-alive connection is not a finding

        class V6Server(V4Server):
            address_family = socket.AF_INET6

        self.servers = [V4Server(("127.0.0.1", port), Handler)]
        try:
            self.servers.append(V6Server(("::1", port), Handler))
        except OSError:
            pass
        self.threads = []
        for server in self.servers:
            server.daemon_threads = True
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            self.threads.append(thread)

    def _owner(self, client_port: int) -> int | None:
        """The pid that holds the client end of this connection (looked up
        per request: an ephemeral port may later belong to another process)."""
        for conn in psutil.net_connections(kind="tcp"):
            if (conn.laddr and conn.laddr.port == client_port and conn.raddr
                    and conn.raddr.port == self.port):
                return conn.pid
        return None

    def requests(self) -> list:
        """Connect's own requests in order, each with method, target, every
        header field and the body (the harness's wire projection compares
        every field, by name). Of the handshake child (the shim, whose
        transport is its own row) only the ``Authorization`` values its MCP
        posts carried, as one summary entry whose headers are already
        projected. Credentials are tokenized later, per arm, by
        redact_credentials."""
        if self.arm_error is not None:
            # Attribution would silently fall back to the launcher's pid,
            # and connect's own requests would read as the candidate's extra.
            raise RuntimeError("connect row: could not tell whether the arm's python "
                               "runs in a child process") from self.arm_error
        with self._lock:
            seen = list(self._seen)

        def mcp(entry: dict) -> bool:
            return entry["target"].startswith("/mcp")

        def authorization(entry: dict) -> str:
            values = [v for k, v in entry["headers"] if k.lower() == "authorization"]
            return "|".join(values) if values else "none"

        def connect(owner: int | None, parent: int | None) -> bool:
            # Through a launcher, connect is the launcher's interpreter
            # child; the handshake child is then a grandchild.
            return owner == self.arm_pid or (self.arm_redirects and parent == self.arm_pid)

        # Connect never calls /mcp (connect_cli.py, codex_connection.py), so
        # an unattributed /mcp request is the handshake child's: on Linux
        # psutil can miss the child's short-lived sockets. A /mcp request
        # traced to connect's own pid stays in `own` and fails the comparison.
        own = [entry for owner, parent, entry in seen
               if connect(owner, parent) or (owner is None and not mcp(entry))]
        child = sorted({authorization(entry) for owner, parent, entry in seen
                        if not connect(owner, parent) and mcp(entry) and entry["method"] == "POST"})
        return own + [{"method": "handshake-credentials", "target": "/mcp",
                       "headers": {"authorization": ",".join(child)}, "body": ""}]

    def close(self) -> None:
        for server in self.servers:
            server.shutdown()
            server.server_close()
        for thread in self.threads:
            thread.join(timeout=5)


def _parent(pid: int | None) -> int | None:
    """``pid``'s parent, read while it still holds the request's socket."""
    if pid is None:
        return None
    try:
        return psutil.Process(pid).ppid()
    except psutil.Error:
        return None


@functools.cache
def _redirects(executable: str) -> bool:
    """Whether ``executable`` runs Python in a child process instead of its
    own: a Windows venv's ``python.exe`` is a launcher that starts the base
    interpreter as its child (the self-hosted lane runs the oracle from a
    venv, hosted CI from setup-python's interpreter). Measured, not guessed
    from the path: a venv made with ``--symlinks`` runs in place."""
    probe = subprocess.Popen([executable, "-I", "-c", "import os; print(os.getpid())"],
                             stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True,
                             creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    try:
        # Inside core.run_arm's 10 s join of the `during` hook that runs this.
        out, _ = probe.communicate(timeout=8)
    except subprocess.TimeoutExpired:
        probe.kill()
        probe.communicate()
        raise RuntimeError(f"connect row: {executable} did not report its pid within 8 s") from None
    try:
        reported = int(out.split()[0])
    except (IndexError, ValueError):
        reported = None
    if probe.returncode != 0 or reported is None:
        raise RuntimeError(f"connect row: {executable} exited {probe.returncode} "
                           f"without reporting its pid: {out[:200]!r}")
    return reported != probe.pid


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def _target(remote: bool = False) -> tuple[int, str]:
    port = _free_port()
    remote_host = "localhost." if WINDOWS else "127.1"
    return port, (f"http://{remote_host}:{port}" if remote else f"http://127.0.0.1:{port}")


def _fixture(port: int, url: str, **options):
    return lambda: Daemon(port, url=url, **options)


# ── seeds ───────────────────────────────────────────────────────────────────

def token_file(home: Path, name: str = "claude-code.token", token: str = GOOD) -> Path:
    path = home / ".pseudolife-mcp" / name
    credential_files.write_token_file(path, token)
    return path


def write_json(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes((json.dumps(data, indent=2, ensure_ascii=False) + "\n").encode("utf-8"))


def launcher(home: Path) -> Path:
    if WINDOWS:
        return home / "AppData" / "Local" / "pseudolife-mcp" / "bin" / "pseudolife-mcp.exe"
    return home / ".local" / "share" / "pseudolife-mcp" / "bin" / "pseudolife-mcp"


def make_launcher(home: Path) -> Path:
    path = launcher(home)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"launcher stand-in")
    return path


def runtimes_root(home: Path) -> Path:
    return launcher(home).parent.parent / "runtimes"


def desktop_config(home: Path, msix: str | None = None) -> Path:
    if not WINDOWS:
        return home / ".config" / "Claude" / "claude_desktop_config.json"
    if msix:
        return (home / "AppData" / "Local" / "Packages" / msix / "LocalCache" / "Roaming"
                / "Claude" / "claude_desktop_config.json")
    return home / "AppData" / "Roaming" / "Claude" / "claude_desktop_config.json"


def entry(command, env=None, **extra) -> dict:
    data = {"type": "stdio", "command": str(command), "args": []}
    data.update(extra)
    if env is not None:
        data["env"] = env
    return data


# Binary64 values whose shortest repr is an exact decimal tie: CPython keeps
# the even digit, Rust's shortest formatting may not (the ties in
# rust/shared/testdata/cli_audit_float_repr.tsv, then 2**49 + 0.25).
FLOAT_TIES = (float.fromhex("0x1.526daef896bc8p+46"),   # 93026504287663.12
              float.fromhex("0x1.c6bf526340002p+49"),   # 1000000000000000.2
              float.fromhex("-0x1.8130f222a4572p+49"),  # -847044394961070.2
              2.0 ** 49 + 0.25)                         # 562949953421312.2


def claude_json(home: Path, server: dict | None = None, **extra) -> Path:
    """``~/.claude.json`` as Claude Code keeps it: unrelated state around
    the user-scope ``mcpServers`` entry."""
    data = {"numStartups": 42, "theme": "dark", "tipsHistory": {"memory": 3},
            "lastCost": 1.25, "userName": "Zoë 雪"}
    if server is not None:
        data["mcpServers"] = {SERVER: server, "other-server": {"command": "node", "args": ["x.js"]}}
    data.update(extra)
    path = home / ".claude.json"
    write_json(path, data)
    return path


def claude_env(home: Path, *, url: str = OLD_URL, token: Path | None = None, **extra) -> dict:
    env = {"PSEUDOLIFE_WRITER_ID": "claude-code", URL_KEY: url}
    if token is not None:
        env[FILE_KEY] = str(token)
    env.update(extra)
    return env


def settings_json(home: Path, env: dict | None, base: Path | None = None, **extra) -> Path:
    data = {"enabledPlugins": {"pseudolife-memory@pseudolife-mcp": True}}
    if env is not None:
        data["env"] = env
    data.update(extra)
    path = (base or home / ".claude") / "settings.json"
    write_json(path, data)
    return path


# ── named rules ─────────────────────────────────────────────────────────────

_STAMP = re.compile(rb"\.bak-pseudolife-(\d{8}-\d{6}-\d{6})")


def _stamp_in_window(stamp: bytes, window: list[float]) -> bool:
    moment = datetime.datetime.strptime(stamp.decode(), "%Y%m%d-%H%M%S-%f")
    seconds = moment.replace(tzinfo=datetime.timezone.utc).timestamp()
    return window[0] - 1 <= seconds <= window[1] + 1


@normalize.rule("connect-backup-stamp")
def backup_stamp(obs: dict) -> None:
    """The UTC stamp in ``<file>.bak-pseudolife-<stamp>``, only where it
    names a moment inside the arm's own run. In file names (and the
    ``modes`` and ACL records keyed by them) two names that normalize alike
    stay distinct (`` <normalized-collision>``), so an extra backup shows.
    In the streams a stamp is replaced only when this arm's snapshot holds a
    backup with that exact stamp, so a reported backup must exist."""
    window = obs["window"]

    def swap(match: re.Match) -> bytes:
        if _stamp_in_window(match.group(1), window):
            return b".bak-pseudolife-<stamp>"
        return match.group(0)

    on_disk = {match.group(1) for rel in obs["files"]
               for match in _STAMP.finditer(rel.encode())}

    def reported(match: re.Match) -> bytes:
        return swap(match) if match.group(1) in on_disk else match.group(0)

    for field in ("stdout", "stderr"):
        normalize._put(obs, field, _STAMP.sub(reported, normalize._get(obs, field)))
    names: dict[str, str] = {}
    files = {}
    for rel, value in obs["files"].items():
        new_rel = _STAMP.sub(swap, rel.encode()).decode()
        while new_rel in files:
            new_rel += " <normalized-collision>"
        names[rel] = new_rel
        files[new_rel] = value
    obs["files"] = files
    for record in (obs.get("modes"), (obs.get("db") or {}).get("windows_acl")):
        if isinstance(record, dict):
            renamed = {names.get(rel, rel): value for rel, value in record.items()}
            record.clear()
            record.update(renamed)


def _rename_files(obs: dict, swap) -> None:
    """Every file name of an observation, and the records keyed by them,
    through ``swap``; two names that become alike stay distinct."""
    names: dict[str, str] = {}
    files = {}
    for rel, value in obs["files"].items():
        new_rel = swap(rel)
        while new_rel in files:
            new_rel += " <normalized-collision>"
        names[rel] = new_rel
        files[new_rel] = value
    obs["files"] = files
    for record in (obs.get("modes"), (obs.get("db") or {}).get("windows_acl")):
        if isinstance(record, dict):
            renamed = {names.get(rel, rel): value for rel, value in record.items()}
            record.clear()
            record.update(renamed)


_KEPT = re.compile(r"\.client-native-backup-([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})")
_KEPT_RECORD = re.compile(_KEPT.pattern + r"/complete\.json$")


@normalize.rule("connect-kept-file")
def kept_file(obs: dict) -> None:
    """The folder beside a client's file that keeps the earlier one,
    ``.client-native-backup-<uuid>``: only where this arm's snapshot holds that
    very folder, so a reported backup must exist. Its record names the time
    and the checksum of a file that holds this arm's paths; ``_check_kept``
    has compared both with the file before they are masked here."""
    on_disk = {match.group(1) for rel in obs["files"] for match in _KEPT.finditer(rel)}

    def swap(text: str) -> str:
        return _KEPT.sub(lambda match: ".client-native-backup-<uuid>"
                         if match.group(1) in on_disk else match.group(0), text)

    for field in ("stdout", "stderr"):
        raw = normalize._get(obs, field).decode("utf-8", "surrogateescape")
        normalize._put(obs, field, swap(raw).encode("utf-8", "surrogateescape"))
    for rel in list(obs["files"]):
        record = normalize._file(obs, rel) if _KEPT_RECORD.search(rel) else None
        if record is not None:
            record = re.sub(rb'("backup_sha256":")[0-9a-f]{64}"', rb'\1<sha256>"', record)
            record = re.sub(rb'("completed_at":")[0-9T:.-]+Z"', rb'\1<time>"', record)
            normalize._set_file(obs, rel, record)
    _rename_files(obs, swap)


def _canonical(url: str) -> str:
    """The one spelling of the fixture's address that a bank's folder is named
    after (``rust/shim/src/bank_address.rs``)."""
    return url.replace("//127.1:", "//127.0.0.1:")


@normalize.rule("connect-bank-folder")
def bank_folder(obs: dict) -> None:
    """The folder with the logins for the fixture's own address, named after
    the port the harness picked, as ``<bank>``, and the address its name file
    holds as ``{DAEMON}``. A folder for any other address keeps its name."""
    url = obs.get("fixture_url")
    if not url:
        return
    canonical = _canonical(url)
    key = hashlib.sha256(canonical.encode()).hexdigest()[:20]

    def swap(raw: bytes) -> bytes:
        raw = raw.replace(key.encode(), b"<bank>")
        return raw.replace(canonical.encode(), b"{DAEMON}") if canonical != url else raw

    for field in ("stdout", "stderr"):
        normalize._put(obs, field, swap(normalize._get(obs, field)))
    _rename_files(obs, lambda rel: rel.replace(key, "<bank>"))
    for rel, value in list(obs["files"].items()):
        if value.startswith("file:"):
            normalize._set_file(obs, rel, swap(base64.b64decode(value[5:])))


@normalize.rule("connect-target-url")
def target_url(obs: dict) -> None:
    """The case's own target URL (``fixture_url``, a loopback port the
    harness picked) as ``{DAEMON}`` in the streams and files, where no
    fixture daemon answered it (``health-unreachable``): the harness's
    daemon token then never ran, and a golden recorded on one free port
    replays on another. Only that exact URL is replaced."""
    url = obs.get("fixture_url")
    if not url or obs.get("daemon_url"):
        return
    raw = url.encode()
    for field in ("stdout", "stderr"):
        normalize._put(obs, field, normalize._get(obs, field).replace(raw, b"{DAEMON}"))
    for rel, value in list(obs["files"].items()):
        if value.startswith("file:"):
            normalize._set_file(obs, rel, base64.b64decode(value[5:]).replace(raw, b"{DAEMON}"))


@normalize.rule("connect-restart-pid")
def restart_pid(obs: dict) -> None:
    """The pid of the process this case started inside the runtimes root."""
    pid = obs.get("restart_pid")
    if not pid:
        return
    pattern = re.compile(rb"(?<![0-9])" + str(pid).encode() + rb"(?![0-9])")
    for field in ("stdout",):
        normalize._put(obs, field, pattern.sub(b"<pid>", normalize._get(obs, field)))


def _runtime_image_binding(path: Path, seed: bytes, root: Path) -> dict:
    """Expected input and metadata safety, without reading/writing its bytes.
    ``root`` is resolved and captured before the command. Keep that boundary
    fixed; a later reparse-point replacement must not rebind it. Byte validation
    uses the core's captured observation after this hook."""
    checks = dict.fromkeys(("stat", "not_symlink", "regular", "single_link", "no_reparse",
                           "contained"))
    relation = {"lexical_containment": path.is_relative_to(root),
                "image_short_form": bool(re.search(r"~[0-9]+(?:[./\\]|$)", str(path))),
                "root_short_form": bool(re.search(r"~[0-9]+(?:[./\\]|$)", str(root)))}
    relative = ""
    try:
        info = path.lstat()
        resolved = path.resolve()
        checks.update(stat=True, not_symlink=not path.is_symlink(), regular=path.is_file(),
                      single_link=info.st_nlink == 1,
                      no_reparse=not (getattr(info, "st_file_attributes", 0) & 0x400),
                      contained=resolved.is_relative_to(root))
        relation.update(resolved_containment=checks["contained"],
                        same_drive=os.path.normcase(resolved.drive) == os.path.normcase(root.drive),
                        image_resolution_changed=path != resolved,
                        root_resolution_changed=root != root.resolve())
        if checks["contained"]:
            # Use the same resolved path for the snapshot key and containment.
            # A Windows 8.3 spelling otherwise yields an empty or aliased key.
            relative = resolved.relative_to(root).as_posix()
    except (OSError, RuntimeError) as error:
        checks["stat"] = False
        relation["metadata_error"] = type(error).__name__
    return {"path": relative,
            "sha256": hashlib.sha256(seed).hexdigest(), "safe": all(checks.values()),
            "checks": checks, "path_relation": relation, "validated": False}


_RUNTIME_MARKER = b"<validated-fixture-runtime-image>\n"


@normalize.rule("connect-runtime-image")
def runtime_image(obs: dict) -> None:
    """Project only a validated input image; rejection always causes DIFF,
    including when a command writes the same bytes as the final marker."""
    binding = obs.get("runtime_image")
    if not isinstance(binding, dict):
        obs["vacuous"] = "runtime fixture image binding is missing"
        return
    rel = binding.get("path")
    data = normalize._file(obs, rel) if isinstance(rel, str) else None
    expected = binding.get("sha256", "")
    valid_seed = isinstance(expected, str) and bool(re.fullmatch(r"[0-9a-f]{64}", expected))
    valid = binding.get("safe") is True and valid_seed
    if valid and binding.get("validated") is True and data == _RUNTIME_MARKER:
        return  # A recorded or already projected observation.
    captured_hash = hashlib.sha256(data).hexdigest() if data is not None else None
    validation = {"relative_key": isinstance(rel, str) and bool(rel),
                  "seed_hash": valid_seed,
                  "captured": data is not None,
                  "hash_match": data is not None and captured_hash == expected,
                  "expected_sha256": expected if valid_seed else None,
                  "captured_sha256": captured_hash}
    binding["validation"] = validation
    if not valid or data is None or captured_hash != expected:
        detail = {"safe": binding.get("safe") is True,
                  "checks": binding.get("checks"), "path_relation": binding.get("path_relation"),
                  **validation}
        obs["vacuous"] = "runtime fixture image failed validation: " + json.dumps(detail, sort_keys=True)
        return
    normalize._set_file(obs, rel, _RUNTIME_MARKER)
    binding["validated"] = True


normalize.RECORD_RULES.add("connect-runtime-image")


# ── the fixture credentials ─────────────────────────────────────────────────

def _redact(data: bytes) -> bytes:
    for value, token in CREDENTIALS.items():
        data = data.replace(value.encode(), token.encode())
    return data


def _redact_text(text: str) -> str:
    for value, token in CREDENTIALS.items():
        text = text.replace(value, token)
    return text


def redact_credentials(arm, obs: dict) -> None:
    """Each generated fixture credential replaced by its placeholder in
    everything this arm's observation holds: both streams, every request
    field (``Authorization`` included, so a different credential, or the
    same one encoded differently, still shows around the placeholder) and
    every file under the home, rewritten in place before the harness
    snapshots it (same file, same mode and ACL). Only these exact values
    are replaced: they are this process's, so a match identifies them, and
    nothing else is touched. Run last, after the checks that read the raw
    observation."""
    for field in ("stdout", "stderr"):
        normalize._put(obs, field, _redact(normalize._get(obs, field)))
    for request in obs.get("requests", []):
        headers = request["headers"]
        if isinstance(headers, dict):
            request["headers"] = {k: _redact_text(v) for k, v in headers.items()}
        else:
            request["headers"] = [[k, _redact_text(v)] for k, v in headers]
        request["target"] = _redact_text(request["target"])
        request["body"] = _redact_text(request["body"])
    for dirpath, _dirnames, filenames in os.walk(arm.home, followlinks=False):
        for name in filenames:
            path = Path(dirpath) / name
            if path.is_symlink():
                continue
            try:
                data = path.read_bytes()
            except OSError:
                continue  # the snapshot records it as unreadable
            redacted = _redact(data)
            if redacted != data:
                with open(path, "r+b") as stream:
                    stream.write(redacted)
                    stream.truncate()


# ── the real-configuration guard ────────────────────────────────────────────

def _real_targets() -> list[Path]:
    env = os.environ
    home = Path(env.get("USERPROFILE") or env.get("HOME") or Path.home())
    found = [home / ".claude.json", home / ".claude" / "settings.json",
             home / ".codex" / "config.toml", home / ".codex" / "pseudolife" / "connection.json",
             home / ".gemini" / "settings.json", Path.cwd() / ".mcp.json"]
    if env.get("CLAUDE_CONFIG_DIR"):
        base = Path(env["CLAUDE_CONFIG_DIR"])
        found += [base / ".claude.json", base / "settings.json"]
    if env.get("CODEX_HOME"):
        found.append(Path(env["CODEX_HOME"]) / "config.toml")
    if WINDOWS:
        appdata = Path(env.get("APPDATA") or home / "AppData" / "Roaming")
        found.append(appdata / "Claude" / "claude_desktop_config.json")
        local = Path(env.get("LOCALAPPDATA") or home / "AppData" / "Local")
        for package in sorted((local / "Packages").glob("Claude_*")):
            found.append(package / "LocalCache" / "Roaming" / "Claude" / "claude_desktop_config.json")
    else:
        config = Path(env.get("XDG_CONFIG_HOME") or home / ".config")
        found.append(config / "Claude" / "claude_desktop_config.json")
    return found


def _real_state() -> dict:
    """What a connect write to a real file would change. The clients rewrite
    their own configs at any time (Claude Code its ``.claude.json``, Claude
    Desktop its config, measured during the first run of this row), so
    mtimes prove nothing; a connect write always creates the file or leaves
    a ``.bak-pseudolife-<stamp>`` backup beside it (and briefly a
    ``.pseudolife-*`` temporary), and puts the target URL in it, which
    ``_check_real_configuration`` looks for."""
    state = {}
    for path in _real_targets():
        state[str(path)] = path.exists()
        try:
            names = sorted(name for name in os.listdir(path.parent)
                           if ".bak-pseudolife" in name or name.startswith(".pseudolife-"))
        except OSError:
            names = None
        state[f"{path.parent}|written-beside"] = names
    tokens = Path(os.environ.get("USERPROFILE") or os.environ.get("HOME") or Path.home())
    try:
        state["token-files"] = sorted(p.name for p in (tokens / ".pseudolife-mcp").glob("*.token"))
    except OSError:
        state["token-files"] = None
    state.update(_windows_daemon_urls())
    return state


def _windows_scheduled_updates() -> list[str]:
    """The unattended-update scheduled tasks on this Windows host, which
    native ``connect --yes`` re-creates for a new daemon URL."""
    if not WINDOWS:
        return []
    schtasks = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32" / "schtasks.exe"
    found = []
    for task in ("Pseudolife Unattended Update", "Pseudolife Client Update"):
        result = subprocess.run([str(schtasks), "/Query", "/TN", task], stdin=subprocess.DEVNULL,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
        if result.returncode == 0:
            found.append(f"task {task!r}")
    return found


def _windows_daemon_urls() -> dict:
    """The Windows User- and Machine-scope ``PSEUDOLIFE_MCP_DAEMON_URL``,
    which native ``connect --yes`` re-points (User) or reports (Machine)."""
    if not WINDOWS:
        return {}
    import winreg
    found = {}
    for scope, root, key in (
            ("user", winreg.HKEY_CURRENT_USER, "Environment"),
            ("machine", winreg.HKEY_LOCAL_MACHINE,
             r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment")):
        try:
            with winreg.OpenKey(root, key) as opened:
                found[f"{scope}-scope-url"] = winreg.QueryValueEx(opened, "PSEUDOLIFE_MCP_DAEMON_URL")[0]
        except OSError:
            found[f"{scope}-scope-url"] = None
    return found


_BASELINE: dict | None = None


def _check_real_configuration(arm, url: str) -> None:
    now = _real_state()
    changed = sorted(key for key in set(now) | set(_BASELINE or {})
                     if (_BASELINE or {}).get(key) != now.get(key))
    markers = [str(arm.home.parent.name)] + ([url] if url else [])
    for path in _real_targets():
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        changed += [f"{path} names {marker}" for marker in markers if marker in text]
    if changed:
        raise AssertionError(f"connect row: real client configuration changed: {changed}")


def _check_reported_paths(arm, obs: dict) -> None:
    """Every file and backup the run names is under the arm's home, compared
    as folders and not as text: hosted Windows gives TEMP in its short form
    (``RUNNER~1``), and a reported backup carries the long one."""
    reported = []
    stdout = base64.b64decode(obs["stdout"]).decode("utf-8", "replace")
    reported += re.findall(r"backup: (.+?)\r?$", stdout, re.M)
    try:
        report = json.loads(stdout)
    except ValueError:
        report = None
    if isinstance(report, dict):
        for row in report.get("rows") or []:
            reported += [row.get("file"), row.get("backup")]
        for item in report.get("rollback") or []:
            reported += [item.get("file"), item.get("backup")]
    for path in filter(None, reported):
        if not _inside(path, arm.home):
            raise AssertionError(f"connect row: {arm.name} reported a path outside its home: {path}")


def _windows_acl(home: Path) -> dict:
    """Whether each file under the home is owner-only, by the frozen client's
    own test (``credentials._windows_owner_only``, copied in
    ``_credential_checks``). Master's core compares POSIX modes and no
    Windows ACLs; this record rides in the compared ``db`` field. The arms'
    temporary directory is the handshake child's, not connect's."""
    found = {}
    for path in sorted(home.rglob("*")):
        rel = path.relative_to(home).as_posix()
        if not path.is_file() or rel.startswith("tmp/"):
            continue
        found[rel] = "owner-only" if credential_files.windows_owner_only(path) else "inherited"
    return found


def _check_kept(arm, obs) -> None:
    """The record beside each kept file names that very file and a time inside
    this run; ``connect-kept-file`` masks both."""
    started, ended = obs["window"]
    for record in arm.home.rglob("complete.json"):
        if not _KEPT_RECORD.search(record.as_posix()):
            continue
        told = json.loads(record.read_bytes())
        kept = record.with_name(told["backup"]).read_bytes()
        at = datetime.datetime.fromisoformat(told["completed_at"][:26] + "+00:00").timestamp()
        if (told["backup_sha256"] != hashlib.sha256(kept).hexdigest()
                or not started - 1 <= at <= ended + 1):
            obs["vacuous"] = f"{record.parent.name}: its record does not describe the kept file"


def _after(url: str, extra=None):
    def after(arm, obs):
        try:
            if extra:
                extra(arm, obs)
        finally:
            obs["fixture_url"] = url
            if WINDOWS:
                obs["db"] = {"windows_acl": _windows_acl(arm.home)}
            _check_reported_paths(arm, obs)
            _check_kept(arm, obs)
            _check_real_configuration(arm, url)
            redact_credentials(arm, obs)
    return after


# Every variable a client-locating path reads, pinned inside the home.
def _env(**extra) -> dict:
    env = {"CODEX_HOME": f"{{HOME}}{SEP}.codex",
           "XDG_CONFIG_HOME": f"{{HOME}}{SEP}.config",
           "XDG_DATA_HOME": f"{{HOME}}{SEP}.local{SEP}share",
           "XDG_STATE_HOME": f"{{HOME}}{SEP}.local{SEP}state",
           "XDG_CACHE_HOME": f"{{HOME}}{SEP}.cache",
           "CLAUDE_CONFIG_DIR": None, "PSEUDOLIFE_SHIM_RUNTIMES": None,
           "PSEUDOLIFE_SHIM_LAUNCHER": None, "PSEUDOLIFE_SHIM_USER_BIN": None,
           "PSEUDOLIFE_AGENT_STATE_DIR": None, "HOMEDRIVE": None, "HOMEPATH": None,
           # The oracle runs its handshake child, and the shim under it, from
           # tempfile.gettempdir() with that directory first on sys.path. On
           # the shared Windows host the default TEMP held ~115,000 entries
           # churned by other sessions, and the child missed its 20 s budget
           # in 6 of 46 cases (2026-10-09; 1 of 6 standalone runs failed from
           # TEMP, 0 of 6 from a small directory). A directory inside the
           # home keeps the default root's ACLs and the arms' cwd neutral.
           "TEMP": f"{{HOME}}{SEP}tmp", "TMP": f"{{HOME}}{SEP}tmp",
           "TMPDIR": f"{{HOME}}{SEP}tmp"}
    env.update(extra)
    return env


RULES = ("connect-backup-stamp", "connect-kept-file", "connect-bank-folder",
         "connect-restart-pid", "shim-handshake-cache-name", "connect-target-url")


def _arm_pid(arm, proc) -> None:
    if arm.daemon is not None:
        arm.daemon.arm_pid = proc.pid
        try:
            arm.daemon.arm_redirects = arm.name == "python" and _redirects(proc.args[0])
        except Exception as error:  # noqa: BLE001 (re-raised by requests(); a hook thread's would be lost)
            arm.daemon.arm_error = error


def _with_temp(setup):
    def run(arm):
        (arm.home / "tmp").mkdir(exist_ok=True)
        if setup:
            setup(arm)
    return run


def case(case_id: str, argv: list[str], *, url: str, port: int | None, setup=None, after=None,
         env=None, stdin: bytes = b"", platforms=("windows", "linux"), timeout: float = 120,
         stderr_closed: bool = False, stdout_closed: bool = False, golden: bool = True,
         rules: tuple[str, ...] = RULES, **daemon) -> Case:
    # With every client selected (no --client), the oracle reads the
    # unattended-update schedule: on Windows it runs this host's System32
    # schtasks /Query, which no PATH inside the home can hide.
    schedule = ("schtasks",) if WINDOWS and "--client" not in argv else ()
    return Case(case_id, ["connect", *argv], env=_env(**(env or {})), stdin=stdin,
                setup=_with_temp(setup), during=_arm_pid, real_programs=schedule,
                after=_after(url, after), timeout=timeout,
                rules=rules + (("python-stdout-closed-trailer",) if stdout_closed else ()),
                platforms=platforms, stderr_closed=stderr_closed, stdout_closed=stdout_closed,
                golden=golden,
                daemon=_fixture(port, url, **daemon) if port is not None else None)


# ── setups ──────────────────────────────────────────────────────────────────

def claude_registered(*, url=OLD_URL, settings=None, launcher_command=False, token=True,
                      **extra_env):
    def setup(arm):
        home = arm.home
        tf = token_file(home) if token else None
        command = make_launcher(home) if launcher_command else home / "tools" / "pseudolife-mcp.exe"
        claude_json(home, entry(command, claude_env(home, url=url, token=tf, **extra_env)))
        if settings is not None:
            settings_json(home, settings(home, tf))
    return setup


def desktop_and_gemini(*, msix=True, legacy=True, gemini_env=None, desktop_url=OLD_URL):
    def setup(arm):
        home = arm.home
        tf = token_file(home, "desktop.token")
        shim = make_launcher(home)
        servers = {DESKTOP: entry(shim, {"PSEUDOLIFE_WRITER_ID": "claude-desktop",
                                         URL_KEY: desktop_url, FILE_KEY: str(tf)})}
        if legacy:
            servers[SERVER] = entry(shim, {"PSEUDOLIFE_WRITER_ID": "claude-desktop"})
        write_json(desktop_config(home, "Claude_pzs8sxrjxfjjc" if msix else None),
                   {"mcpServers": servers, "globalShortcut": ""})
        if msix:
            write_json(desktop_config(home), {"mcpServers": {"filesystem": {"command": "npx"}}})
        genv = gemini_env if gemini_env is not None else {
            "PSEUDOLIFE_WRITER_ID": "gemini", URL_KEY: OLD_URL, TOKEN_KEY: GOOD}
        write_json(home / ".gemini" / "settings.json",
                   {"theme": "Default", "mcpServers": {SERVER: entry(shim, genv)}})
    return setup


def both(*setups):
    def setup(arm):
        for item in setups:
            item(arm)
    return setup


# ── cases ───────────────────────────────────────────────────────────────────

def cases() -> list[Case]:
    global _BASELINE
    if _BASELINE is None:
        _BASELINE = _real_state()
        present = [key for key, value in _windows_daemon_urls().items() if value is not None]
        present += _windows_scheduled_updates()
        if present:
            raise AssertionError(
                f"connect row: this host has a Windows PSEUDOLIFE_MCP_DAEMON_URL or unattended-update task ({', '.join(present)}); "
                "the native arm's --yes cases would re-point or re-create a real one. Run the row on a host without them")
    out: list[Case] = []
    add = out.append

    # Refusals before any daemon contact.
    add(case("invalid-url-path", ["http://127.0.0.1:8765/mcp", "--dry-run"], url="", port=None))
    add(case("invalid-url-no-scheme", ["100.64.0.2:8765"], url="", port=None))
    add(case("invalid-url-scheme", ["ftp://Host.Example:21"], url="", port=None))
    add(case("invalid-url-json", ["http://user:pw@h:1/x", "--json"], url="", port=None))
    port, url = _target()
    add(case("bad-client", [url, "--client", "claude-code,cursor"], url=url, port=port))
    port, url = _target()
    add(case("read-token-needs-file", [url, "--read-token", "--yes"], url=url, port=port))
    port, url = _target()
    add(case("read-token-file-exists",
             [url, "--client", "claude-code", "--token-file", "~/.pseudolife-mcp/claude-code.token",
              "--read-token", "--yes"], url=url, port=port, setup=claude_registered()))

    # The health probe.
    port, url = _target()
    add(case("health-unreachable", [url, "--dry-run"], url=url, port=None,
             setup=claude_registered()))
    port, url = _target()
    add(case("health-degraded", [url, "--dry-run"], url=url, port=port,
             health={"status": "degraded", "auth": True, "version": "0.0.0-fixture"},
             setup=claude_registered()))
    port, url = _target()
    add(case("health-status-null-json", [url, "--yes", "--json"], url=url, port=port,
             health={"status": None}, setup=claude_registered()))
    port, url = _target(remote=True)
    add(case("remote-open-daemon", [url, "--dry-run"], url=url, port=port, auth=False,
             setup=claude_registered()))

    # Plans.
    port, url = _target()
    add(case("dry-run-docs", [url, "--dry-run"], url=url, port=port,
             setup=claude_registered(launcher_command=True,
                                     settings=lambda home, tf: {"OTHER": "kept"})))
    port, url = _target()

    def installer_home(arm):
        home = arm.home
        claude_registered(settings=lambda home, tf: {FILE_KEY: str(tf), URL_KEY: OLD_URL})(arm)
        desktop_and_gemini()(arm)
        data = json.loads((home / ".claude.json").read_text(encoding="utf-8"))
        data["projects"] = {str(home / "proj"): {"mcpServers": {SERVER: {"command": "x"}}},
                            str(home / "other"): {"mcpServers": {}}}
        write_json(home / ".claude.json", data)
        write_json(arm.cwd / ".mcp.json", {"mcpServers": {SERVER: {"command": "y"}}})
    add(case("dry-run-installer-json",
             [url, "--token-file", f"{{HOME}}{SEP}.pseudolife-mcp{SEP}installer.token", "--client",
              "claude-code,claude-desktop,gemini", "--dry-run", "--json"],
             url=url, port=port, setup=installer_home))
    port, url = _target(remote=True)
    add(case("dry-run-remote", [url, "--dry-run", *MOVED], url=url, port=port,
             setup=both(claude_registered(settings=lambda home, tf: None),
                        desktop_and_gemini(msix=False, legacy=False, gemini_env={
                            "PSEUDOLIFE_WRITER_ID": "gemini", URL_KEY: OLD_URL,
                            NO_SPAWN: " TRUE ", TOKEN_KEY: GOOD}))))
    port, url = _target()
    add(case("dry-run-environment", [url, "--client", "gemini", "--dry-run"], url=url, port=port,
             env={URL_KEY: "http://User:pw@100.64.0.9:8765/"},
             setup=desktop_and_gemini(msix=False, legacy=False)))
    port, url = _target()

    def config_dir(arm):
        base = arm.home / "claude-dir"
        tf = token_file(arm.home)
        write_json(base / ".claude.json", {"mcpServers": {SERVER: entry(
            arm.home / "tools" / "shim.exe", claude_env(arm.home, token=tf))}})
        settings_json(arm.home, {URL_KEY: OLD_URL}, base=base)
    add(case("dry-run-claude-config-dir", [url, "--client", "claude-code", "--dry-run", *MOVED], url=url,
             port=port, env={"CLAUDE_CONFIG_DIR": f"{{HOME}}{SEP}claude-dir"}, setup=config_dir))
    port, url = _target()
    add(case("dry-run-notes", [url, "--dry-run", *MOVED, "--client", "claude-code"], url=url, port=port,
             setup=claude_registered(token=False, **{TOKEN_KEY: GOOD,
                                                     "PSEUDOLIFE_AGENT_STATE": "x.json",
                                                     NO_SPAWN: 0}),
             ))
    port, url = _target()

    def relative_token(arm):
        # The input pinned by rust/shim/tests/cli_connect_contract.rs.
        text = ("{\n  \"mcpServers\": {\n    \"pseudolife-memory\": {\n      \"command\": "
                + json.dumps(str(arm.home / "shim-bin")) + ",\n      \"env\": {\n        "
                "\"PSEUDOLIFE_MCP_DAEMON_URL\": \"http://100.64.0.1:8765\",\n        "
                "\"PSEUDOLIFE_MCP_TOKEN_FILE\": \"t.token\"\n      }\n    }\n  }\n}\n")
        (arm.home / ".claude.json").write_bytes(text.encode())
    add(case("dry-run-relative-token", [url, "--client", "claude-code", "--dry-run"], url=url,
             port=port, setup=relative_token))
    port, url = _target()
    add(case("dry-run-settings-literal", [url, "--dry-run", *MOVED, "--client", "claude-code"], url=url,
             port=port, setup=claude_registered(settings=lambda home, tf: {TOKEN_KEY: GOOD})))

    # Nothing to write, or nothing connect can write.
    port, url = _target()
    add(case("none-found", [url, "--yes"], url=url, port=port))
    port, url = _target()
    add(case("none-found-json", [url, "--client", "gemini", "--dry-run", "--json"], url=url,
             port=port))
    port, url = _target()

    def manual_only(arm):
        claude_json(arm.home, {"type": "http", "url": "https://example.com/mcp"})
        path = desktop_config(arm.home)
        path.parent.mkdir(parents=True)
        path.write_bytes(b'{"mcpServers": {')
        write_json(arm.home / ".gemini" / "settings.json", {"mcpServers": {SERVER: [1, 2]}})
    add(case("manual-only", [url, "--yes"], url=url, port=port, setup=manual_only))
    port, url = _target()
    add(case("env-not-object", [url, "--client", "claude-code", "--yes", "--json"], url=url,
             port=port, setup=lambda arm: claude_json(arm.home, entry("shim", ["x"]))))
    port, url = _target()
    add(case("nothing-to-write", [url, "--yes"], url=url, port=port,
             setup=claude_registered(url=url, settings=lambda home, tf, url=url: {
                 FILE_KEY: str(tf), URL_KEY: url})))
    port, url = _target()

    def current_and_project(arm, url=url):
        claude_registered(url=url, settings=lambda home, tf: {FILE_KEY: str(tf), URL_KEY: url})(arm)
        write_json(arm.cwd / ".mcp.json", {"mcpServers": {SERVER: {"command": "y"}}})
    add(case("nothing-but-manual", [url, "--client", "claude-code", "--yes"], url=url, port=port,
             setup=current_and_project))

    # Confirmation.
    port, url = _target()
    add(case("not-interactive", [url, *MOVED], url=url, port=port, setup=claude_registered()))
    port, url = _target()
    add(case("docs-token-file-not-interactive",
             [url, "--client", "claude-code", "--token-file", "~/.pseudolife-mcp/claude-code.token"],
             url=url, port=port, setup=claude_registered()))

    # A bank that looks like the one the apps use, and nobody to ask.
    alike = {"status": "ok", "auth": True, "version": "0.0.0-fixture", "bank": "00112233445566aa"}

    def noted(arm, bank="00112233445566aa"):
        # What the client noted beside the logins for the old address.
        folder = (arm.home / ".pseudolife-mcp" / "banks"
                  / hashlib.sha256(GONE_URL.encode()).hexdigest()[:20])
        token = token_file(arm.home, f"banks/{folder.name}/claude-code.token")
        for name, text in (("pseudolife-bank-address", GONE_URL), ("pseudolife-bank-id", bank)):
            credential_files.write_owner_only(folder / name, f"{text}\n".encode())
        claude_json(arm.home, entry("shim", claude_env(arm.home, url=GONE_URL, token=token)))
    port, url = _target()
    add(case("looks-the-same", [url, "--yes"], url=url, port=port, health=alike, setup=noted))
    port, url = _target()
    add(case("looks-the-same-dry-run-json", [url, "--dry-run", "--json"], url=url, port=port,
             health=alike, setup=noted))
    port, url = _target()
    add(case("another-bank", [url, "--yes"], url=url, port=port, health=alike,
             setup=lambda arm: noted(arm, "ffeeddccbbaa9988")))
    port, url = _target()
    add(case("another-bank-leaving", [url, "--yes", "--leaving", GONE_URL], url=url, port=port, health=alike,
             setup=lambda arm: noted(arm, "ffeeddccbbaa9988")))

    # Apply.
    port, url = _target()
    add(case("apply-move-yes", [url, "--yes", *MOVED], url=url, port=port, setup=claude_registered()))
    port, url = _target()

    def float_ties(arm):
        # Float state Claude Code keeps beside the entry, at exact repr ties:
        # the rewrite must keep CPython's even digit.
        claude_registered()(arm)
        path = arm.home / ".claude.json"
        data = json.loads(path.read_text(encoding="utf-8"))
        data["lastCost"] = FLOAT_TIES[0]
        data["costHistory"] = list(FLOAT_TIES)
        write_json(path, data)

    add(case("apply-float-ties", [url, "--yes", *MOVED], url=url, port=port, setup=float_ties))
    port, url = _target()
    add(case("apply-move-json", [url, "--yes", "--json", *MOVED], url=url, port=port,
             setup=desktop_and_gemini()))
    # A stdout that refuses the report (review of #678 at 6447829f): the
    # oracle's block-buffered prints succeed, every request and write runs,
    # and CPython's shutdown flush then exits 120. Text and JSON apply, beside
    # their healthy controls apply-move-yes and apply-move-json (exit 0).
    port, url = _target()
    add(case("apply-move-yes-stdout-closed", [url, "--yes", *MOVED], url=url, port=port,
             setup=claude_registered(), stdout_closed=True))
    port, url = _target()
    add(case("apply-move-json-stdout-closed", [url, "--yes", "--json", *MOVED], url=url, port=port,
             setup=desktop_and_gemini(), stdout_closed=True))
    port, url = _target()

    def installer_apply(arm):
        claude_registered(settings=lambda home, tf: {FILE_KEY: str(tf), URL_KEY: OLD_URL,
                                                     TOKEN_KEY: GOOD})(arm)
        desktop_and_gemini(legacy=False)(arm)
        token_file(arm.home, "installer.token")
    add(case("apply-installer",
             [url, "--token-file", f"{{HOME}}{SEP}.pseudolife-mcp{SEP}installer.token", "--client",
              "claude-code,claude-desktop,gemini", "--yes"], url=url, port=port,
             setup=installer_apply))
    port, url = _target(remote=True)
    add(case("apply-remote", [url, "--yes", *MOVED], url=url, port=port,
             setup=both(claude_registered(), desktop_and_gemini(msix=False, legacy=False))))
    # A stderr that refuses a warning (review of #678, 2026-10-10): the
    # oracle's line-buffered stderr raises there, before anything is written,
    # and CPython exits 120. The plain-HTTP warning comes before the plan; the
    # board warning after the plan and the verification, before the writes.
    port, url = _target(remote=True)
    add(case("apply-remote-stderr-closed", [url, "--yes", *MOVED], url=url, port=port,
             setup=claude_registered(), stderr_closed=True))
    port, url = _target()
    add(case("apply-board-off-stderr-closed", [url, "--yes", *MOVED, "--client", "claude-code"],
             url=url, port=port, board="off; reason=principal_not_allowed",
             setup=claude_registered(), stderr_closed=True))
    port, url = _target()
    add(case("apply-read-token",
             [url, "--client", "claude-code", "--token-file", "~/.pseudolife-mcp/new.token",
              "--read-token", "--yes"], url=url, port=port, stdin=GOOD.encode() + b"\r\n",
             setup=claude_registered()))
    port, url = _target()
    add(case("read-token-empty-stdin",
             [url, "--client", "claude-code", "--token-file", "~/.pseudolife-mcp/new.token",
              "--read-token", "--yes"], url=url, port=port, stdin=b"",
             setup=claude_registered()))
    port, url = _target()
    add(case("apply-literal-token", [url, "--yes", *MOVED, "--client", "gemini,claude-desktop"], url=url,
             port=port, setup=desktop_and_gemini(msix=False, legacy=False)))
    port, url = _target()
    add(case("apply-open-loopback", [url, "--yes", "--client", "claude-code"], url=url, port=port,
             auth=False, setup=claude_registered(token=False)))
    port, url = _target()
    add(case("apply-board-off", [url, "--yes", *MOVED, "--client", "claude-code"], url=url, port=port,
             board="off; reason=principal_not_allowed", setup=claude_registered()))
    port, url = _target()

    def runtime_process(arm):
        claude_registered(launcher_command=True)(arm)
        if WINDOWS:
            source = Path(os.environ["SYSTEMROOT"]) / "System32" / "PING.EXE"
            image = runtimes_root(arm.home) / "000001" / "Scripts" / "ping.exe"
            argv = ["-n", "60", "127.0.0.1"]
        else:
            source = Path(shutil.which("sleep") or "/bin/sleep")
            image = runtimes_root(arm.home) / "000001" / "bin" / "sleep"
            argv = ["60"]
        image.parent.mkdir(parents=True)
        shutil.copy2(source, image)
        arm.state["runtime_image"] = (image, image.read_bytes(), arm.home.resolve())
        process = subprocess.Popen([str(image), *argv], stdin=subprocess.DEVNULL,
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                   creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        arm.state["process"] = process

    def stop_runtime_process(arm, obs):
        process = arm.state.get("process")
        if process is not None:
            obs["restart_pid"] = process.pid
            process.kill()
            process.wait(10)
        image, seed, root = arm.state.pop("runtime_image")
        obs["runtime_image"] = _runtime_image_binding(image, seed, root)
    # Live-only off Windows: the stand-in process is a copy of the host's `sleep`,
    # retained as the established corpus split. The seeded image is projected
    # only after validation; host OS executable versions are not CLI output.
    add(case("apply-restart-pids", [url, "--yes", *MOVED, "--client", "claude-code"], url=url, port=port,
             setup=runtime_process, after=stop_runtime_process, golden=WINDOWS,
             rules=(*RULES, "connect-runtime-image")))

    # Verification refusals.
    port, url = _target()
    add(case("verify-refused", [url, "--yes", *MOVED], url=url, port=port, accept=(OTHER,),
             setup=claude_registered()))
    port, url = _target()
    add(case("verify-refused-json", [url, "--yes", "--json", *MOVED], url=url, port=port,
             accept=(OTHER,), setup=claude_registered()))
    port, url = _target()

    def missing_token(arm):
        claude_json(arm.home, entry("shim", claude_env(
            arm.home, token=arm.home / ".pseudolife-mcp" / "gone.token")))
    add(case("verify-missing-token-file", [url, "--yes", *MOVED], url=url, port=port,
             setup=missing_token))
    port, url = _target()
    add(case("verify-no-credential", [url, "--yes", "--client", "claude-code"], url=url,
             port=port, setup=claude_registered(token=False)))
    port, url = _target()
    add(case("verify-no-tools", [url, "--yes", *MOVED, "--client", "claude-code"], url=url, port=port,
             tools=[], setup=claude_registered()))
    port, url = _target()
    add(case("verify-bad-literal", [url, "--yes", *MOVED, "--client", "gemini"], url=url, port=port,
             setup=desktop_and_gemini(msix=False, legacy=False, gemini_env={
                 URL_KEY: OLD_URL, TOKEN_KEY: "two words"})))
    port, url = _target()
    add(case("verify-refused-read-token",
             [url, "--client", "claude-code", "--token-file", "~/.pseudolife-mcp/new.token",
              "--read-token", "--yes"], url=url, port=port, accept=(OTHER,),
             stdin=GOOD.encode() + b"\n", setup=claude_registered()))

    # Inputs the first candidate deferred on, and coverage the reviews asked for.
    port, url = _target()

    def bom_token(arm):
        path = arm.home / ".pseudolife-mcp" / "bom.token"
        credential_files.write_token_file(path, GOOD)
        # The writer would accept a BOM-prefixed token too; write the bytes in
        # place so the owner-only file holds exactly a BOM and the token.
        with open(path, "r+b") as stream:
            stream.write(("﻿" + GOOD).encode())
        claude_json(arm.home, entry("shim", claude_env(arm.home, token=path)))
    add(case("bom-token-dry-run", [url, "--client", "claude-code", "--dry-run"], url=url,
             port=port, setup=bom_token))
    port, url = _target()
    add(case("bom-token-refused", [url, "--client", "claude-code", "--yes", *MOVED], url=url,
             port=port, setup=bom_token))
    port, url = _target()
    add(case("health-status-container", [url, "--dry-run"], url=url, port=port,
             health={"status": {"phase": "booting", "ok": False}, "auth": True},
             setup=claude_registered()))
    port, url = _target()
    add(case("health-version-container-nan", [url, "--dry-run", "--json"], url=url, port=port,
             health={"status": "ok", "auth": True, "version": [1, float("nan")]},
             setup=claude_registered()))
    port, url = _target()
    add(case("health-503", [url, "--dry-run"], url=url, port=port, health_status=503,
             health={"status": "stopping", "auth": True}, setup=claude_registered()))
    port, url = _target()
    add(case("health-redirect", [url, "--client", "claude-code", "--dry-run"], url=url,
             port=port, health_redirect=True, setup=claude_registered()))
    for reason in ("disabled", "authentication_required", "coordination_requires_postgres",
                   "something-new"):
        port, url = _target()
        add(case(f"board-{reason}", [url, "--client", "claude-code", "--yes", *MOVED], url=url,
                 port=port, board=f"off; reason={reason}", setup=claude_registered()))
    port, url = _target()
    add(case("board-no-header-empty-body", [url, "--client", "claude-code", "--yes", *MOVED], url=url,
             port=port, board=None, board_body=b" \x0b\n", setup=claude_registered()))
    port, url = _target()

    def literal(token):
        def setup(arm):
            write_json(arm.home / ".gemini" / "settings.json", {"mcpServers": {SERVER: entry(
                "shim", {URL_KEY: OLD_URL, TOKEN_KEY: token})}})
        return setup
    add(case("literal-trailing-newline", [url, "--client", "gemini", "--yes", *MOVED], url=url,
             port=port, setup=literal(GOOD + "\n")))
    port, url = _target()
    add(case("literal-beyond-latin-1", [url, "--client", "gemini", "--yes", *MOVED], url=url, port=port,
             setup=literal(GOOD + "€")))
    port, url = _target()
    add(case("literal-latin-1", [url, "--client", "gemini", "--yes", *MOVED], url=url, port=port,
             setup=literal(GOOD + "é")))
    port, url = _target()

    def second_refused(arm):
        claude_registered()(arm)
        write_json(arm.home / ".gemini" / "settings.json", {"mcpServers": {SERVER: entry(
            "shim", {URL_KEY: OLD_URL, TOKEN_KEY: OTHER})}})
    add(case("verify-second-credential-refused", [url, "--yes", *MOVED], url=url, port=port,
             setup=second_refused))
    port, url = _target()

    def respelled(arm):
        tf = token_file(arm.home)
        text = ('﻿{"numStartups": 1E2, "ratio": 1.50, "neg": -0, "tiny": 1e-7,\r\n'
                '"big": 123456789012345678901234567890, "odd": NaN, "inf": -Infinity,\r\n'
                '"mcpServers": {"x": 1},\r\n'
                '"mcpServers": {"pseudolife-memory": {"command": "shim", "env": {'
                f'"{URL_KEY}": "{OLD_URL}", "{FILE_KEY}": ' + json.dumps(str(tf)) + "}}},\r\n"
                '"escaped": "\\u00e9\\ud83d\\ude00\\/\\t"}\r\n')
        (arm.home / ".claude.json").write_bytes(text.encode("utf-8"))
    add(case("apply-json-respelling", [url, "--client", "claude-code", "--yes", *MOVED], url=url,
             port=port, setup=respelled))
    port, url = _target()

    def two_packages(arm):
        tf = token_file(arm.home, "desktop.token")
        for package in ("Claude_bbb", "claude_AAA"):
            write_json(desktop_config(arm.home, package), {"mcpServers": {DESKTOP: entry(
                "shim", {URL_KEY: OLD_URL, FILE_KEY: str(tf)})}})
    add(case("two-msix-packages", [url, "--client", "claude-desktop", "--yes", *MOVED], url=url,
             port=port, setup=two_packages, platforms=("windows",)))

    # After the writes.
    port, url = _target()
    add(case("post-apply-health", [url, "--yes", *MOVED, "--client", "claude-code"], url=url, port=port,
             health_after_board={"status": "stopping"}, setup=claude_registered()))
    port, url = _target()

    def hold_gemini(arm):
        claude_registered()(arm)
        desktop_and_gemini(msix=False, legacy=False)(arm)
        arm.state["held"] = open(arm.home / ".gemini" / "settings.json", "rb")  # noqa: SIM115

    def release_gemini(arm, obs):
        held = arm.state.pop("held", None)
        if held is not None:
            held.close()
    add(case("held-file", [url, "--yes", *MOVED], url=url, port=port, setup=hold_gemini,
             after=release_gemini, platforms=("windows",)))
    port, url = _target()
    add(case("held-file-json", [url, "--yes", "--json", *MOVED], url=url, port=port,
             setup=hold_gemini, after=release_gemini, platforms=("windows",)))
    port, url = _target()

    def read_only_gemini(arm):
        claude_registered()(arm)
        desktop_and_gemini(msix=False, legacy=False)(arm)
        os.chmod(arm.home / ".gemini", 0o555)

    def writable_gemini(arm, obs):
        os.chmod(arm.home / ".gemini", 0o755)
    add(case("read-only-dir", [url, "--yes", *MOVED], url=url, port=port,
             setup=read_only_gemini, after=writable_gemini, platforms=("linux",)))
    return out
