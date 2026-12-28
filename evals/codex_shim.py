"""OpenAI-compatible shim serving GPT-6.1 via headless ``codex exec``.

The OpenAI-side twin of ``claude_shim.py``: bridges the bench harness and the
daemon's dream pass (both speak ``/v1/chat/completions``) to the Codex CLI
running on the user's ChatGPT plan — included usage, no API key. Each POST
spawns one ``codex exec`` subprocess.

Three contracts differ from the Claude CLI and drive the design here:

  * **No per-call system-prompt flag.** Codex takes base instructions from a
    FILE (``model_instructions_file``), which *replaces* its built-in
    coding-agent instructions rather than appending to them. That is exactly
    what a pure-completion shim wants — the persona goes away and the
    extractor contract lands in the slot the model weights as instructions.
    Calls are serialized, so one temp file rewritten per call is safe.
  * **Reply comes from the event stream, not bare stdout.** ``--json`` emits
    JSONL; the answer is the last ``item.completed`` whose ``item.type`` is
    ``agent_message``. Parsing that beats trusting stdout to stay banner-free,
    and it lets ``turn.failed`` surface as an error instead of masquerading as
    an empty extraction (the dream advances its cursor on empty results, so a
    silent failure would skip those memories permanently).
  * **It is an agent, not a completion endpoint.** Tools are disabled
    explicitly (``web_search=disabled``, ``features.shell_tool=false``), the
    sandbox stays read-only, and ``--ephemeral`` keeps session files off disk.
    ``--ignore-user-config`` keeps the host's interactive ``config.toml``
    (MCP servers, plugins, hook trust) out of the call, and
    ``features.hooks=false`` keeps ``hooks.json`` hooks off.

Registered as the ``terra`` rung/extractor. Like ``sonnet-5`` it stays OUT of
LADDER_ORDER — the default sweep remains sovereign-only; invoke explicitly
with ``--rung terra`` / ``--extractor terra``.

Notes:
  * Calls are serialized with a lock (one in-flight subscription call at a
    time is deliberate, and the bench is sequential anyway).
  * ``response_format``/``temperature`` are ignored — the CLI exposes neither.
    Markdown code fences are stripped so a fenced JSON answer still parses.
  * Requires a signed-in CLI (``codex login`` once, interactively); a
    logged-out CLI surfaces as HTTP 500 / 503 on ``/health``.

Endpoints: POST /v1/chat/completions, GET /health, GET /v1/models.

Usage:
    python evals/codex_shim.py [--port 8086] [--model gpt-6.1-terra]
        [--cli PATH] [--call-timeout 300]
"""
from __future__ import annotations

import argparse
import getpass
import ipaddress
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))      # repo root
_SYSTEM_PROMPT = (Path(__file__).resolve().parent / "prompts"
                  / "assistant_facts_provenance.txt").read_text(encoding="utf-8")

# The `codex` CLI from PATH; PSEUDOLIFE_SHIM_CODEX_CLI or --cli overrides
# for installs whose binary isn't on PATH.
DEFAULT_CLI = Path(os.environ.get("PSEUDOLIFE_SHIM_CODEX_CLI")
                   or shutil.which("codex") or "codex")
# A fenced reply ("```json\n...\n```") would fail the extractor's json.loads.
_FENCE_RE = re.compile(r"^\s*```(?:json)?\s*(.*?)\s*```\s*$", re.DOTALL)
# Characters kept from each stream of a failed call, so a flood on one
# cannot push the other's message out of the /health detail; a stream
# that printed alone gets both shares.
_STREAM_DETAIL_MAX = 240
# The CLI's own messages for a missing or expired sign-in ("Not logged in.
# Run `codex login`.", an unauthorized answer, an access token that could
# not be refreshed, a wrong API key). Matched only on a failed call's
# output, never on a reply.
_SIGN_IN_RE = re.compile(
    r"not logged in|codex login|\bunauthori[sz]ed\b|token_expired"
    r"|token (?:has )?expired|could not be refreshed"
    r"|incorrect api key|invalid_api_key",
    re.IGNORECASE)
PROVIDER = "codex"
# While the cached verdict is a sign-in failure, re-check at least this
# often: on 2026-10-27 the Claude shim's 5-minute TTL kept answering a stale
# 503 for up to five minutes after a live re-login. A signed-out CLI exits
# at once, so the check is cheap.
HEALTH_FAILURE_TTL = 30.0


