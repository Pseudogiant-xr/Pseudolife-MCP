"""Run PseudoLife's plugin hooks through a real, isolated Codex CLI (#2291).

Every other test of Codex hook approval runs against a stand-in that echoes
our own values back (rust/shim/src/cli/installer/fake_codex.rs computes the
content hash with our own bundle_hash), so nothing tells us when a real
Codex stops agreeing with us. This driver installs the checkout's plugin
into a scratch Codex home and runs real `codex exec` turns:

1. start Codex: the binary runs and reports the version fetched;
2. install the plugin from a local marketplace (the checkout);
3. a turn before approval: no hook runs;
4. approve with the installer path (`installer codex-hooks --trust yes`);
5. a turn: every SessionStart and UserPromptSubmit handler completes and
   the hook's context reaches the session record;
6. doctor reports the hooks approved. The file form is the real check that
   our `bundle_hash` equals the hash a real Codex computed and stored: with
   no Codex to ask, doctor compares the stored hash with its own;
7. change the installed plugin copy as an update would;
8. a turn: Codex refuses the stale approval (every handler Failed, no
   context) -- the negative control: if this passes, nothing above proved
   anything;
9. doctor reports needs-approval with the plugin-contents cause;
10. approve again; 11. a turn: the hooks run again; 12. doctor agrees.

A later step will cover #2321's flow (an update that approves the new
copy); it slots in after step 9 in place of step 10.

Nothing leaves the machine. The Codex home, HOME, the profile and XDG
directories are scratch; the environment drops every inherited variable
that names a credential, a Codex or PseudoLife setting or a home; the model
endpoint is a loopback stub that refuses every request, and the daemon URL
the hooks and installer see is a loopback stub that answers 503 to every
request (a refused connection is not covered: see HOOKS_DAEMON_EXPECTED).
doctor alone talks to a second loopback stub that answers /health (doctor
needs a healthy daemon with the plugin's hooks digest before it reports
codex_hooks). Each stub
records every request and the run fails on any path or method it does not
expect. Every process starts in its own process group or session and is
stopped by its own tree on a timeout.

    python rust/ci/real_codex_hooks.py plan --event E [--leg L --os O --iterations N] --github-output F
    python rust/ci/real_codex_hooks.py fetch --leg pinned|newest --dest DIR [--github-output F]
    python rust/ci/real_codex_hooks.py run --codex BIN --native BIN --checkout DIR --work DIR \
        --leg L --version V --result FILE

Exit codes: 0 passed; 1 the hook test failed (a real finding); 2 it could
not run (a download, the registry, the runner): .github/workflows/
codex-hooks.yml and the CI headroom check tell the two apart.
"""
from __future__ import annotations

import argparse
import base64
import collections
import hashlib
import http.server
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import threading
import time
import tomllib
import uuid
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# --- Which Codex -----------------------------------------------------------------

# The pinned leg's exact release and each platform tarball's sha512, copied
# from the registry's dist.integrity on 11 December 2026 and checked against
# the downloaded bytes on the Windows dev VM and a Linux dev box. A pin
# change edits both together (rust/ci/test_real_codex_hooks.py checks).
PINNED = "0.177.1"
INTEGRITY = {
    ("0.177.1", "linux-x64"): "sha512-Mc+UOWLJuphmX1b19+VbfEF1nGslYIhrI5Rpn69LRFDmadZiC3GyfcV76y7VbT/7mh8/Kvkz9RRvtkceho5VGQ==",
    ("0.177.1", "win32-x64"): "sha512-o/nWFQg8XjCLOZh+VU4iISUlZcosDO1kxY3e58Jr7ZCzXi5NH8num7XjAUudzPsXtXOPTl1HPmzhmGMU9VrYmg==",
}
# npm platform, the Rust target triple of the native binary inside, its name.
PLATFORMS = {
    "linux": ("linux-x64", "x86_64-unknown-linux-musl", "codex"),
    "windows": ("win32-x64", "x86_64-pc-windows-msvc", "codex.exe"),
}
REGISTRY = "https://registry.npmjs.org/@openai/codex"
RELEASE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")
# The 0.177.1 tarballs are 150-170 MB; a release several times that is not
# one we recognise.
TARBALL_BYTES = 600 * 1024 * 1024
LEGS = ("pinned", "newest")
SYSTEMS = ("ubuntu-latest", "windows-latest")
MAX_ITERATIONS = 20

PASSED, FAILED, COULD_NOT_RUN = 0, 1, 2


def platform_key() -> str:
    if sys.platform.startswith("linux"):
        return "linux"
    if os.name == "nt":
        return "windows"
    raise CouldNotRun("start", "a Linux or Windows runner", f"platform {sys.platform}")


# --- Outcomes --------------------------------------------------------------------

class Outcome(Exception):
    exit_code = FAILED
    outcome = "failed"

    def __init__(self, step: str, expected: str, got: str):
        super().__init__(f"{step}: expected {expected}; got {got}")
        self.step, self.expected, self.got = step, expected, got


class Failed(Outcome):
    """The hooks, the installer or doctor did something other than expected."""


class CouldNotRun(Outcome):
    """The scenario could not start: a download, the registry or the runner."""
    exit_code = COULD_NOT_RUN
    outcome = "could-not-run"


def message(leg: str, version: str, system: str, error: Outcome) -> str:
    """One line that names the leg, the Codex version, the OS, the step and
    the line it expected: what the job log, the result file and the issue
    show."""
    kind = "could not run" if isinstance(error, CouldNotRun) else "failed"
    return (f"Real Codex hooks {kind}: {leg} Codex {version or 'unknown'} on {system}: "
            f"step {error.step}: expected {error.expected}; got {error.got}")


