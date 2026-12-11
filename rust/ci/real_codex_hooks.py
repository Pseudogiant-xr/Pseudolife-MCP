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
   no Codex to ask, doctor compares the stored hash with its own. The form
   with a Codex to ask cannot show that Codex answered (doctor prints the
   files' "current" when it cannot ask), only that Codex did not disagree;
7. change the installed plugin copy as an update would;
8. a turn: Codex refuses the stale approval (every handler Failed, no
   context) -- the negative control: if this passes, nothing above proved
   anything;
9. doctor reports needs-approval: from the files with the plugin-contents
   cause, and as Codex's own hooks/list answer (whose line the files'
   fallback cannot produce): the run's only proof that doctor reached Codex;
10. approve again: every handler's stored content hash changes;
11. a turn: the hooks run again; 12. doctor agrees, as in step 6.

A later step will cover #2321's flow (an update that approves the new
copy); it slots in after step 9 in place of step 10.

No request reaches a real bank, daemon or model. The Codex home, HOME, the
profile and XDG directories are scratch; Codex inherits only the variables
on an allowlist of what the OS, the shells and Codex need (no credential,
proxy, Codex or PseudoLife setting, or home), and loopback goes past any
proxy; the model
endpoint is a loopback stub that refuses every request, and the daemon URL
the hooks and installer see is a loopback stub that answers 503 to every
request (a refused connection is not covered: see HOOKS_DAEMON_EXPECTED).
doctor alone talks to a second loopback stub that answers /health (doctor
needs a healthy daemon with the plugin's hooks digest before it reports
codex_hooks). Each stub
records every request and the run fails on any path or method it does not
expect. What Codex asks of the internet on its own account is not
intercepted (it syncs its curated plugin marketplace from GitHub in
background git processes, which outlive their command and are swept). Every process starts in its own process group or session
and is stopped by its own tree on a timeout; whatever outlives its command
is stopped only once proven this run's (select_leftovers). --work is
created, or emptied only if this driver made it.

The newest leg runs unpinned Codex, so it runs only on a branch or a pull
request, never on the default branch (newest_refusal).

    python rust/ci/real_codex_hooks.py plan --event E [--leg L --os O --iterations N] \
        [--ref R --default-branch B] --github-output F
    python rust/ci/real_codex_hooks.py fetch --leg pinned|newest --dest DIR [--planned JSON --ref R \
        --default-branch B] [--github-output F]
    python rust/ci/real_codex_hooks.py run --codex BIN --native BIN --checkout DIR --work DIR \
        --leg L --version V --result FILE [--deadline UNIX_TIME]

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
# How a new Codex reaches the nightly: unpinned Codex never runs on the
# default branch (newest_refusal says why), so a newer release is tested
# first on the branch of the pull request that moves PINNED.
NEWEST_ROUTE = ("a new Codex reaches the nightly only by a pull request that moves PINNED (#2324), "
                "whose branch runs it by a dispatch of this workflow")
# Seconds the driver keeps, before --deadline, for its own cleanup (the
# workflow keeps the minute after --deadline for the artifact upload). After
# the scenario's deadline at most one command is still being stopped, so the
# waits that can follow it are: stop_tree's process query, the wait for the
# stopped command's output, then close's process query and its file work
# (2 x (20 + 5) + 15 + 20 = 85; rust/ci/test_real_codex_hooks.py checks).
CLEANUP_SECONDS = 90
# How long a stopped command's output may stay open before the driver stops
# waiting for it.
STOP_SECONDS = 15
# The Windows process query (pwsh and CIM): cut after this, then this long to
# be killed. It took 1 to 3 s on the Windows dev VM (12 December 2026).
SNAPSHOT_SECONDS = 20
KILL_SECONDS = 5
# What close may spend on files: the stubs, the kept logs, the scratch home.
FILES_SECONDS = 20
# Marks a --work directory this driver made: the only kind it empties.
WORK_MARK = ".real-codex-hooks-work"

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

def newest_refusal(ref: str, default_branch: str) -> str | None:
    """Why the newest leg may not run on this ref, or None when it may.

    Any process on a runner can write Actions caches in its run's scope
    (the runner's token is in reach; `permissions:` does not govern it), and
    the default branch's caches are restored by every branch. A branch's or
    a pull request's caches stay in its own scope (GitHub's "Restrictions
    for accessing a cache"). So unpinned code runs only on a ref this
    positively knows is a branch or a pull request other than the default
    branch; anything else, an unknown ref included, refuses."""
    if not ref:
        return "the run's ref is unknown"
    if not default_branch:
        return "the repository's default branch is unknown"
    if ref in (f"refs/heads/{default_branch}", "refs/heads/master"):
        return f"{ref} is the default branch"
    if re.fullmatch(r"refs/heads/[^\s]+", ref) or re.fullmatch(r"refs/pull/\d+/(merge|head)", ref):
        return None
    return f"{ref} is not a branch or a pull request"