def _when(secs: float) -> str:
    """When a signed-out ``/health`` checks again, as the native shim says
    it: the answer comes from the last check, and the first read ``secs``
    after it starts a new one."""
    secs = round(secs * 1000) / 1000  # the native shim's millisecond rounding
    shown = repr(secs).removesuffix(".0")  # and its shortest-form printing
    unit = "second" if secs == 1 else "seconds"
    return (f"no restart needed: the first /health read {shown} {unit} "
            "after this check starts a new one, and the reads after it "
            "finishes answer from it")


def _sign_in_fix(user: str | None, failure_ttl: float = HEALTH_FAILURE_TTL) -> str:
    who = f"as {user}" if user else "as the user the shim runs as"
    return (f"sign in to the Codex CLI on the shim host {who}: run `codex "
            "login` (or `codex login --with-api-key` for an API key); "
            + _when(failure_ttl))


def _shim_user() -> str | None:
    """The OS user this shim runs as, whose CLI sign-in it uses; None when
    the platform cannot say."""
    try:
        return getpass.getuser() or None
    except Exception:  # noqa: BLE001 — a hint for the fix text, never an error
        return None


class CliCallFailed(RuntimeError):
    """A failed CLI call. ``sign_in`` is whether its FULL output named a
    sign-in failure, decided before the message was bounded: a CLI that
    prints warnings first would otherwise push the cause out of the text."""

    def __init__(self, message: str, sign_in: bool):
        super().__init__(message)
        self.sign_in = sign_in


def _bounded(text: str, limit: int) -> str:
    """``text`` cut to ``limit``, keeping its start and its end, where a
    CLI prints its error after any warnings."""
    if len(text) <= limit:
        return text
    head = limit // 3
    return f"{text[:head]} ... {text[-(limit - head - 5):]}"


def _cli_output(stdout: bytes, stderr: bytes) -> tuple[str, str]:
    """``(detail, full)``: what a failed ``codex exec`` call said, from
    both streams, each bounded in ``detail`` and whole in ``full``.
    Stdout's JSON event lines are left to :func:`_parse_reply`; its plain
    lines are kept, since a pre-turn failure may print there."""
    streams, events = [], 0
    for name, raw in (("stdout", stdout), ("stderr", stderr)):
        lines = (raw or b"").decode("utf-8", "replace").splitlines()
        if name == "stdout":
            kept = [ln for ln in lines if not ln.strip().startswith("{")]
            events = len(lines) - len(kept)
            lines = kept
        text = " ".join(" ".join(lines).split())
        if text:
            streams.append((name, text))
    limit = 2 * _STREAM_DETAIL_MAX // max(len(streams), 1)
    detail = "; ".join(f"{name}: {_bounded(text, limit)}" for name, text in streams)
    if not detail:
        detail = (f"(no message: stdout had {events} JSON events and none an "
                  "error; stderr was empty)" if events
                  else "(no output on stdout or stderr)")
    return detail, " ".join(text for _, text in streams)


def health_status(detail: str, sign_in: bool | None = None,
                  failure_ttl: float = HEALTH_FAILURE_TTL) -> dict:
    """The 503 body for a failed health check: ``login_required`` with the
    fix when the CLI's message is a sign-in failure, else ``cli_error``.
    ``sign_in`` None decides from ``detail`` itself."""
    if sign_in is None:
        sign_in = bool(_SIGN_IN_RE.search(detail))
    if sign_in:
        # ``provider`` and ``user`` let the daemon say which CLI to sign in,
        # as whom (the CLI's sign-in is per OS user).
        user = _shim_user()
        body = {"status": "login_required", "detail": detail,
                "fix": _sign_in_fix(user, failure_ttl), "provider": PROVIDER}
        if user:
            body["user"] = user
        return body
    return {"status": "cli_error", "detail": detail}


# Models OpenAI retires from Codex: the successor this shim serves in their
# place and the date (ops/extractor_catalogue.toml, family.openai.retired).
RETIRED = {
    "gpt-5.6-terra": ("gpt-6.1-terra", "23 December 2026"),
    "gpt-5.6-sol": ("gpt-6.2-sol", "23 December 2026"),
}


def successor(model: str) -> str:
    return RETIRED[model][0] if model in RETIRED else model


def retired_note(model: str) -> str:
    """The one sentence the log, ``/health`` and ``/models`` say."""
    replacement, on = RETIRED[model]
    return (f"OpenAI's retirement date for {model} in Codex is {on}, so this "
            f"shim serves {replacement} in its place.")