def short(text: str, limit: int = 300) -> str:
    text = " ".join(str(text).split())
    return text if len(text) <= limit else text[:limit - 3] + "..."


# --- plan ------------------------------------------------------------------------

def plan(event: str, leg: str, system: str, iterations: int) -> dict:
    """The hooks job's matrix axes: every leg on both OSes once a night; a manual
    dispatch picks a leg, an OS and up to MAX_ITERATIONS iterations (the
    20-run rule on windows-latest)."""
    if event == "schedule":
        leg, system, iterations = "both", "both", 1
    elif event != "workflow_dispatch":
        raise SystemExit(f"plan: event {event!r} is neither schedule nor workflow_dispatch")
    if leg not in ("both", *LEGS):
        raise SystemExit(f"plan: leg {leg!r} is not both, pinned or newest")
    if system not in ("both", *SYSTEMS):
        raise SystemExit(f"plan: os {system!r} is not both, ubuntu-latest or windows-latest")
    if not 1 <= iterations <= MAX_ITERATIONS:
        raise SystemExit(f"plan: iterations must be 1 to {MAX_ITERATIONS}, not {iterations}")
    # Three axes, not one whole-matrix expression: rust/ci/ci_budget.py
    # (and so the CI headroom check) reads an axis given by an expression as
    # one unknown value, and cannot read a matrix that is one.
    return {"legs": list(LEGS if leg == "both" else (leg,)),
            "systems": list(SYSTEMS if system == "both" else (system,)),
            "iterations": list(range(1, iterations + 1))}


# --- fetch -----------------------------------------------------------------------

def http_get(url: str, *, accept: str = "application/json", limit: int, attempts: int = 3) -> bytes:
    """GET with a few retries: a registry hiccup is CouldNotRun, never a
    hook failure."""
    last = ""
    for attempt in range(attempts):
        try:
            request = urllib.request.Request(url, headers={"Accept": accept, "User-Agent": "real-codex-hooks"})
            with urllib.request.urlopen(request, timeout=120) as response:
                data = response.read(limit + 1)
            if len(data) > limit:
                raise CouldNotRun("fetch", f"at most {limit} bytes from {url}", "more")
            return data
        except CouldNotRun:
            raise
        except Exception as error:  # noqa: BLE001 - every network error is a could-not-run
            last = short(f"{type(error).__name__}: {error}", 200)
            time.sleep(5 * (attempt + 1))
    raise CouldNotRun("fetch", f"a response from {url}", last)


def newest_release(platform: str) -> str:
    """The registry's latest release, refusing anything but a plain release
    whose platform tag agrees with it."""
    meta = json.loads(http_get(REGISTRY, accept="application/vnd.npm.install-v1+json", limit=64 * 1024 * 1024))
    tags = meta.get("dist-tags") or {}
    latest = tags.get("latest")
    if not isinstance(latest, str) or not RELEASE.match(latest):
        raise CouldNotRun("fetch", "dist-tags.latest to be a release like 0.177.1", repr(latest))
    if tags.get(platform) != f"{latest}-{platform}":
        raise CouldNotRun("fetch", f"dist-tags.{platform} {latest}-{platform}", repr(tags.get(platform)))
    return latest


def tarball_url(version: str, platform: str) -> str:
    return f"{REGISTRY}/-/codex-{version}-{platform}.tgz"


def registry_integrity(version: str, platform: str) -> str:
    doc = json.loads(http_get(f"{REGISTRY}/{version}-{platform}", limit=1024 * 1024))
    dist = doc.get("dist") or {}
    if dist.get("tarball") != tarball_url(version, platform):
        raise CouldNotRun("fetch", f"the tarball at {tarball_url(version, platform)}", repr(dist.get("tarball")))
    integrity = dist.get("integrity")
    if not isinstance(integrity, str) or not integrity.startswith("sha512-"):
        raise CouldNotRun("fetch", "a sha512 integrity", repr(integrity))
    return integrity


def sha512_integrity(data: bytes) -> str:
    return "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode("ascii")


def safe_extract(archive: Path, dest: Path) -> None:
    """Extract regular files and directories only, all under dest."""
    base = dest.resolve()
    with tarfile.open(archive, "r:gz") as bundle:
        members = bundle.getmembers()
        for member in members:
            target = (base / member.name).resolve()
            if not (member.isfile() or member.isdir()) or (target != base and base not in target.parents):
                raise CouldNotRun("fetch", "a tarball of plain files under package/", f"member {member.name!r}")
        kwargs = {"filter": "data"} if hasattr(tarfile, "data_filter") else {}
        bundle.extractall(base, members=members, **kwargs)