def plan(event: str, leg: str, system: str, iterations: int, ref: str = "", default_branch: str = "") -> dict:
    """The hooks job's matrix axes: the pinned leg on both OSes once a night;
    a manual dispatch picks a leg, an OS and up to MAX_ITERATIONS iterations
    (the 20-run rule on windows-latest). The newest leg runs only where
    newest_refusal allows it: asked for alone elsewhere it refuses, and
    "both" drops it."""
    if event == "schedule":
        # The nightly runs on the default branch: pinned only.
        leg, system, iterations = "pinned", "both", 1
    elif event != "workflow_dispatch":
        raise SystemExit(f"plan: event {event!r} is neither schedule nor workflow_dispatch")
    if leg not in ("both", *LEGS):
        raise SystemExit(f"plan: leg {leg!r} is not both, pinned or newest")
    if system not in ("both", *SYSTEMS):
        raise SystemExit(f"plan: os {system!r} is not both, ubuntu-latest or windows-latest")
    if not 1 <= iterations <= MAX_ITERATIONS:
        raise SystemExit(f"plan: iterations must be 1 to {MAX_ITERATIONS}, not {iterations}")
    legs = LEGS if leg == "both" else (leg,)
    refusal = newest_refusal(ref, default_branch) if "newest" in legs else None
    if refusal and leg == "newest":
        raise SystemExit(f"plan: the newest leg does not run here: {refusal}; {NEWEST_ROUTE}")
    if refusal:
        legs = ("pinned",)
    # Three axes, not one whole-matrix expression: rust/ci/ci_budget.py
    # (and so the CI headroom check) reads an axis given by an expression as
    # one unknown value, and cannot read a matrix that is one.
    return {"legs": list(legs),
            "systems": list(SYSTEMS if system == "both" else (system,)),
            "iterations": list(range(1, iterations + 1))}


# --- fetch -----------------------------------------------------------------------

def http_get(url: str, *, accept: str = "application/json", limit: int, attempts: int = 3,
             timeout: int = 120) -> bytes:
    """GET with a few retries: a registry hiccup is CouldNotRun, never a
    hook failure."""
    last = ""
    for attempt in range(attempts):
        try:
            request = urllib.request.Request(url, headers={"Accept": accept, "User-Agent": "real-codex-hooks"})
            with urllib.request.urlopen(request, timeout=timeout) as response:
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


def newest_release(platforms, *, attempts: int = 3, timeout: int = 120) -> str:
    """The registry's latest release, refusing anything but a plain release
    whose tag for each of these npm platforms agrees with it. Metadata only:
    one bounded GET of the package document, nothing installed or run."""
    if isinstance(platforms, str):
        platforms = (platforms,)
    try:
        meta = json.loads(http_get(REGISTRY, accept="application/vnd.npm.install-v1+json", limit=64 * 1024 * 1024,
                                   attempts=attempts, timeout=timeout))
    except (ValueError, RecursionError) as error:
        raise CouldNotRun("fetch", "the registry's package document as JSON", short(str(error), 200))
    tags = (meta.get("dist-tags") if isinstance(meta, dict) else None) or {}
    latest = tags.get("latest") if isinstance(tags, dict) else None
    if not isinstance(latest, str) or not RELEASE.match(latest):
        raise CouldNotRun("fetch", "dist-tags.latest to be a release like 0.177.1", short(repr(latest), 120))
    for platform in platforms:
        if tags.get(platform) != f"{latest}-{platform}":
            raise CouldNotRun("fetch", f"dist-tags.{platform} {latest}-{platform}",
                              short(repr(tags.get(platform)), 120))
    return latest


def release_key(version: str) -> tuple[int, ...]:
    return tuple(int(part) for part in version.split("."))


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


