"""CLI-EPISODE: ``episode-start`` and ``episode-end``.

Canonical inputs: the mode-only legacy hook commands (``ops/install-hook.ps1``
and ``.sh`` name them to remove them as obsolete; earlier installers wrote
them) with the host's SessionStart/SessionEnd JSON on stdin: a string
``session_id`` and a string or absent ``cwd`` (``episode_cli.py::_read_stdin``;
PARITY "Episode hook producer grammar"). Wire cases against a fixture daemon:
the health probe and the POSTed body bytes, headers and silence rules. The
bank cases, which ran against two real Python daemons on disposable banks,
left with the Python oracle (golden replay never ran them).
Source-vote titles are out of scope until their producer lands on master.
"""

from __future__ import annotations

from pathlib import Path

from .. import normalize
from ..core import HOOK_PROBE_ENV, Case
from ..fixture_daemon import TLS_CA, Trickle, factory, json_body, redirect, text

HEALTH = {"status": "ok", "version": "0.17.0", "schema": 55, "storage": "postgres",
          "auth": False, "bank": None, "persist_errors": 0, "memory": {"source": "process"}}
EPISODE = {"id": "0" * 32, "title": "x", "started_at": 1.0}


def routes(**overrides):
    table = {"/health": json_body(HEALTH), "/api/episode/start": json_body(EPISODE),
             "/api/episode/end": json_body({})}
    table.update(overrides)
    return {k: v for k, v in table.items() if v is not None}


def daemon(**overrides):
    return factory(routes(**overrides))


def hook(session="w1b-ep-wire", event="SessionStart", **fields):
    payload = {"session_id": session, "transcript_path": "{HOME}/t.jsonl",
               "hook_event_name": event, **fields}
    if event == "SessionStart":
        payload.setdefault("source", "startup")
    else:
        payload.setdefault("reason", "exit")
    return payload


TITLE = ("episode-title-minute",)
TOKEN = {"PSEUDOLIFE_MCP_TOKEN": "w1b-fixture-token"}


def git_repo(arm):
    (arm.cwd / "proj" / ".git").mkdir(parents=True)
    (arm.cwd / "proj" / "src" / "deep").mkdir(parents=True)