def _say(text: str) -> None:
    """A log line on the request path, best effort: a request must not fail
    because nobody reads the shim's output any more."""
    try:
        print(text, flush=True)
    except (OSError, ValueError):  # a broken pipe, a closed stream
        pass


def resolve_model(requested: str | None, default: str) -> str:
    """Per-request model override, mirroring claude_shim.resolve_model: a
    request naming a concrete OpenAI model (``gpt-*``/``codex-*``) wins over
    the launch default, so the daemon's Console Dreamer card can switch the
    dreamer model live without a shim restart. Anything else — the compose
    default "extractor", "bench", empty — keeps the launch default,
    preserving existing deploys. A retired id is its successor."""
    if requested and (requested.startswith("gpt-")
                      or requested.startswith("codex-")):
        return successor(requested)
    return successor(default)


class CodexTurnFailed(RuntimeError):
    """The stream carried a structured reason (``turn.failed`` / ``error``)."""


class CodexNoReply(RuntimeError):
    """The stream carried no ``agent_message`` — i.e. NO reason at all.

    Distinct from :class:`CodexTurnFailed` because it is the shape of every
    failure that dies before the turn starts (logged out, bad ``--model``,
    rejected ``-c`` key): no JSON events, real cause on stderr. Conflating
    the two lets an empty stream overwrite the only useful diagnostic.
    """


def _resolve_cli(cli: Path) -> Path | None:
    """Resolve to a path ``subprocess`` can actually launch, or None.

    Windows ``CreateProcess`` appends only ``.exe`` — it does NOT consult
    ``PATHEXT`` — so a bare ``codex`` that ``which`` finds as ``codex.cmd``
    (the npm install shape) must be resolved before it reaches argv[0].
    """
    if cli.exists():
        return cli
    found = shutil.which(str(cli))
    if found:
        return Path(found)
    # Official Windows installer: codex.exe lives in a rotating
    # %LOCALAPPDATA%\OpenAI\Codex\bin\<hash>\ dir and is NOT on PATH
    # (verified live 2026-08-31). Globbing the newest at every startup keeps
    # an at-logon task working across auto-updates, where a baked path dies
    # with the old hash dir. Bare-name lookups only — an explicit path the
    # caller passed is never second-guessed.
    if os.name == "nt" and str(cli) in ("codex", "codex.exe"):
        return _official_install_glob()
    return None


def _official_install_glob() -> Path | None:
    """Newest codex.exe under the official installer layout, or None.

    Split from :func:`_resolve_cli` so tests can exercise the newest-wins
    glob on any platform — patching ``os.name`` to fake Windows makes
    ``pathlib.Path`` construct ``WindowsPath`` on POSIX and explode."""
    base = os.environ.get("LOCALAPPDATA")
    if not base:
        return None
    hits = sorted(Path(base, "OpenAI", "Codex", "bin").glob("*/codex.exe"),
                  key=lambda p: p.stat().st_mtime)
    return hits[-1] if hits else None


def _kill_tree(proc: subprocess.Popen) -> None:
    """Kill a timed-out call and its descendants.

    ``Popen.kill()`` on Windows is ``TerminateProcess`` on the DIRECT child
    only. When the CLI is ``codex.cmd`` that child is ``cmd.exe`` and the
    real (node) codex survives, holding an in-flight subscription call —
    breaking the one-at-a-time invariant the lock exists to enforce.
    """
    if os.name == "nt":
        subprocess.run(["taskkill", "/F", "/T", "/PID", str(proc.pid)],
                       capture_output=True, check=False)
    else:
        # The child leads its own session (start_new_session in _run), so
        # killing the group takes its descendants too. proc.kill() alone
        # leaves a surviving grandchild holding the stdout pipe, and the
        # reaping communicate() then blocks forever with the lock held.
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            proc.kill()