def fetch(leg: str, dest: Path, *, planned=(), ref: str = "", default_branch: str = "") -> dict:
    """Download the leg's Codex, check its sha512 and extract it. Returns the
    outputs: version, same (the newest leg equals the pinned one and this
    run also plans the pinned leg, a pass with nothing more to run) and
    codex (the binary's path). The newest leg refuses where newest_refusal
    says it may not run."""
    platform, triple, name = PLATFORMS[platform_key()]
    if leg == "pinned":
        version = PINNED
        expected = INTEGRITY.get((version, platform))
        if expected is None:
            raise CouldNotRun("fetch", f"a pinned integrity for {version} {platform}", "none in INTEGRITY")
    elif leg == "newest":
        refusal = newest_refusal(ref, default_branch)
        if refusal:
            raise CouldNotRun("fetch", "a branch or pull-request run (unpinned Codex never runs on the default "
                                       "branch)", f"{refusal}; {NEWEST_ROUTE}")
        version = newest_release(platform)
        if version == PINNED and "pinned" in planned:
            return {"version": version, "same": "true", "codex": ""}
        # Not planned alongside (a newest-only dispatch): test it here, on
        # the pinned bytes when it is the pinned release.
        expected = (INTEGRITY.get((version, platform)) if version == PINNED else None) \
            or registry_integrity(version, platform)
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
# Codex's own answer through hooks/list (runtime_hook_line in
# rust/shim/src/cli/update/clients/codex.rs). When Codex cannot be asked,
# doctor falls back to the files' verdict, which also starts
# "needs-approval: ", so only this whole line proves Codex answered.
STALE_RUNTIME = ("needs-approval: Open /hooks in the Codex CLI or Settings > Hooks in the Codex app. "
                 "Review and trust the Pseudolife handlers, then start a new session.")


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
    # Unix time by which the scenario must have stopped (the job's bound
    # less CLEANUP_SECONDS); None for no bound beyond each command's.
    deadline: float | None = None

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
        self.step = "0 prepare"
        self.limit = ""
        self.cleanup_errors: list[str] = []
        # Every process this run started, kept so that on Windows its open
        # handle stops its PID being reused, and (pid, start time) for each,
        # from which leftovers() proves a child is this run's.
        self.processes: list[subprocess.Popen] = []
        self.roots: list[tuple[int, int]] = []

    # -- setup

    def prepare(self) -> None:
        claim_work(self.work)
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
        # Names only: which inherited variables Codex was given.
        (self.logs / "environment.txt").write_text("\n".join(sorted(self.env)) + "\n", encoding="utf-8")

    def close(self, failed: bool = False) -> None:
        """Best effort, each part on its own: a part that fails is recorded
        in cleanup_errors and the rest still runs, so cleanup never replaces
        the run's verdict."""
        def attempt(what, action):
            try:
                action()
            except Exception as error:  # noqa: BLE001 - recorded, never raised over the verdict
                self.cleanup_errors.append(short(f"{what}: {type(error).__name__}: {error}", 240))

        for stub in self.stubs:
            attempt(f"stop the {stub.name} stub", stub.close)
        attempt("stop what the run left behind",
                lambda: self.swept.extend(sweep_leftovers(str(self.scratch), self.roots)))
        attempt("keep the logs", lambda: self.keep_logs(failed))
        attempt("remove the scratch home", lambda: self.scratch.exists() and remove_tree(self.scratch))
        self.processes.clear()

    def keep_logs(self, failed: bool) -> None:
        if not self.logs.is_dir():
            return
        (self.logs / "requests.json").write_text(json.dumps(self.seen, indent=1) + "\n", encoding="utf-8")
        config = self.codex_home / "config.toml"
        if config.is_file():
            # Codex's approval state, for whoever reads a failure.
            shutil.copyfile(config, self.logs / "codex-config.toml")
        if failed:
            # Codex's session records (what context reached each turn) and
            # its log directory if it wrote one. Codex 0.177.1 records no
            # per-handler outcome in either, and `codex exec` writes no log
            # directory (Windows dev VM, 12 December 2026): which handler
            # failed is not recorded anywhere a run can keep.
            for name in ("log", "sessions"):
                source = self.codex_home / name
                if source.is_dir():
                    shutil.copytree(source, self.logs / f"codex-{name}", dirs_exist_ok=True)

    # -- processes

    def run(self, label: str, argv: list, *, env: dict | None = None, timeout: int) -> tuple[int | None, str]:
        """Run one command in its own process group, stopped by its own tree
        on a timeout; returns (exit code or None on a timeout, output). The
        timeout is cut to what the deadline leaves, and a command that runs
        out of what the deadline left could not run: the job's bound, not the
        command, decided it."""
        own = timeout
        timeout, capped = time_left(self.deadline, timeout, time.time(), self.step, label)
        self.limit = f"{timeout}s" + (" (all the job's deadline left)" if capped else "")
        self.counter += 1
        log = self.logs / f"{self.counter:02d}-{label}.log"
        options = ({"creationflags": subprocess.CREATE_NEW_PROCESS_GROUP} if os.name == "nt"
                   else {"start_new_session": True})
        started = time.monotonic()
        process = subprocess.Popen([str(arg) for arg in argv], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                   stderr=subprocess.STDOUT, env=env or self.env, cwd=self.cwd, **options)
        self.processes.append(process)
        # Only on Windows is the PID pinned (by the open handle) once the
        # command ends, so only there may its children be traced through it.
        created = process_started(process) if os.name == "nt" else None
        if created is not None:
            self.roots.append((process.pid, created))
        try:
            out, _ = process.communicate(timeout=timeout)
            code = process.returncode
        except subprocess.TimeoutExpired:
            self.stop_tree(process)
            try:
                out, _ = process.communicate(timeout=STOP_SECONDS)
            except subprocess.TimeoutExpired as late:
                # Something outside the stopped tree still holds the pipe.
                out = (late.output or b"") + f"\n[output still open {STOP_SECONDS}s after the stop]".encode()
            code = None
        if os.name != "nt":
            # Its process group is gone with its leader; what it left
            # behind still carries this run's marker in its environment.
            self.swept.extend(sweep_leftovers(str(self.scratch), self.roots))
        text = out.decode("utf-8", "replace")
        if code is None:
            text = f"[timed out after {self.limit}] {text}"
        log.write_text(f"$ {' '.join(str(a) for a in argv)}\n# exit {code}, {time.monotonic() - started:.1f}s\n{text}",
                       encoding="utf-8")
        print(f"[{label}] exit {code} in {time.monotonic() - started:.1f}s", flush=True)
        if code is None and capped:
            # Only what was seen: whatever came before used up the job's
            # time, and this command had not ended when the deadline came.
            raise CouldNotRun(self.step, f"{label} to finish within its own limit of {own}s",
                              f"cut by the job's deadline after {timeout}s: whether it was slow or hung is not known")
        return code, text

    def stop_tree(self, process: subprocess.Popen) -> None:
        """A timed-out command's tree, while its leader still runs: on Linux
        its process group (not reusable while the leader lives), then on both
        whatever is proven this run's, the leader and its children included
        (on Windows the leader is a root), then the leader by its own handle.
        Nothing is stopped by a parent PID alone."""
        if os.name != "nt":
            import signal
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
        try:
            self.swept.extend(sweep_leftovers(str(self.scratch), self.roots))
        except Exception as error:  # noqa: BLE001 - recorded; the leader is still stopped below
            self.cleanup_errors.append(short(f"stop {process.pid}'s tree: {type(error).__name__}: {error}", 240))
        try:
            process.kill()
        except OSError:
            pass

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
        self.step = step
        code, text = self.run("codex-version", [self.codex, "--version"], timeout=self.timeouts["codex"])
        if code != 0 or self.version not in text.split():
            raise CouldNotRun(step, f"`codex --version` to print {self.version}", short(f"exit {code}: {text}"))
        code, text = self.run("native-version", [self.native, "version"], timeout=self.timeouts["codex"])
        if code != 0 or not text.startswith("pseudolife-mcp "):
            raise CouldNotRun(step, "`pseudolife-stdio version` to print pseudolife-mcp <version>",
                              short(f"exit {code}: {text}"))

    def install(self) -> None:
        step = "2 install the plugin"
        self.step = step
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
        self.step = step
        before, asked = self.rollouts(), len(self.model.requests)
        code, text = self.run(label, [self.codex, "exec", "--skip-git-repo-check", "-s", "read-only",
                                      "-c", 'approval_policy="never"', "say hi"], timeout=self.timeouts["turn"])
        if code is None:
            raise Failed(step, f"the turn to end within {self.limit}", "a timeout")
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

    def approve(self, step: str, label: str, replaced: dict | None = None) -> dict:
        """Approve with the installer path; returns each approved handler's
        trusted_content_hash. `replaced` is an earlier approval's: then every
        handler's hash must have changed, since those entries are still in
        config.toml and an approval that wrote nothing would pass a count."""
        self.step = step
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
                         f"{len(trusted)}: {short(', '.join(sorted(trusted)), 200)}")
        if replaced is not None:
            if set(trusted) != set(replaced):
                raise Failed(step, "the same handlers approved as before",
                             short(f"new {sorted(set(trusted) - set(replaced))}, "
                                   f"gone {sorted(set(replaced) - set(trusted))}", 240))
            same = sorted(key for key in trusted if trusted[key] == replaced[key])
            if same:
                raise Failed(step, f"every one of the {len(trusted)} handlers' trusted_content_hash to change "
                                   "from step 4's", f"{len(same)} unchanged: {short(', '.join(same), 200)}")
        asked = set(self.audit(step)[self.offline.name])
        if asked != INSTALLER_CALLS:
            raise Failed(step, f"the installer to ask the daemon {sorted(INSTALLER_CALLS)} only",
                         str(sorted(asked) or "nothing"))
        return trusted

    def trusted(self) -> dict[str, str]:
        """The hooks.state entries for the plugin's handlers that carry both
        hashes Codex 0.164 and later check: key -> trusted_content_hash."""
        config = tomllib.loads((self.codex_home / "config.toml").read_text(encoding="utf-8"))
        state = (config.get("hooks") or {}).get("state") or {}
        return {key: str(value["trusted_content_hash"]) for key, value in state.items()
                if "pseudolife-memory@pseudolife-mcp" in key and isinstance(value, dict)
                and str(value.get("trusted_hash", "")).startswith("sha256:")
                and str(value.get("trusted_content_hash", "")).startswith("sha256:")}

    def doctor(self, step: str, label: str, *, ask_codex: bool) -> str:
        """doctor's codex_hooks line. The file form (no Codex to ask) compares
        the hash Codex stored with our bundle_hash of the installed copy;
        the runtime form asks Codex's hooks/list."""
        self.step = step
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
        self.step = step
        release = self.copy / "release.json"
        # Codex installs a local marketplace's plugin by copying it; were the
        # copy a link back to the checkout, this write would change the
        # checkout. Write only inside the scratch Codex home.
        home = self.codex_home.resolve()
        resolved = release.resolve()
        if not resolved.is_relative_to(home) or not self.copy.resolve().is_relative_to(home):
            raise Failed(step, "the installed copy's release.json inside the scratch Codex home", str(resolved))
        data = resolved.read_bytes()
        changed = data.replace(b'"version": "', b'"version": "9', 1)
        if changed == data:
            raise Failed(step, 'release.json to carry "version": "', short(data.decode("utf-8", "replace")))
        resolved.write_bytes(changed)

    def scenario(self) -> None:
        self.start()
        self.install()
        self.turn("3 turn before approval", "turn-unapproved", None, 0)
        first = self.approve("4 approve", "approve")
        self.turn("5 turn after approval", "turn-approved", "Completed", 1)
        self.doctor_current("6 doctor after approval", "")
        self.change_copy()
        self.turn("8 turn after the update", "turn-stale", "Failed", 0)
        line = self.doctor("9 doctor after the update", "doctor-file-stale", ask_codex=False)
        if not STALE_FILE.match(line):
            raise Failed("9 doctor after the update", "needs-approval with the plugin-contents cause", short(line))
        line = self.doctor("9 doctor after the update", "doctor-codex-stale", ask_codex=True)
        if line != STALE_RUNTIME:
            # Codex's own needs-approval answer, not the files' fallback.
            raise Failed("9 doctor after the update", f"Codex's own answer: {STALE_RUNTIME}", short(line))
        # The slot for #2321's flow: an update that approves the new copy
        # itself replaces step 10 here once it ships.
        self.approve("10 approve again", "approve-again", replaced=first)
        self.turn("11 turn after approving again", "turn-reapproved", "Completed", 1)
        self.doctor_current("12 doctor after approving again", "-again")

    def doctor_current(self, step: str, suffix: str) -> None:
        """doctor reports the hooks approved, read from the files and with a
        Codex to ask. The second cannot show that Codex answered: doctor
        prints the files' "current" whenever Codex cannot be asked, so it
        fails only when Codex answers otherwise. Step 9 shows doctor reaches
        Codex."""
        for label, ask, which in (
                (f"doctor-file{suffix}", False, "from the files: our bundle_hash against the hash Codex stored"),
                (f"doctor-codex{suffix}", True, "with a Codex doctor may ask, which fails only if Codex answers "
                                                "otherwise (step 9 alone shows doctor reached Codex)")):
            line = self.doctor(step, label, ask_codex=ask)
            if line != DOCTOR_CURRENT:
                raise Failed(step, f"codex_hooks current {which}", short(line))