def fetch(leg: str, dest: Path) -> dict:
    """Download the leg's Codex, check its sha512 and extract it. Returns the
    outputs: version, same (the newest leg equals the pinned one, a pass with
    nothing more to run) and codex (the binary's path)."""
    platform, triple, name = PLATFORMS[platform_key()]
    if leg == "pinned":
        version = PINNED
        expected = INTEGRITY.get((version, platform))
        if expected is None:
            raise CouldNotRun("fetch", f"a pinned integrity for {version} {platform}", "none in INTEGRITY")
    elif leg == "newest":
        version = newest_release(platform)
        if version == PINNED:
            return {"version": version, "same": "true", "codex": ""}
        expected = registry_integrity(version, platform)
    else:
        raise SystemExit(f"fetch: leg {leg!r} is not pinned or newest")
    data = http_get(tarball_url(version, platform), accept="application/octet-stream", limit=TARBALL_BYTES)
    got = sha512_integrity(data)
    if got != expected:
        # A pinned mismatch is the registry serving other bytes for a release
        # we checked: never run them.
        raise CouldNotRun("fetch", f"{platform} {version} with {expected}", got)
    dest.mkdir(parents=True, exist_ok=True)
    archive = dest / f"codex-{version}-{platform}.tgz"
    archive.write_bytes(data)
    unpacked = dest / f"codex-{version}"
    safe_extract(archive, unpacked)
    archive.unlink()
    codex = unpacked / "package" / "vendor" / triple / "bin" / name
    if not codex.is_file():
        raise CouldNotRun("fetch", f"package/vendor/{triple}/bin/{name} in the tarball", "no such file")
    if os.name != "nt":
        codex.chmod(0o755)
    return {"version": version, "same": "false", "codex": str(codex)}


# --- The loopback stubs -----------------------------------------------------------

# What doctor reads from /health (rust/shim/src/cli/doctor/mod.rs): status
# (the daemon is up), version, auth (whether a bearer is required) and
# hooks_digest (the daemon's digest of the plugin's hook scripts, which
# doctor needs before it reports codex_hooks at all). The daemon's real
# body carries more; test_real_codex_hooks.py checks these keys against the
# committed /health golden (rust/daemon/harness/goldens/config.json).
HEALTH_FIELDS = ("status", "version", "auth", "hooks_digest")
# doctor's other calls: two MCP requests and the episode it opens and ends.
# The stub answers them 404, which doctor reports in its own error field.
HEALTH_EXPECTED = {("GET", "/health"), ("POST", "/mcp"), ("POST", "/api/episode/end")}
# Codex's only call to the model provider configured below.
MODEL_EXPECTED = {("POST", "/v1/responses")}
# The daemon the hooks and the installer see: a loopback stub that answers
# 503 to everything, so no daemon is there and the hooks learn it at once.
# (A closed port costs about 2 s per connect on Windows, which pushed a
# 5-second UserPromptSubmit handler over its budget; issue #2330.) An
# accepted gap: the hooks' refused-connection path is not covered here, and
# on both platforms their context text under 503 matched the closed-port
# text when measured. What
# they ask it, per step, is recorded below and checked against this set.
# Measured on a Linux dev box and the Windows dev VM, 12 December 2026,
# identical on both: the installer polls /health; an approved turn's hooks
# ask one endpoint each and end their session.
HOOKS_DAEMON_EXPECTED = {("GET", "/health"), ("GET", "/api/hook/session-start"), ("GET", "/api/hook/memory-policy"),
                         ("GET", "/api/hook/coordination-start"), ("GET", "/api/hook/memory-changes"),
                         ("POST", "/api/hook/session-end")}
# What an approved turn must ask: one call per hook that reads the daemon
# (session-start.sh, its memory-policy mode, coordination-start.sh, and
# user-prompt-submit.sh, or lifecycle.ps1 for each on Windows). This is the
# evidence that each of them ran and reached the daemon, which a closed
# port could not give.
TURN_CALLS = {("GET", "/api/hook/session-start"), ("GET", "/api/hook/memory-policy"),
              ("GET", "/api/hook/coordination-start"), ("GET", "/api/hook/memory-changes")}
INSTALLER_CALLS = {("GET", "/health")}
HOOKS_DAEMON_REFUSAL = {"error": "real-codex-hooks stub daemon: unavailable"}
MODEL_REFUSAL = "real-codex-hooks stub model: no model here"

# The daemon's hooks digest, which doctor compares with the installed copy:
# every script in this order, CRLF read as LF (rust/daemon/src/health.rs
# HOOK_SCRIPTS and hooks_digest).
DIGEST_SCRIPTS = ("lifecycle.ps1", "session-start.sh", "user-prompt-submit.sh", "coordination-start.sh",
                  "coordination-prompt.sh", "session-end.sh", "stop-wake.sh", "subagent-board-guard.sh",
                  "subagent-board.sh")


def hooks_digest(hooks: Path) -> str:
    digest = hashlib.sha256()
    for name in DIGEST_SCRIPTS:
        digest.update(name.encode())
        digest.update(b"\0")
        digest.update((hooks / name).read_bytes().replace(b"\r\n", b"\n"))
        digest.update(b"\0")
    return digest.hexdigest()


def health_body(version: str, digest: str) -> dict:
    return {"status": "ok", "version": version, "auth": False, "hooks_digest": digest}


def unexpected(requests: list, expected: set) -> list:
    """The (method, path) pairs a stub was sent that it does not expect."""
    return sorted({request for request in requests if request not in expected})


class Stub:
    """A loopback HTTP server on an ephemeral port that records every request."""

    def __init__(self, name: str, expected: set, respond):
        self.name, self.expected, self.requests, self.agents = name, expected, [], []
        stub = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def handle_one(self):
                path = self.path.split("?", 1)[0]
                stub.requests.append((self.command, path))
                stub.agents.append(self.headers.get("User-Agent") or "")
                length = int(self.headers.get("Content-Length") or 0)
                if length:
                    self.rfile.read(min(length, 16 * 1024 * 1024))
                status, body = respond(self.command, path)
                payload = json.dumps(body).encode() if body is not None else b""
                self.send_response(status)
                if payload:
                    self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = do_HEAD = do_OPTIONS = handle_one

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def unexpected(self) -> list:
        return unexpected(self.requests, self.expected)

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