def _parse_reply(stdout: str) -> str:
    """Pull the final assistant text out of a ``codex exec --json`` stream.

    Raises on a failed turn or a stream carrying no ``agent_message`` — the
    caller must be able to tell breakage from a genuinely empty extraction.
    """
    reply: str | None = None
    for line in stdout.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            ev = json.loads(line)
        except ValueError:
            continue                      # non-JSON banner/progress line
        if not isinstance(ev, dict):
            continue
        kind = ev.get("type")
        if kind in ("turn.failed", "error"):
            err = ev.get("error") or {}
            msg = (err.get("message") if isinstance(err, dict) else None) \
                or ev.get("message") or json.dumps(ev)[:200]
            raise CodexTurnFailed(f"codex exec failed: {msg}")
        if kind == "item.completed":
            item = ev.get("item") or {}
            if item.get("type") == "agent_message":
                reply = item.get("text") or ""
    if reply is None:
        raise CodexNoReply(
            f"codex exec produced no agent_message (stream: {stdout[:200]!r})")
    reply = reply.strip()
    m = _FENCE_RE.match(reply)
    return m.group(1).strip() if m else reply


class CodexCli:
    """One ``codex exec`` subprocess per call, serialized."""

    def __init__(self, cli: Path, model: str, call_timeout: float,
                 system_override: str | None = None,
                 health_ttl: float = 300.0,
                 reasoning_effort: str | None = None):
        self.cli = cli
        # A retired launch model is served by its successor; the id it was
        # set to is kept for the note.
        self.model = successor(model)
        self.retired = model if model in RETIRED else None
        # The retired models requests have named since the shim started.
        self.retired_requests: set[str] = set()
        self.call_timeout = call_timeout
        self.system_override = system_override
        # Launch-default reasoning effort; a per-request value wins (mirrors
        # resolve_model). None = never pass the -c key, so the CLI runs at
        # its own per-model default (the host config.toml is not loaded).
        self.reasoning_effort = reasoning_effort
        # Refresh cadence for /health — every refresh is a REAL CLI call, so
        # on a metered/free ChatGPT tier the default (300s ≈ 288 calls/day)
        # is real spend; the autostart installer raises it via --health-ttl.
        self._health_ttl = health_ttl
        self.lock = threading.Lock()
        self.calls = 0
        # (ok, /health body), replaced whole so a reader never pairs one
        # refresh's verdict with another's body. None until the first check.
        self._health_snapshot: tuple[bool, dict] | None = None
        self._health_at = 0.0
        self._health_refreshing = False

    def _argv(self, instructions: Path | None,
              model: str | None = None,
              effort: str | None = None) -> list[str]:
        """Argv for one pure completion. ``instructions`` (when given) replaces
        Codex's built-in agent instructions with the request's system message."""
        argv = [str(self.cli), "exec",
                "--model", model or self.model,
                "--json",
                "--sandbox", "read-only",
                "--ephemeral",
                # The host's ~/.codex/config.toml is for interactive use: a
                # required MCP server there (the memory daemon, down) failed
                # every call with HTTP 500 on 2026-09-29. Skip it; auth still
                # comes from CODEX_HOME. hooks.json is read regardless (codex
                # 0.158), so hooks are switched off outright as well.
                # Directory trust lived in that config too, so a shim run
                # outside a git checkout needs the repo check skipped.
                "--ignore-user-config",
                "--skip-git-repo-check",
                "-c", "features.hooks=false",
                "-c", "web_search=disabled",
                "-c", "features.shell_tool=false"]
        if effort or self.reasoning_effort:
            argv += ["-c", "model_reasoning_effort="
                     f"{effort or self.reasoning_effort}"]
        if instructions is not None:
            argv += ["-c", f"model_instructions_file={instructions}"]
        argv.append("-")                  # prompt arrives on stdin
        return argv

    def _run(self, argv: list[str], payload: bytes) -> tuple[int, bytes, bytes]:
        """Spawn one call. Seam for tests, and the place the timeout kill-tree
        lives (``subprocess.run``'s timeout kills only the direct child)."""
        proc = subprocess.Popen(argv, stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE,
                                start_new_session=(os.name != "nt"))
        try:
            out, err = proc.communicate(payload, timeout=self.call_timeout)
        except subprocess.TimeoutExpired:
            _kill_tree(proc)
            proc.communicate()          # reap, so no zombie holds the pipes
            raise
        return proc.returncode, out, err

    def chat(self, system: str, user: str, model: str | None = None,
             effort: str | None = None) -> str:
        if self.system_override and system.startswith(_SYSTEM_PROMPT):
            # Swap the claims-extraction prompt prefix for the variant,
            # PRESERVING whatever the harness appended after it (vocab hint
            # etc.). Other prompts (relations, lessons) pass through
            # untouched — the override targets claims extraction only.
            system = self.system_override + system[len(_SYSTEM_PROMPT):]
        with self.lock:
            self.calls += 1
            n = self.calls
            t0 = time.monotonic()
            if system:
                # In a folder only this user can open, for this one call.
                with tempfile.TemporaryDirectory(prefix="codex-shim-", ignore_cleanup_errors=True) as tmp:
                    instructions = Path(tmp) / "instructions.md"
                    instructions.write_text(system, encoding="utf-8")
                    rc, out, err = self._run(self._argv(instructions, model, effort),
                                             user.encode("utf-8"))
            else:
                rc, out, err = self._run(self._argv(None, model, effort), user.encode("utf-8"))
        if rc != 0:
            # Prefer a STRUCTURED reason; a stream with no agent_message
            # carries no reason at all, so the CLI's own text on stderr and
            # stdout stays the diagnostic.
            detail, full = _cli_output(out, err)
            try:
                _parse_reply(out.decode("utf-8", "replace"))
            except CodexTurnFailed as e:
                detail = full = str(e)
            except CodexNoReply:
                pass
            raise CliCallFailed(f"codex exec rc={rc}: {detail}",
                                bool(_SIGN_IN_RE.search(full)))
        reply = _parse_reply(out.decode("utf-8", "replace"))
        _say(f"codex_shim: call {n} ok "
             f"({time.monotonic() - t0:.1f}s, {len(reply)} chars)")
        return reply

    @property
    def _health_ok(self) -> bool | None:
        snapshot = self._health_snapshot
        return None if snapshot is None else snapshot[0]

    def health(self) -> tuple[bool, str]:
        """``(ok, detail)`` of :meth:`health_answer`."""
        ok, body = self.health_answer()
        return ok, body.get("detail", "")

    def health_answer(self) -> tuple[bool, dict]:
        """Real usability check: a trivial completion so a logged-out or
        broken CLI turns /health into 503 (the daemon's fallback probe treats
        that as primary-down). Stale-while-revalidate, inherited from
        claude_shim (2026-07-19): the check takes SECONDS while the daemon
        probes with a 3s timeout, so a blocking refresh on cache expiry makes
        every post-idle probe time out and dreams silently fall back on a
        healthy shim. A stale cache answers instantly with the last verdict
        and refreshes in a background thread; only an empty cache blocks
        (startup warms it). The body is cached with the verdict, so a status
        never pairs with another refresh's detail."""
        now = time.monotonic()
        snapshot = self._health_snapshot
        if snapshot is None:
            return self._health_refresh()
        ok, body = snapshot  # pre-refresh verdict
        # Only a sign-in failure is re-checked sooner: it exits at once,
        # while a rate limit or a slow CLI would spend a real call every
        # 30 s on a polled /health.
        ttl = (min(self._health_ttl, HEALTH_FAILURE_TTL)
               if body.get("status") == "login_required" else self._health_ttl)
        if now - self._health_at >= ttl and not self._health_refreshing:
            self._health_refreshing = True
            threading.Thread(target=self._health_refresh, daemon=True).start()
        return ok, body

    def note_retired_request(self, requested: str | None) -> None:
        """A request can name a retired model the settings do not (the
        Console's override, a judge's model): ``/health`` says so from then
        on. Nothing is logged here, so a stalled reader of the log cannot
        hold up the request."""
        if requested in RETIRED:
            self.retired_requests.add(requested)

    def noted(self, body: dict) -> dict:
        """A ``/health`` body naming the retired models this shim was asked
        for: by its settings, then by requests."""
        used = [m for m in RETIRED if m in self.retired_requests and m != self.retired]
        if self.retired:
            used.insert(0, self.retired)
        return {**body, "note": " ".join(map(retired_note, used))} if used else body

    def _health_refresh(self) -> tuple[bool, dict]:
        try:
            try:
                # NON-EMPTY system on purpose: an empty one omits
                # -c model_instructions_file entirely, so /health would stay
                # green while every real extraction ran with Codex's built-in
                # coding-agent persona (or died on a rejected -c key). The
                # probe must load-bear the mechanism the shim exists for.
                self.chat("Reply with exactly: OK", "ping")
                ok, body = True, {"status": "ok"}
            except Exception as e:  # noqa: BLE001 — any failure means unusable
                # Room for both streams' bounded output (_cli_output).
                ok, body = False, health_status(
                    str(e)[:600], getattr(e, "sign_in", None),
                    min(self._health_ttl, HEALTH_FAILURE_TTL))
            self._health_snapshot = (ok, body)
            self._health_at = time.monotonic()
            return ok, body
        finally:
            self._health_refreshing = False