# The only inherited variables Codex, its hooks and our installer and doctor
# are given: what the OS and its shells need to start programs. Everything
# else (a database URL, a token under any name, a desktop bus, a proxy, any
# Codex or PseudoLife setting, the runner's own variables) is dropped, since
# Codex is third-party code with internet access. On Windows names are
# matched without case, as Windows does; on Linux exactly.
INHERITED = {
    "posix": frozenset({"PATH", "LANG", "LANGUAGE", "LC_ALL", "LC_CTYPE", "LC_MESSAGES", "TERM", "TZ"}),
    "nt": frozenset({"PATH", "PATHEXT", "SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "COMSPEC", "OS",
                     "PROCESSOR_ARCHITECTURE", "PROCESSOR_IDENTIFIER", "PROCESSOR_LEVEL", "PROCESSOR_REVISION",
                     "NUMBER_OF_PROCESSORS", "PROGRAMFILES", "PROGRAMFILES(X86)", "PROGRAMW6432",
                     "COMMONPROGRAMFILES", "COMMONPROGRAMFILES(X86)", "COMMONPROGRAMW6432", "PROGRAMDATA",
                     "ALLUSERSPROFILE", "PUBLIC"}),
}
# What the driver sets: every home in scratch, and loopback past any proxy.
SCRATCH_VARIABLES = ("HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
                     "XDG_STATE_HOME", "XDG_CACHE_HOME", "TEMP", "TMP", "TMPDIR", "CODEX_HOME", "NO_COLOR",
                     "NO_PROXY", "no_proxy")