# --- Reading what Codex did -------------------------------------------------------

def hook_lines(text: str) -> collections.Counter:
    """`codex exec` prints `hook: <Event>` when a handler starts and
    `hook: <Event> Completed|Failed` when it ends; never-approved hooks print
    nothing (Codex 0.177.1)."""
    return collections.Counter(line.rstrip() for line in text.splitlines() if line.startswith("hook:"))


def handlers(hooks_json: Path) -> dict[str, int]:
    """How many handlers each event has in the plugin's hooks.json."""
    declared = json.loads(hooks_json.read_text(encoding="utf-8"))["hooks"]
    return {event: sum(len(group.get("hooks") or []) for group in groups) for event, groups in declared.items()}


# The hooks.json events Codex 0.177.1 runs and asks to approve; StopFailure
# is Claude Code's alone (Codex lists 11 of the plugin's 12 handlers, Linux
# dev box, 12 December 2026). A Codex that starts running another event
# fails step 4 here, by design: someone should read what it now runs.
CODEX_EVENTS = frozenset({"SessionStart", "UserPromptSubmit", "PreToolUse", "Stop", "SessionEnd",
                          "SubagentStart", "SubagentStop"})


def expected_lines(counts: dict[str, int], end: str | None) -> collections.Counter:
    """A turn runs SessionStart, then UserPromptSubmit; the refused model
    ends it before any other event."""
    if end is None:
        return collections.Counter()
    found = collections.Counter()
    for event in ("SessionStart", "UserPromptSubmit"):
        found[f"hook: {event}"] = counts[event]
        found[f"hook: {event} {end}"] = counts[event]
    return found


def hook_contexts(rollout_text: str) -> list[str]:
    """The developer messages a hook added to the session record: Codex marks
    them hooks.additional_context with hook provenance."""
    found = []

    def walk(node):
        if isinstance(node, dict):
            meta = node.get("internal_chat_message_metadata_passthrough") or {}
            if node.get("role") == "developer" and "hooks.additional_context" in (meta.get("content_item_kinds") or []):
                found.extend(item.get("text", "") for item in node.get("content") or []
                             if isinstance(item, dict) and item.get("type") == "input_text")
                return
            for value in node.values():
                walk(value)
        elif isinstance(node, list):
            for value in node:
                walk(value)

    for line in rollout_text.splitlines():
        if line.strip():
            try:
                walk(json.loads(line))
            except json.JSONDecodeError:
                continue
    return found


def last_json(text: str) -> dict | None:
    """The last JSON object a command printed on a line of its own."""
    for line in reversed(text.splitlines()):
        line = line.strip()
        if line.startswith("{"):
            try:
                value = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(value, dict):
                return value
    return None


def first_json(text: str) -> dict | None:
    start = text.find("{")
    if start < 0:
        return None
    try:
        value, _ = json.JSONDecoder().raw_decode(text[start:])
    except json.JSONDecodeError:
        return None
    return value if isinstance(value, dict) else None


# The installer's exact outcome with no daemon (issue #2325 lists the
# installer's own verify path as real-Codex coverage still missing): it
# writes the approval, then its verify step finds no daemon.
INSTALLER_OUTCOME = {
    "source": "plugin",
    "status": "unavailable",
    "recovery": "The memory daemon is not ready. Start it, check its URL and authentication, then rerun the installer.",
}
DOCTOR_CURRENT = "current"
# doctor's plugin-contents cause: Codex approved an earlier copy's files.
STALE_FILE = re.compile(
    r"^needs-approval: by the plugin's files, Codex approved the PseudoLife [A-Za-z, ]+ hooks for an "
    r"earlier copy of the plugin and refuses to run them until they are approved again ")
STALE_RUNTIME = "needs-approval: "


# --- The scenario -----------------------------------------------------------------