# Who this shim answers: programs, the Pseudolife daemon first, that ask for
# this computer by an address or a name it is known by. The daemon sends no
# Origin, User-Agent, Accept-Encoding or Accept-Language; a Go proxy adds
# "Accept-Encoding: gzip"; a browser always sends both Accept-* headers. The
# native shim's rule and words (rust/shim/src/extractor_shim/caller.rs).
_PROGRAMS_ONLY = (
    "the extractor shim answers programs such as the Pseudolife daemon, not "
    "web pages or browsers. To look at this address yourself, use curl")


def _known_name(authority: str, bound: str) -> bool:
    """An IP address, ``localhost`` or the name the shim listens on."""
    if authority.startswith("["):
        host, bracket, port = authority[1:].partition("]")
        if not bracket:
            return False
        port = port.removeprefix(":")
    else:
        host, _, port = authority.partition(":")
    if port and not (port.isascii() and port.isdigit()):
        return False
    try:
        ipaddress.ip_address(host)
        return True
    except ValueError:
        return bool(host) and host.lower() in ("localhost", bound.lower())


def caller_refusal(headers, bound: str) -> tuple[int, str] | None:
    """Why this request gets no answer, or None to serve it."""
    if ("origin" in headers or "sec-fetch-site" in headers
            or any(agent.lower().startswith("mozilla/")
                   and "powershell/" not in agent.lower()
                   for agent in headers.get_all("user-agent", []))):
        return 403, _PROGRAMS_ONLY
    hosts = headers.get_all("host", [])
    plain = "accept-language" not in headers and all(
        value.strip() == "gzip" for value in headers.get_all("accept-encoding", []))
    known = len(hosts) == 1 and _known_name(hosts[0].strip(), bound)
    if len(hosts) > 1 or not (known or plain):
        return 421, (
            f"the extractor shim is not known by the name '{', '.join(hosts)[:100]}'. "
            "Use this computer's IP address in the URL instead of the name")
    return None