def scratch_environment(inherited, scenario: Scenario, *, nt: bool | None = None) -> dict:
    """The allowlisted inherited variables, with every home pointing at
    scratch and the hooks' daemon URL at the 503 stub."""
    nt = os.name == "nt" if nt is None else nt
    keep = INHERITED["nt" if nt else "posix"]
    env = {key: value for key, value in inherited.items() if (key.upper() if nt else key) in keep}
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
        # Every endpoint is loopback: no inherited proxy may sit in between.
        "NO_PROXY": "127.0.0.1,localhost", "no_proxy": "127.0.0.1,localhost",
    })
    return env


def path_without_codex(path: str) -> str:
    """PATH minus every directory holding a codex executable, so doctor's
    file form cannot find a Codex to ask."""
    names = ("codex", "codex.exe", "codex.cmd", "codex.bat", "codex.com")
    keep = [entry for entry in path.split(os.pathsep)
            if not any(os.path.isfile(os.path.join(entry.strip('"'), name)) for name in names)]
    return os.pathsep.join(keep)


def claim_work(work: Path) -> None:
    """Make --work this run's own: create it, or empty it only when this
    driver made it (it holds WORK_MARK). A directory that is not empty and
    not marked (a checkout, a home, the Codex download) is refused, never
    deleted."""
    if work.exists():
        if any(work.iterdir()) and not (work / WORK_MARK).is_file():
            raise CouldNotRun("0 prepare", f"--work to be missing, empty or made by this driver (holding {WORK_MARK})",
                              f"{work} holds other files")
        remove_tree(work)
    work.mkdir(parents=True)
    (work / WORK_MARK).write_text("Made by rust/ci/real_codex_hooks.py, which empties it on its next run.\n",
                                  encoding="utf-8")