@dataclass
class Scenario:
    codex: Path
    native: Path
    checkout: Path
    work: Path
    leg: str
    version: str
    timeouts: dict = field(default_factory=lambda: {"codex": 120, "turn": 150, "installer": 300, "doctor": 120})

    def __post_init__(self):
        self.logs = self.work / "logs"
        # A name only this run has: every hook's command line holds it (the
        # installed plugin copy lives under it), which is how a hook that
        # outlives its turn is found and stopped (sweep_leftovers).
        self.scratch = self.work / f"scratch-{uuid.uuid4().hex[:12]}"
        self.swept: list[str] = []
        self.home = self.scratch / "home"
        self.codex_home = self.scratch / "codex-home"
        self.cwd = self.scratch / "cwd"
        self.counter = 0
        self.stubs: list[Stub] = []
        # Each step's new requests per stub, kept in logs/requests.json.
        self.seen: list[dict] = []
        self.marks: dict[str, int] = {}

    # -- setup

    def prepare(self) -> None:
        if self.work.exists():
            remove_tree(self.work)
        for directory in (self.logs, self.home, self.codex_home, self.cwd, self.scratch / "tmp",
                          self.home / "AppData" / "Local", self.home / "AppData" / "Roaming",
                          self.home / ".config", self.home / ".local" / "share", self.home / ".local" / "state",
                          self.home / ".cache"):
            directory.mkdir(parents=True, exist_ok=True)
        plugin = self.checkout / "plugin"
        self.counts = handlers(plugin / "hooks" / "hooks.json")
        self.release = json.loads((plugin / "release.json").read_text(encoding="utf-8"))["version"]
        digest = hooks_digest(plugin / "hooks")

        def model(method, path):
            return 400, {"error": {"message": MODEL_REFUSAL, "type": "invalid_request_error", "code": "stub"}}

        def daemon(method, path):
            if (method, path) == ("GET", "/health"):
                return 200, health_body(self.release, digest)
            return 404, None

        self.model = Stub("model", MODEL_EXPECTED, model)
        self.daemon = Stub("daemon", HEALTH_EXPECTED, daemon)
        self.offline = Stub("hooks daemon", HOOKS_DAEMON_EXPECTED, lambda method, path: (503, HOOKS_DAEMON_REFUSAL))
        self.stubs = [self.model, self.daemon, self.offline]
        self.dead = self.offline.url
        (self.codex_home / "config.toml").write_text(
            'model = "gpt-5.5"\n'
            'model_provider = "stub"\n\n'
            "[model_providers.stub]\n"
            'name = "loopback stub that refuses every request"\n'
            f'base_url = "{self.model.url}/v1"\n'
            'wire_api = "responses"\n'
            "request_max_retries = 0\n"
            "stream_max_retries = 0\n", encoding="utf-8")
        self.env = scratch_environment(os.environ, self)

    def close(self, failed: bool = False) -> None:
        for stub in self.stubs:
            stub.close()
        self.swept = sweep_leftovers(str(self.scratch))
        if self.logs.is_dir():
            (self.logs / "requests.json").write_text(json.dumps(self.seen, indent=1) + "\n", encoding="utf-8")
        config = self.codex_home / "config.toml"
        if config.is_file() and self.logs.is_dir():
            # Codex's approval state, for whoever reads a failure.
            shutil.copyfile(config, self.logs / "codex-config.toml")
        if failed and self.logs.is_dir():
            # Codex's session records (what context reached each turn) and
            # its log directory if it wrote one. Codex 0.177.1 records no
            # per-handler outcome in either, and `codex exec` writes no log
            # directory (Windows dev VM, 12 December 2026): which handler
            # failed is not recorded anywhere a run can keep.
            for name in ("log", "sessions"):
                source = self.codex_home / name
                if source.is_dir():
                    shutil.copytree(source, self.logs / f"codex-{name}", dirs_exist_ok=True)
        if self.scratch.exists():
            remove_tree(self.scratch)

    # -- processes

    def run(self, label: str, argv: list, *, env: dict | None = None, timeout: int) -> tuple[int | None, str]:
        """Run one command in its own process group, stopped by its own tree
        on a timeout; returns (exit code or None on a timeout, output)."""
        self.counter += 1
        log = self.logs / f"{self.counter:02d}-{label}.log"
        options = ({"creationflags": subprocess.CREATE_NEW_PROCESS_GROUP} if os.name == "nt"
                   else {"start_new_session": True})
        started = time.monotonic()
        process = subprocess.Popen([str(arg) for arg in argv], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                   stderr=subprocess.STDOUT, env=env or self.env, cwd=self.cwd, **options)
        try:
            out, _ = process.communicate(timeout=timeout)
            code = process.returncode
        except subprocess.TimeoutExpired:
            stop_tree(process)
            out, _ = process.communicate()
            code = None
        finally:
            sweep_group(process)
        text = out.decode("utf-8", "replace")
        log.write_text(f"$ {' '.join(str(a) for a in argv)}\n# exit {code}, {time.monotonic() - started:.1f}s\n{text}",
                       encoding="utf-8")
        print(f"[{label}] exit {code} in {time.monotonic() - started:.1f}s", flush=True)
        return code, text

    def audit(self, step: str) -> dict:
        """Fail on any request a stub does not expect; record and return
        this step's new requests per stub."""
        new = {}
        for stub in self.stubs:
            start = self.marks.get(stub.name, 0)
            new[stub.name] = list(stub.requests[start:])
            agents = sorted(set(getattr(stub, "agents", [])[start:]))
            self.marks[stub.name] = len(stub.requests)
            self.seen.append({"step": step, "stub": stub.name, "requests": new[stub.name], "agents": agents})
        for stub in self.stubs:
            wrong = stub.unexpected()
            if wrong:
                raise Failed(step, f"only {sorted(stub.expected)} at the {stub.name} stub",
                             ", ".join(f"{m} {p}" for m, p in wrong))
        return new

    # -- steps

    def start(self) -> None:
        step = "1 start Codex"
        code, text = self.run("codex-version", [self.codex, "--version"], timeout=self.timeouts["codex"])
        if code != 0 or self.version not in text.split():
            raise CouldNotRun(step, f"`codex --version` to print {self.version}", short(f"exit {code}: {text}"))
        code, text = self.run("native-version", [self.native, "version"], timeout=self.timeouts["codex"])
        if code != 0 or not text.startswith("pseudolife-mcp "):
            raise CouldNotRun(step, "`pseudolife-stdio version` to print pseudolife-mcp <version>",
                              short(f"exit {code}: {text}"))

    def install(self) -> None:
        step = "2 install the plugin"
        for label, argv in (("marketplace-add", [self.codex, "plugin", "marketplace", "add", self.checkout]),
                            ("plugin-add", [self.codex, "plugin", "add", "pseudolife-memory@pseudolife-mcp", "--json"])):
            code, text = self.run(label, argv, timeout=self.timeouts["codex"])
            if code != 0:
                raise Failed(step, f"`codex {' '.join(str(a) for a in argv[1:3])}` to exit 0",
                             short(f"exit {code}: {text}"))
        self.copy = self.codex_home / "plugins" / "cache" / "pseudolife-mcp" / "pseudolife-memory" / "local"
        for name in ("release.json", "hooks/hooks.json", ".claude-plugin/plugin.json"):
            if not (self.copy / name).is_file():
                raise Failed(step, f"the installed copy to hold {name}",
                             f"no {name} under {self.copy.relative_to(self.codex_home).as_posix()}")

    def rollouts(self) -> set[Path]:
        sessions = self.codex_home / "sessions"
        return set(sessions.rglob("rollout-*.jsonl")) if sessions.exists() else set()

    def turn(self, step: str, label: str, end: str | None, contexts: int) -> None:
        """One `codex exec` turn; the model stub refuses it, so it ends after
        the start-of-turn hooks. `end` is the word every handler must end
        with (Completed, Failed), or None for no hook at all."""
        before, asked = self.rollouts(), len(self.model.requests)
        code, text = self.run(label, [self.codex, "exec", "--skip-git-repo-check", "-s", "read-only",
                                      "-c", 'approval_policy="never"', "say hi"], timeout=self.timeouts["turn"])
        if code is None:
            raise Failed(step, f"the turn to end within {self.timeouts['turn']}s", "a timeout")
        if MODEL_REFUSAL not in text or len(self.model.requests) == asked:
            # Codex never reached the model: it did not start a turn, so a
            # missing hook line would prove nothing.
            raise Failed(step, "Codex to start a turn and reach the model stub",
                         short(f"exit {code}, {len(self.model.requests) - asked} model requests: {text}"))
        got = hook_lines(text)
        want = expected_lines(self.counts, end)
        if got != want:
            raise Failed(step, f"hook lines {dict(sorted(want.items())) or 'none'}",
                         str(dict(sorted(got.items())) or "none"))
        new = sorted(self.rollouts() - before)
        if len(new) != 1:
            raise Failed(step, "one new session record", f"{len(new)}")
        found = hook_contexts(new[0].read_text(encoding="utf-8", errors="replace"))
        if len(found) != contexts:
            raise Failed(step, f"{contexts} hook context(s) in the session record", f"{len(found)}: {short(found)}")
        self.seen.append({"step": step, "contexts": found})
        for text in found:
            # The hook's own words: whichever script this OS runs wrote it.
            if not text.startswith("Pseudolife-MCP: ") or not self.in_plugin_hooks(text):
                raise Failed(step, "the context to be a PseudoLife hook's own text", short(text))
        asked = set(self.audit(step)[self.offline.name])
        if end == "Completed" and not TURN_CALLS <= asked:
            raise Failed(step, f"the hooks to ask the daemon {sorted(TURN_CALLS)}",
                         f"{sorted(asked) or 'nothing'}: missing {sorted(TURN_CALLS - asked)}")
        if end != "Completed" and asked:
            # Hooks that did not run asked nothing.
            raise Failed(step, "no request at the hooks daemon stub", str(sorted(asked)))

    def in_plugin_hooks(self, text: str) -> bool:
        return any(text in path.read_text(encoding="utf-8", errors="replace")
                   for path in (self.copy / "hooks").iterdir() if path.is_file())

    def approve(self, step: str, label: str) -> None:
        env = dict(self.env, CODEX_CLI_PATH=str(self.codex))
        code, text = self.run(label, [self.native, "installer", "codex-hooks", "--checkout", self.checkout,
                                      "--source", "plugin", "--trust", "yes", "--instructions", "skip",
                                      "--non-interactive"], env=env, timeout=self.timeouts["installer"])
        report = last_json(text) or {}
        got = {key: report.get(key) for key in INSTALLER_OUTCOME}
        if code != 1 or got != INSTALLER_OUTCOME:
            raise Failed(step, f"exit 1 with {INSTALLER_OUTCOME}", short(f"exit {code} with {got}"))
        trusted = self.trusted()
        want = sum(count for event, count in self.counts.items() if event in CODEX_EVENTS)
        if len(trusted) != want:
            raise Failed(step, f"{want} approved PseudoLife handlers in config.toml (the hooks.json handlers "
                               f"of the events Codex runs: {', '.join(sorted(CODEX_EVENTS))})",
                         f"{len(trusted)}: {short(', '.join(trusted), 200)}")
        asked = set(self.audit(step)[self.offline.name])
        if asked != INSTALLER_CALLS:
            raise Failed(step, f"the installer to ask the daemon {sorted(INSTALLER_CALLS)} only",
                         str(sorted(asked) or "nothing"))

    def trusted(self) -> list[str]:
        """The hooks.state entries for the plugin's handlers that carry both
        hashes Codex 0.164 and later check."""
        config = tomllib.loads((self.codex_home / "config.toml").read_text(encoding="utf-8"))
        state = (config.get("hooks") or {}).get("state") or {}
        return sorted(key for key, value in state.items()
                      if "pseudolife-memory@pseudolife-mcp" in key and isinstance(value, dict)
                      and str(value.get("trusted_hash", "")).startswith("sha256:")
                      and str(value.get("trusted_content_hash", "")).startswith("sha256:"))

    def doctor(self, step: str, label: str, *, ask_codex: bool) -> str:
        """doctor's codex_hooks line. The file form (no Codex to ask) compares
        the hash Codex stored with our bundle_hash of the installed copy;
        the runtime form asks Codex's hooks/list."""
        env = dict(self.env, PSEUDOLIFE_MCP_DAEMON_URL=self.daemon.url)
        env["PATH"] = path_without_codex(env.get("PATH", ""))
        if ask_codex:
            env["PSEUDOLIFE_CODEX_BIN"] = str(self.codex)
        code, text = self.run(label, [self.native, "doctor", "--host", "codex"], env=env,
                              timeout=self.timeouts["doctor"])
        report = first_json(text)
        if code is None or report is None or report.get("daemon_status") != "ok":
            raise Failed(step, "doctor to print its JSON report with daemon_status ok",
                         short(f"exit {code}: {text}"))
        line = report.get("codex_hooks")
        asked = self.audit(step)[self.offline.name]
        if asked:
            raise Failed(step, "doctor to ask only its own daemon stub", str(sorted(set(asked))))
        return line if isinstance(line, str) else repr(line)

    def change_copy(self) -> None:
        """What an update does to the installed copy: new file contents (the
        version in release.json, as a release bump writes it)."""
        step = "7 update the plugin copy"
        release = self.copy / "release.json"
        data = release.read_bytes()
        changed = data.replace(b'"version": "', b'"version": "9', 1)
        if changed == data:
            raise Failed(step, 'release.json to carry "version": "', short(data.decode("utf-8", "replace")))
        release.write_bytes(changed)

    def scenario(self) -> None:
        self.start()
        self.install()
        self.turn("3 turn before approval", "turn-unapproved", None, 0)
        self.approve("4 approve", "approve")
        self.turn("5 turn after approval", "turn-approved", "Completed", 1)
        for label, ask in (("doctor-file", False), ("doctor-codex", True)):
            line = self.doctor("6 doctor after approval", label, ask_codex=ask)
            if line != DOCTOR_CURRENT:
                which = "asking Codex" if ask else "from the files: our bundle_hash against the hash Codex stored"
                raise Failed("6 doctor after approval", f"codex_hooks current ({which})", short(line))
        self.change_copy()
        self.turn("8 turn after the update", "turn-stale", "Failed", 0)
        line = self.doctor("9 doctor after the update", "doctor-file-stale", ask_codex=False)
        if not STALE_FILE.match(line):
            raise Failed("9 doctor after the update", "needs-approval with the plugin-contents cause", short(line))
        line = self.doctor("9 doctor after the update", "doctor-codex-stale", ask_codex=True)
        if not line.startswith(STALE_RUNTIME):
            raise Failed("9 doctor after the update", "needs-approval from Codex", short(line))
        # The slot for #2321's flow: an update that approves the new copy
        # itself replaces step 10 here once it ships.
        self.approve("10 approve again", "approve-again")
        self.turn("11 turn after approving again", "turn-reapproved", "Completed", 1)
        for label, ask in (("doctor-file-again", False), ("doctor-codex-again", True)):
            line = self.doctor("12 doctor after approving again", label, ask_codex=ask)
            if line != DOCTOR_CURRENT:
                raise Failed("12 doctor after approving again", "codex_hooks current", short(line))