def make_handler(cli: CodexCli):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):  # quiet per-request noise
            pass

        def _json(self, code: int, obj: dict):
            body = json.dumps(obj).encode()
            self.send_response(code)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def _refused(self) -> bool:
            """Answer a request this shim does not serve, before anything runs."""
            refusal = caller_refusal(self.headers, getattr(self.server, "bound", ""))
            if refusal is None:
                return False
            length = self.headers.get("content-length", "")
            if length.isascii() and length.isdigit():
                # Taken in, so the sender reads the reason, not a reset.
                self.rfile.read(min(int(length), 1 << 20))
            self._json(refusal[0], {"error": refusal[1]})
            return True

        def do_GET(self):
            if self._refused():
                return
            if self.path == "/health":
                ok, body = cli.health_answer()
                self._json(200 if ok else 503, cli.noted(body))
            elif self.path in ("/v1/models", "/models"):
                notes = {m: retired_note(m) for m in RETIRED}
                if cli.retired:
                    notes.update(dict.fromkeys(("extractor", "bench"),
                                               retired_note(cli.retired)))
                self._json(200, {"object": "list", "data": [
                    {"id": m, "object": "model"}
                    for m in dict.fromkeys([
                        cli.model, "gpt-6.1-terra", "gpt-5.6-luna",
                        "gpt-6-sol", "gpt-6-luna", "gpt-6.1-sol",
                        "gpt-6.2-sol", "gpt-6.3-astra", "extractor",
                        "bench"])], "model_notes": notes})
            else:
                self._json(404, {"error": "not found"})

        def do_POST(self):
            if self._refused():
                return
            if self.path not in ("/v1/chat/completions", "/chat/completions"):
                self._json(404, {"error": "not found"})
                return
            try:
                n = int(self.headers.get("content-length", 0))
                req = json.loads(self.rfile.read(n))
                msgs = req.get("messages", [])
                system = "\n\n".join(m.get("content", "") for m in msgs
                                     if m.get("role") == "system"
                                     and m.get("content"))
                user = "\n\n".join(m.get("content", "") for m in msgs
                                   if m.get("role") != "system"
                                   and m.get("content"))
                cli.note_retired_request(req.get("model"))
                model = resolve_model(req.get("model"), cli.model)
                # Per-request effort (the daemon's effort knob rides the
                # request body); non-string/blank means unset.
                effort = req.get("reasoning_effort")
                effort = (effort.strip()
                          if isinstance(effort, str) and effort.strip()
                          else None)
                reply = cli.chat(system, user, model=model, effort=effort)
                self._json(200, {
                    "id": f"codex-shim-{int(time.time() * 1000)}",
                    "object": "chat.completion",
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": reply},
                        "finish_reason": "stop",
                    }],
                    "usage": {"prompt_tokens": 0, "completion_tokens": 0,
                              "total_tokens": 0},
                })
            except Exception as e:  # noqa: BLE001 - surface anything as a 500
                print(f"codex_shim: request failed: {e}", file=sys.stderr,
                      flush=True)
                self._json(500, {"error": str(e)})

    return Handler