def time_left(deadline: float | None, timeout: int, now: float, step: str, label: str) -> tuple[int, bool]:
    """(the command's timeout, whether the deadline cut it). Too little
    time left to start the command is a could-not-run: a slow build or
    runner ate the job's bound, which says nothing about the hooks."""
    if deadline is None:
        return timeout, False
    left = int(deadline - now)
    if left < 10:
        raise CouldNotRun(step, f"time before the job's bound to run {label}", f"{max(left, 0)}s left")
    return (left, True) if left < timeout else (timeout, False)


# --- Processes this run left behind ------------------------------------------------
# A process is stopped only when this run can prove it is its own (N5): its
# command line or (on Linux) its environment holds the run's unique scratch
# path, or (on Windows) its parent is such a process or one this run started
# and still holds open, and it started after that parent. The stop then
# rechecks the start time on the same handle that stops it, so a PID reused
# since the snapshot is never hit.

def process_started(process: subprocess.Popen) -> int | None:
    """A child's start time, in the units leftovers() reports: Windows
    FILETIME ticks, or Linux clock ticks since boot."""
    try:
        if os.name == "nt":
            return windows_started(int(process._handle))
        return linux_stat(process.pid)[1]
    except (OSError, ValueError, IndexError, AttributeError):
        return None


def linux_stat(pid: int) -> tuple[int, int]:
    """(parent pid, start time) from /proc/<pid>/stat."""
    fields = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8", errors="replace").rpartition(")")[2].split()
    return int(fields[1]), int(fields[19])


def windows_kernel():
    import ctypes
    from ctypes import wintypes
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.GetProcessTimes.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(wintypes.FILETIME)] * 4
    kernel.TerminateProcess.argtypes = [wintypes.HANDLE, wintypes.UINT]
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    return ctypes, wintypes, kernel


def windows_started(handle: int) -> int | None:
    ctypes, wintypes, kernel = windows_kernel()
    times = [wintypes.FILETIME() for _ in range(4)]
    if not kernel.GetProcessTimes(handle, *[ctypes.byref(t) for t in times]):
        return None
    return (times[0].dwHighDateTime << 32) | times[0].dwLowDateTime