def scratch_environment(inherited, scenario: Scenario) -> dict:
    """The inherited environment minus anything that names a credential, a
    Codex or PseudoLife setting, the CI runner's own variables or a home,
    with every home pointing at scratch."""
    drop = re.compile(r"(?i)token|secret|key|password|passwd|credential|auth|cookie|session|"
                      r"pseudolife|codex|openai|anthropic|claude|^github_|^actions_|^runner_")
    homes = {"HOME", "USERPROFILE", "HOMEDRIVE", "HOMEPATH", "LOCALAPPDATA", "APPDATA", "XDG_CONFIG_HOME",
             "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR", "TEMP", "TMP", "TMPDIR"}
    env = {key: value for key, value in inherited.items() if not drop.search(key) and key.upper() not in homes}
    home, tmp = scenario.home, scenario.scratch / "tmp"
    env.update({
        "HOME": str(home), "USERPROFILE": str(home),
        "LOCALAPPDATA": str(home / "AppData" / "Local"), "APPDATA": str(home / "AppData" / "Roaming"),
        "XDG_CONFIG_HOME": str(home / ".config"), "XDG_DATA_HOME": str(home / ".local" / "share"),
        "XDG_STATE_HOME": str(home / ".local" / "state"), "XDG_CACHE_HOME": str(home / ".cache"),
        "TEMP": str(tmp), "TMP": str(tmp), "TMPDIR": str(tmp),
        "CODEX_HOME": str(scenario.codex_home),
        # The hooks and the installer see a daemon that answers 503.
        "PSEUDOLIFE_MCP_DAEMON_URL": scenario.dead,
        "NO_COLOR": "1",
    })
    return env