def _parse_args(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--cli", type=Path, default=DEFAULT_CLI)
    ap.add_argument("--model", default="gpt-6.1-terra")
    ap.add_argument("--host", default="127.0.0.1",
                    help="bind address; on Linux Docker Engine the daemon "
                         "container reaches the host via the docker bridge "
                         "IP (host-gateway), so bind that (e.g. 172.17.0.1) "
                         "instead of loopback — 0.0.0.0 exposes the "
                         "unauthenticated shim to the LAN")
    ap.add_argument("--port", type=int, default=8086,
                    help="8082 is claude_shim's, 8083/8084 its opus-5/fable-5 "
                         "ceiling-rung instances, 8085 the events-teacher "
                         "shim default (distill_datagen_events.py); "
                         "side-by-side needs a free port")
    ap.add_argument("--call-timeout", type=float, default=300.0)
    ap.add_argument("--health-ttl", type=float, default=300.0,
                    help="seconds between /health refreshes; every refresh "
                         "is a real CLI call (metered spend on a free "
                         "ChatGPT tier), so autostart installs raise this")
    ap.add_argument("--system-prompt-file", type=Path, default=None,
                    help="replace the production _SYSTEM_PROMPT prefix with "
                         "this file's body (text after the first '---' line, "
                         "or the whole file if no separator); the harness's "
                         "appended vocab hint is preserved")
    ap.add_argument("--reasoning-effort", default=None,
                    help="launch-default model_reasoning_effort "
                         "(minimal/low/medium/high/xhigh); a request's "
                         "reasoning_effort wins per call. Unset = the CLI's "
                         "per-model default (~/.codex/config.toml is not "
                         "loaded)")
    return ap.parse_args(argv)


class ShimHTTPServer(ThreadingHTTPServer):
    """``ThreadingHTTPServer`` that fails loudly when the port is taken.

    Mirror of ``claude_shim.ShimHTTPServer``: ``allow_reuse_address``
    (SO_REUSEADDR) lets a second socket bind a port already in LISTEN on
    Windows, with the first socket keeping the traffic, so a duplicate shim
    started "successfully" and served nothing (2026-09-06; probed
    2026-09-07). POSIX keeps SO_REUSEADDR to rebind through TIME_WAIT after a
    restart; Windows does not need it for that.
    """

    allow_reuse_address = os.name != "nt"


def main():
    args = _parse_args()

    resolved = _resolve_cli(args.cli)
    if resolved is None:
        sys.exit(f"codex CLI not found at {args.cli}")
    args.cli = resolved          # argv[0] must be launchable, not just found
    override = None
    if args.system_prompt_file:
        raw = args.system_prompt_file.read_text(encoding="utf-8")
        override = raw.split("\n---\n", 1)[-1].strip()
        print(f"codex_shim: system prompt override from "
              f"{args.system_prompt_file} ({len(override)} chars)", flush=True)
    cli = CodexCli(args.cli, args.model, args.call_timeout,
                   system_override=override, health_ttl=args.health_ttl,
                   reasoning_effort=args.reasoning_effort)
    # Warm the health cache before serving: the only blocking health path is
    # an empty cache, and this guarantees no request ever hits it.
    ok, detail = cli.health()
    print(f"codex_shim: health warm -> {'ok' if ok else detail}", flush=True)
    srv = ShimHTTPServer((args.host, args.port), make_handler(cli))
    srv.bound = args.host
    if cli.retired:
        print(f"codex_shim: {retired_note(cli.retired)}", flush=True)
    print(f"codex_shim: serving {cli.model} on "
          f"http://{args.host}:{args.port}/v1", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