def same_start(a: int, b: int) -> bool:
    """Windows reports a start time to the microsecond through CIM and to
    100 ns through GetProcessTimes; Linux's are exact."""
    if os.name == "nt":
        return abs(a // 10 - b // 10) <= 1
    return a == b


def select_leftovers(rows: list[dict], marker: str, roots, own: int) -> list[dict]:
    """The processes in a snapshot (pid, ppid, started, command, env) that
    are this run's: the marker in the command line or environment, or a
    child, started no earlier, of a process already proven this run's or of
    a root (a process this run started and holds open, so its PID has not
    been reused)."""
    alive = {row["pid"]: row for row in rows}
    proven = {pid: started for pid, started in roots}
    for row in rows:
        if marker in (row.get("command") or "") or marker in (row.get("env") or ""):
            proven[row["pid"]] = row["started"]
    # The driver never proves anything: its own children (a process query)
    # are not leftovers, whatever its command line holds.
    proven.pop(own, None)
    grew = True
    while grew:
        grew = False
        for row in rows:
            parent = proven.get(row["ppid"])
            if row["pid"] not in proven and row["pid"] != own and parent is not None and row["started"] >= parent:
                proven[row["pid"]] = row["started"]
                grew = True
    return [row for pid, row in alive.items()
            if pid in proven and pid != own and same_start(proven[pid], row["started"])]


def snapshot() -> list[dict]:
    rows = []
    if os.name == "nt":
        query = ("Get-CimInstance Win32_Process | ForEach-Object { [pscustomobject]@{ pid = [int]$_.ProcessId; "
                 "ppid = [int]$_.ParentProcessId; started = $(if ($_.CreationDate) { "
                 "$_.CreationDate.ToFileTimeUtc() } else { 0 }); command = [string]$_.CommandLine } } | "
                 "ConvertTo-Json -Compress")
        # Popen rather than subprocess.run, whose wait after a timeout's kill
        # has no bound on Windows: both waits here count against
        # CLEANUP_SECONDS.
        query_process = subprocess.Popen(["pwsh", "-NoProfile", "-NonInteractive", "-Command", query],
                                         stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            out, err = query_process.communicate(timeout=SNAPSHOT_SECONDS)
        except subprocess.TimeoutExpired:
            query_process.kill()
            try:
                query_process.communicate(timeout=KILL_SECONDS)
            except subprocess.TimeoutExpired:
                pass
            # Never read as "nothing left behind".
            raise RuntimeError(f"the process query did not answer within {SNAPSHOT_SECONDS}s") from None
        if query_process.returncode != 0:
            # Never read as "nothing left behind".
            raise RuntimeError(f"the process query exited {query_process.returncode}: "
                               f"{short(err.decode('utf-8', 'replace'), 200)}")
        listed = json.loads(out.decode("utf-8", "replace") or "[]")
        for row in listed if isinstance(listed, list) else [listed]:
            rows.append({"pid": int(row["pid"]), "ppid": int(row["ppid"]), "started": int(row["started"] or 0),
                         "command": row.get("command") or "", "env": ""})
        return rows
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            ppid, started = linux_stat(int(entry.name))
            command = (entry / "cmdline").read_bytes().replace(b"\0", b" ").decode("utf-8", "replace")
        except (OSError, ValueError, IndexError):
            continue
        try:
            env = (entry / "environ").read_bytes().replace(b"\0", b"\n").decode("utf-8", "replace")
        except OSError:
            env = ""
        rows.append({"pid": int(entry.name), "ppid": ppid, "started": started, "command": command, "env": env})
    return rows


def leftovers(marker: str, roots=()) -> list[tuple[int, int, str]]:
    """(pid, start time, command line) of every live process this run can
    prove is its own, other than this one."""
    return [(row["pid"], row["started"], row["command"].strip())
            for row in select_leftovers(snapshot(), marker, roots, os.getpid())]


def stop_process(pid: int, started: int) -> bool:
    """Stop one process if it is still the one started then; True only when
    this call stopped it."""
    if os.name == "nt":
        _, _, kernel = windows_kernel()
        handle = kernel.OpenProcess(0x1000 | 0x0001, False, pid)  # QUERY_LIMITED_INFORMATION | TERMINATE
        if not handle:
            return False
        try:
            now = windows_started(handle)
            return now is not None and same_start(now, started) and bool(kernel.TerminateProcess(handle, 1))
        finally:
            kernel.CloseHandle(handle)
    import signal
    try:
        # The pidfd is taken first, so the start time read after it is the
        # start time of the process it names.
        handle = os.pidfd_open(pid)
    except (AttributeError, OSError):
        return False
    try:
        if linux_stat(pid)[1] != started:
            return False
        signal.pidfd_send_signal(handle, signal.SIGKILL)
        return True
    except (OSError, ValueError, IndexError):
        return False
    finally:
        os.close(handle)


def sweep_leftovers(marker: str, roots=()) -> list[str]:
    """Stop every process this run left behind and can prove is its own."""
    swept = [f"{pid} {short(command, 160)}" for pid, started, command in leftovers(marker, roots)
             if stop_process(pid, started)]
    for line in swept:
        print(f"stopped a process this run left behind: {line}", flush=True)
    return swept


def remove_tree(path: Path) -> None:
    def writable(func, target, _error):
        os.chmod(target, 0o700)
        func(target)
    if sys.version_info >= (3, 12):
        shutil.rmtree(path, onexc=writable)
    else:
        shutil.rmtree(path, onerror=writable)


def run(options) -> int:
    system = os.environ.get("REAL_CODEX_HOOKS_OS") or sys.platform
    scenario = Scenario(Path(options.codex).resolve(), Path(options.native).resolve(),
                        Path(options.checkout).resolve(), Path(options.work).resolve(),
                        options.leg, options.version,
                        deadline=None if options.deadline is None else options.deadline - CLEANUP_SECONDS)
    result = {"leg": options.leg, "os": system, "codex_version": options.version}
    error: Outcome | None = None
    code = COULD_NOT_RUN
    try:
        try:
            scenario.prepare()
        except Outcome:
            raise
        except Exception as caught:  # noqa: BLE001 - a broken checkout or runner, before any hook ran
            raise CouldNotRun("0 prepare", "a scratch home and three loopback stubs",
                              short(f"{type(caught).__name__}: {caught}"))
        scenario.scenario()
    except Outcome as caught:
        error = caught
    except Exception as caught:  # noqa: BLE001 - anything the driver does not recognise is a failure
        error = Failed(scenario.step, "the driver to recognise what happened",
                       short(f"{type(caught).__name__}: {caught}"))
    except BaseException:
        # An interrupt: no verdict, but never a run that skips its cleanup.
        try:
            scenario.close(failed=True)
        finally:
            raise
    if error is None:
        code = PASSED
        result.update(outcome="passed", message=f"Real Codex hooks passed: {options.leg} Codex {options.version} "
                                                f"on {system}: all 12 steps")
    else:
        code = error.exit_code
        line = message(options.leg, options.version, system, error)
        result.update(outcome=error.outcome, step=error.step, expected=error.expected, got=error.got, message=line)
        print(f"::error title=Real Codex hooks {error.outcome}::{line}", flush=True)
    print(result["message"], flush=True)
    try:
        # The verdict is written before cleanup, so nothing cleanup does (or
        # a job bound reached during it) can lose it; cleanup only adds to it.
        write_result(options.result, result)
    finally:
        # Cleanup runs whatever happened above, an interrupt included.
        try:
            scenario.close(failed=code != PASSED)
        except Exception as caught:  # noqa: BLE001 - close is best effort; never over the verdict
            scenario.cleanup_errors.append(short(f"close: {type(caught).__name__}: {caught}", 240))
    if scenario.swept:
        result["swept"] = scenario.swept
    if scenario.cleanup_errors:
        result["cleanup_errors"] = scenario.cleanup_errors
        for line in scenario.cleanup_errors:
            print(f"::warning title=Real Codex hooks cleanup::{line}", flush=True)
    write_result(options.result, result)
    return code


def write_result(path: str | None, result: dict) -> None:
    if path:
        Path(path).parent.mkdir(parents=True, exist_ok=True)
        Path(path).write_text(json.dumps(result, indent=1) + "\n", encoding="utf-8")


def planned_legs(text: str) -> tuple[str, ...]:
    """The plan's legs from its JSON output; anything else is none, so the
    newest leg then runs the scenario itself rather than lean on a pinned
    job that may not exist."""
    try:
        value = json.loads(text or "[]")
    except ValueError:
        return ()
    return tuple(leg for leg in value if leg in LEGS) if isinstance(value, list) else ()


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
    p.add_argument("--ref", default="", help="the run's ref (GITHUB_REF)")
    p.add_argument("--default-branch", default="", help="the repository's default branch")
    p.add_argument("--github-output")
    f = commands.add_parser("fetch", help="download and check the leg's Codex")
    f.add_argument("--leg", required=True, choices=LEGS)
    f.add_argument("--dest", required=True)
    f.add_argument("--planned", default="[]", help="the plan's legs, as JSON")
    f.add_argument("--ref", default="", help="the run's ref (GITHUB_REF)")
    f.add_argument("--default-branch", default="", help="the repository's default branch")
    f.add_argument("--github-output")
    r = commands.add_parser("run", help="run the scenario")
    for name in ("--codex", "--native", "--checkout", "--work", "--version"):
        r.add_argument(name, required=True)
    r.add_argument("--leg", required=True, choices=LEGS)
    r.add_argument("--result")
    r.add_argument("--deadline", type=float, help="Unix time by which the job must be cleaning up")
    options = parser.parse_args(argv)
    if options.command == "plan":
        try:
            iterations = int(options.iterations or "1")
        except ValueError:
            raise SystemExit(f"plan: iterations must be a whole number, not {options.iterations!r}")
        matrix = plan(options.event, options.leg or "both", options.system or "both", iterations,
                      options.ref, options.default_branch)
        refusal = newest_refusal(options.ref, options.default_branch)
        if options.event == "workflow_dispatch" and (options.leg or "both") == "both" and refusal:
            print(f"The newest leg does not run here ({refusal}): the pinned leg only. {NEWEST_ROUTE}.")
        write_outputs(options.github_output, {key: json.dumps(value, separators=(",", ":"))
                                              for key, value in matrix.items()})
        return 0
    if options.command == "fetch":
        try:
            outputs = fetch(options.leg, Path(options.dest), planned=planned_legs(options.planned),
                            ref=options.ref, default_branch=options.default_branch)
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