def path_without_codex(path: str) -> str:
    """PATH minus every directory holding a codex executable, so doctor's
    file form cannot find a Codex to ask."""
    names = ("codex", "codex.exe", "codex.cmd", "codex.bat", "codex.com")
    keep = [entry for entry in path.split(os.pathsep)
            if not any(os.path.isfile(os.path.join(entry.strip('"'), name)) for name in names)]
    return os.pathsep.join(keep)


def leftovers(marker: str) -> list[tuple[int, str]]:
    """(pid, command line) of every process whose command line holds this
    run's marker, other than this one."""
    found = []
    if os.name == "nt":
        # The marker travels in the environment, so the query's own command
        # line does not hold it.
        query = ("Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -and "
                 "$_.CommandLine.Contains($env:REAL_CODEX_HOOKS_MARKER) } | "
                 "ForEach-Object { \"$($_.ProcessId)`t$($_.CommandLine)\" }")
        done = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-Command", query], capture_output=True,
                              env=dict(os.environ, REAL_CODEX_HOOKS_MARKER=marker), timeout=60)
        for line in done.stdout.decode("utf-8", "replace").splitlines():
            pid, _, command = line.partition("\t")
            if pid.strip().isdigit():
                found.append((int(pid), command.strip()))
    else:
        for entry in Path("/proc").iterdir():
            if not entry.name.isdigit():
                continue
            try:
                command = (entry / "cmdline").read_bytes().replace(b"\0", b" ").decode("utf-8", "replace")
            except OSError:
                continue
            if marker in command:
                found.append((int(entry.name), command.strip()))
    return [(pid, command) for pid, command in found if pid != os.getpid()]