def _wire_cases() -> list[Case]:
    c: list[Case] = []
    add = c.append
    start, end = ["episode-start"], ["episode-end"]
    # episode_cli.py:36 admits ignored objects; shim.py:probe_health uses json.loads.
    for suffix, value in (("text", "not a number"), ("numeric", "123")):
        extra = {"$serde_json::private::Number": value}
        add(Case(f"start-private-number-{suffix}", start, daemon=daemon(), rules=TITLE,
                 stdin_json=hook(cwd="{CWD}", extra=[extra]), after=require_post,
                 golden=False))
        add(Case(f"health-private-number-{suffix}", start, rules=TITLE,
                 stdin_json=hook(cwd="{CWD}"), after=require_post, golden=False,
                 daemon=daemon(**{"/health": json_body({**HEALTH, "extra": [extra]})})))
    add(Case("start-plain-dir", start, daemon=daemon(), rules=TITLE,
             stdin_json=hook(cwd="{CWD}"), setup=lambda arm: None))
    add(Case("start-git-subdir", start, daemon=daemon(), rules=TITLE, setup=git_repo,
             stdin_json=hook(cwd="{CWD}/proj/src/deep")))
    add(Case("start-cwd-home", start, daemon=daemon(), rules=TITLE,
             stdin_json=hook(cwd="{HOME}")))
    add(Case("start-cwd-home-lowercase-drive", start, daemon=daemon(), rules=TITLE,
             stdin_json=hook(cwd="{HOME_LOWER_DRIVE}"), platforms=("windows",),
             note="VS Code-launched hosts report c:\\...; Python compares abspath strings"))
    add(Case("start-cwd-missing", start, daemon=daemon(), rules=TITLE, stdin_json=hook()))
    add(Case("start-cwd-null", start, daemon=daemon(), rules=TITLE,
             stdin_json=hook(cwd=None)))
    add(Case("start-cwd-non-ascii", start, daemon=daemon(), rules=TITLE,
             setup=lambda arm: (arm.cwd / "projé ✓ 🚀").mkdir(),
             stdin_json=hook(cwd="{CWD}/projé ✓ 🚀")))
    add(Case("start-cwd-system-dir", start, daemon=daemon(), rules=TITLE,
             stdin_json=hook(cwd="C:\\Windows\\System32")))
    add(Case("start-cwd-windows-project", start, daemon=daemon(), rules=TITLE,
             stdin_json=hook(cwd="C:\\work\\client-app")))
    add(Case("start-token", start, daemon=daemon(), rules=TITLE, env=TOKEN,
             stdin_json=hook(cwd="{CWD}")))
    add(Case("end-plain", end, daemon=daemon(), stdin_json=hook(event="SessionEnd")))
    add(Case("end-token", end, daemon=daemon(), env=TOKEN,
             stdin_json=hook(event="SessionEnd", cwd="{CWD}")))
    add(Case("start-no-session", start, daemon=daemon(), stdin_json={"cwd": "{CWD}"}))
    add(Case("start-empty-session", start, daemon=daemon(), stdin_json=hook(session="")))
    add(Case("start-not-json", start, daemon=daemon(), stdin=b"{not json"))
    add(Case("start-empty-stdin", start, daemon=daemon(), stdin=b""))
    add(Case("start-daemon-down", start, stdin_json=hook(cwd="{CWD}")))
    add(Case("start-health-degraded", start, rules=TITLE, stdin_json=hook(cwd="{CWD}"),
             daemon=daemon(**{"/health": json_body({**HEALTH, "status": "degraded"}, 503)})))
    add(Case("start-health-html", start, stdin_json=hook(cwd="{CWD}"),
             daemon=daemon(**{"/health": text("<html>502</html>", 502, "text/html")})))
    add(Case("start-post-500", start, rules=TITLE, stdin_json=hook(cwd="{CWD}"),
             daemon=daemon(**{"/api/episode/start": text("boom", 500)})))
    add(Case("start-post-redirect", start, rules=TITLE, env=TOKEN,
             stdin_json=hook(cwd="{CWD}"),
             daemon=daemon(**{"/api/episode/start": redirect("/elsewhere")})))
    add(Case("start-trailing-args", ["episode-start", "--ignored", "x"], daemon=daemon(),
             rules=TITLE, stdin_json=hook(cwd="{CWD}")))

    # Transport (urllib semantics, hook_http): each case must reach the POST.
    add(Case("start-localhost", start, rules=TITLE, stdin_json=hook(cwd="{CWD}"),
             daemon=daemon(), after=require_post,
             env={"PSEUDOLIFE_MCP_DAEMON_URL": "http://localhost:{DAEMON_PORT}"}))
    # On Windows, 30 runs on 2026-10-10 took 4.14-4.67 s for both arms with
    # 100 ms gaps; one extra 180 ms fixture wakeup reproduced the hosted abort.
    # One-byte pieces keep the whole reply past 250 ms while 5 ms gaps leave
    # scheduler headroom inside that per-read deadline. Still require the POST
    # and a duration beyond the deadline, so a total-timeout client cannot pass.
    # Unsetting the harness's wider probe budget keeps that deadline 250 ms.
    add(Case("start-health-trickle", start, rules=TITLE, stdin_json=hook(cwd="{CWD}"),
             env={HOOK_PROBE_ENV: None},
             daemon=daemon(**{"/health": Trickle(json_body(HEALTH), 1, 0.005)}),
             after=require_post_read(0.25)))
    # The reply takes ~8 s in 8-byte pieces 0.7 s apart: past the 5 s timeout
    # in total, inside it per receive. Both arms must wait for the whole reply.
    add(Case("end-post-trickle", end, stdin_json=hook(event="SessionEnd"), timeout=60,
             after=require_post_read(6.0),
             daemon=daemon(**{"/api/episode/end": Trickle(json_body({}), 8, 0.7)})))
    add(Case("start-https", start, rules=TITLE, stdin_json=hook(cwd="{CWD}"),
             daemon=factory(routes(), tls=True), after=require_post,
             env={**TOKEN, "SSL_CERT_FILE": str(TLS_CA)}))
    add(Case("start-health-redirect-loop", start, stdin_json=hook(cwd="{CWD}"),
             daemon=daemon(**{"/health": redirect("/health")})))
    return c


def require_post_read(seconds: float):
    """The POST happened and the arm stayed until its slow reply was read."""
    def after(arm, observation):
        require_post(arm, observation)
        lo, hi = observation["window"]
        if hi - lo < seconds:
            observation["vacuous"] = (f"left after {hi - lo:.1f} s, before the {seconds:g} s "
                                      "reply was read")
    return after


def require_post(arm, observation):
    """A transport case exists to show the POST happened in this arm."""
    if not any(r["method"] == "POST" for r in observation.get("requests", [])):
        observation["vacuous"] = "no episode POST where the case requires one"


def cases() -> list[Case]:
    return _wire_cases()