def sweep_leftovers(marker: str) -> list[str]:
    """Stop every process this run left behind, found by its marker (N5)."""
    swept = []
    for pid, command in leftovers(marker):
        if os.name == "nt":
            subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"], capture_output=True)
        else:
            import signal
            try:
                os.kill(pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                continue
        swept.append(f"{pid} {short(command, 160)}")
    for line in swept:
        print(f"stopped a process this run left behind: {line}", flush=True)
    return swept


def stop_tree(process: subprocess.Popen) -> None:
    if os.name == "nt":
        subprocess.run(["taskkill", "/PID", str(process.pid), "/T", "/F"], capture_output=True)
    else:
        sweep_group(process)


def sweep_group(process: subprocess.Popen) -> None:
    """Stop what is left of the process group this run started (its own
    session, so nothing else is in it). Windows has no group kill once the
    parent has exited; sweep_leftovers finds those by the run's marker."""
    if os.name != "nt":
        import signal
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass


def remove_tree(path: Path) -> None:
    def writable(func, target, _error):
        os.chmod(target, 0o700)
        func(target)
    shutil.rmtree(path, onerror=writable)


def run(options) -> int:
    system = os.environ.get("REAL_CODEX_HOOKS_OS") or sys.platform
    scenario = Scenario(Path(options.codex).resolve(), Path(options.native).resolve(),
                        Path(options.checkout).resolve(), Path(options.work).resolve(),
                        options.leg, options.version)
    result = {"leg": options.leg, "os": system, "codex_version": options.version}
    code = COULD_NOT_RUN
    try:
        try:
            scenario.prepare()
        except OSError as error:
            raise CouldNotRun("0 prepare", "a scratch home and two loopback stubs", short(str(error)))
        scenario.scenario()
        result.update(outcome="passed", message=f"Real Codex hooks passed: {options.leg} Codex {options.version} "
                                                f"on {system}: all 12 steps")
        code = PASSED
    except Outcome as error:
        line = message(options.leg, options.version, system, error)
        result.update(outcome=error.outcome, step=error.step, expected=error.expected, got=error.got, message=line)
        print(f"::error title=Real Codex hooks {error.outcome}::{line}", flush=True)
        code = error.exit_code
    finally:
        scenario.close(failed=code != PASSED)
    if scenario.swept:
        result["swept"] = scenario.swept
    print(result["message"], flush=True)
    if options.result:
        Path(options.result).parent.mkdir(parents=True, exist_ok=True)
        Path(options.result).write_text(json.dumps(result, indent=1) + "\n", encoding="utf-8")
    return code


def write_outputs(path: str | None, values: dict) -> None:
    lines = "".join(f"{key}={value}\n" for key, value in values.items())
    print(lines, end="")
    if path:
        with open(path, "a", encoding="utf-8") as out:
            out.write(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    p = commands.add_parser("plan", help="the hooks job's matrix")
    p.add_argument("--event", required=True)
    p.add_argument("--leg", default="both")
    p.add_argument("--os", dest="system", default="both")
    p.add_argument("--iterations", default="1")
    p.add_argument("--github-output")
    f = commands.add_parser("fetch", help="download and check the leg's Codex")
    f.add_argument("--leg", required=True, choices=LEGS)
    f.add_argument("--dest", required=True)
    f.add_argument("--github-output")
    r = commands.add_parser("run", help="run the scenario")
    for name in ("--codex", "--native", "--checkout", "--work", "--version"):
        r.add_argument(name, required=True)
    r.add_argument("--leg", required=True, choices=LEGS)
    r.add_argument("--result")
    options = parser.parse_args(argv)
    if options.command == "plan":
        try:
            iterations = int(options.iterations or "1")
        except ValueError:
            raise SystemExit(f"plan: iterations must be a whole number, not {options.iterations!r}")
        matrix = plan(options.event, options.leg or "both", options.system or "both", iterations)
        write_outputs(options.github_output, {key: json.dumps(value, separators=(",", ":"))
                                              for key, value in matrix.items()})
        return 0
    if options.command == "fetch":
        try:
            outputs = fetch(options.leg, Path(options.dest))
        except Outcome as error:
            line = message(options.leg, "", os.environ.get("REAL_CODEX_HOOKS_OS") or sys.platform, error)
            print(f"::error title=Real Codex hooks {error.outcome}::{line}", flush=True)
            return error.exit_code
        if outputs["same"] == "true":
            print(f"The newest Codex release is the pinned one ({PINNED}): the pinned leg tests it; "
                  "nothing more to run here.")
        write_outputs(options.github_output, outputs)
        return 0
    return run(options)


if __name__ == "__main__":
    sys.exit(main())
