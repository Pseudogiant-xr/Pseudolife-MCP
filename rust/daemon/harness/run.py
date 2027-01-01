"""Rust daemon regression harness against committed snapshots.

  python run.py golden --rust-bin PATH [--only NAME ...] [--out FILE]
                       [--record-candidate [--write]]

Only native contract checks support live and mutants with --only.
Golden replay compares the status, the headers
clients read, and the body by value (JSON) or by bytes (text), after the
declared normalizers below. It compares bank state where recorded. Declared divergences are cases whose Rust side
must answer exactly ``501 {"error": "not_implemented", "path": P}``; they are
counted, never silently passed. Declarations are one file each under
``declared/`` and new scenario families one module each under
``run_scenarios/``, so pull requests adding or closing different ones never
edit the same lines (``run_scenarios/README.md``).

Exit status: 0 only when no case and no bank state differs.

Environment for the Rust daemon: ``ORT_DYLIB_PATH`` (ONNX Runtime library)
and ``PSEUDOLIFE_DAEMON_ONNX_DIR`` (the verified fp32 Qwen3 export).
"""
from __future__ import annotations

import argparse
import copy
import http.client
import importlib.util
import json
import math
import os
import re
import tempfile
import shutil
import socket
import sys
import time
import traceback
import urllib.parse
from pathlib import Path

_DATABASE_TURN_MARKER = Path.home() / ".pseudolife-mcp/locks/test-postgres.turn-enabled"

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
# On Windows, console children of a run that has no console open no window
# on the developer's desktop (tests/windowless_children.py).
import runpy  # noqa: E402
runpy.run_path(str(REPO / "tests" / "windowless_children.py"))["install"]()
sys.path.insert(0, str(REPO))
sys.path.insert(0, str(HERE))
if __name__ == "__main__" and len(sys.argv) > 1 and sys.argv[1] == "embedding":
    import embedding
    raise SystemExit(embedding.main(sys.argv[2:]))
import candidate_record  # noqa: E402
import daemons  # noqa: E402
import dbstate  # noqa: E402
import pgdisposable  # noqa: E402
from principal_fixtures import env_auth  # noqa: E402
from mcp_wire import send_while_reading  # noqa: E402
from golden_values import _free, _machine_paths, _raw_tree, golden_scrub, number_tokens  # noqa: E402

# The launcher picks the slice (http for the static shards); w1a by default.
pg = pgdisposable.Slice.from_env()
GOLDENS = HERE / "goldens"
HEADERS_COMPARED = ("content-type", "cache-control", "location", "content-security-policy",
                    "x-frame-options", "referrer-policy", "x-content-type-options", "x-pl-board")
# (table, column) values that are wall-clock or random by construction.
DB_NONDETERMINISTIC = {
    ("relations", "created_at"): "clock: wall clock per row (storage/postgres.py:765)",
    ("retrieval_events", "created_at"): "clock: retrieval event wall clock per row",
    # A search reading an existing slot restamps it (storage/postgres.py
    # slot_reads upsert); on a copy of a real bank both arms read its slots.
    ("slot_reads", "last_read_at"): "clock: wall clock per slot read",
}
# State only the Python side writes during init, owned by later slices. Kind
# "row": a new meta row by key; "warmup": one identified probe and its
# matching sequence increment. Pre-existing primary keys are never waived.
DB_DECLARED = [
    ("row", "meta", "dream_ack_secret_v1", "dream tracking init writes a random secret (W3-H)"),
    ("row", "meta", "curation_listing_spelling_v2", "the listing-spelling carry-over stamps the clock (W2-E)"),
    ("warmup", "retrieval_events", None, "one warmup probe and its sequence increment (W2-D telemetry)"),
]
# Declarations, one file each so that pull requests closing different ones
# never edit the same lines; the PR that emits a key deletes its file.
# declared/health/<key>.json, {"key"}: a /health key only Python can emit,
# owned by a later slice (each is conditional there).
DECLARED = HERE / "declared"


def declaration_slug(text: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")


def load_declarations(kind: str, field: str, directory: Path = DECLARED) -> dict[str, dict]:
    """``directory/kind/*.json`` by ``field``; each file is named for it."""
    found: dict[str, dict] = {}
    for path in sorted((directory / kind).glob("*.json")):
        entry = json.loads(path.read_text(encoding="utf-8"))
        if field not in entry:
            raise ValueError(f"{path}: missing {field!r}; see run_scenarios/README.md")
        name = entry[field]
        if path.stem != declaration_slug(name):
            raise ValueError(f"{path}: {field} {name!r} belongs in {declaration_slug(name)}.json")
        if name in found:
            raise ValueError(f"{path}: {field} {name!r} is declared twice")
        found[name] = entry
    return found


HEALTH_DECLARED_ONLY_PYTHON = set(load_declarations("health", "key"))
NOT_IMPLEMENTED = "not_implemented"
MUTANTS = ["auth-candidate-order", "skip-lease-epoch", "pair-ignores-origin",
           "health-omits-db", "body-limit-off", "tokenless-maintainer-open",
           "no-backoff", "static-redirect", "static-no-csp", "static-traversal-open", "static-wrong-type",
           "static-json-whitespace", "static-string-prefix", "body-limit-inclusive", "text-limit-control", "agents-view-default",
           "mcp-cancel-ignored", "mcp-modern-envelope-ignored",
           "mcp-modern-subscription-id-lost", "mcp-dream-rollback-audit-kept", "trace-no-trace"]

import security_cases

MUTANTS += list(security_cases.CONTROLS)
T_DEFAULT = "tok-default-w1a-0001"


# ---- HTTP ---------------------------------------------------------------------------

# Windows discards a received response when the daemon's reset lands before
# it is read. _exchange keeps a receive waiting while it sends a body, which
# catches nearly all of them, but not all: under full CPU load on the Windows
# dev VM, 68 of 3000 refusals decided on the headers were still lost, and 2
# of 3000 decided after reading a 4 MiB body (2026-10-19, #830). Against the
# fake server of test_body_cases the body-decided loss was 1 in 1200 idle and
# 1 and 6 in 1200 under load there, and hosted run 39253550659 lost 2 in at
# most 50 calls, each on the reader's first read (2026-10-20). Replaying the
# request headers-only recovers the first kind; the second waits for a body
# the replay never sends and fails the case, so the Windows parity step keeps
# a small exposure to it. Hosted runs 39033993990 and 39088038765 failed
# security-open on the first kind before any receive was waiting. Other
# hosts keep received data readable, so there a reset without a response is
# the daemon's own fault and is never replayed.
HOST_DISCARDS_ON_RESET = os.name == "nt"
# How a send ends when the daemon refuses before reading all of the body.
CUT_OFF_BY_REFUSAL = (BrokenPipeError, ConnectionResetError, ConnectionAbortedError)


def call(port: int, method: str, path: str, headers=(), body: bytes | None = None,
         timeout: float = 120.0, compare_length: bool = False, body_bytes: bool = False,
         chunked: bool = False, headers_only: bool = False) -> dict:
    options = dict(timeout=timeout, compare_length=compare_length, body_bytes=body_bytes,
                   chunked=chunked)
    try:
        return _exchange(port, method, path, headers, body, headers_only=headers_only, **options)
    except http.client.RemoteDisconnected:
        raise  # a clean EOF before any status is the daemon's own close
    except (ConnectionResetError, ConnectionAbortedError) as lost:
        if not body or headers_only or not HOST_DISCARDS_ON_RESET:
            raise
        # Replay the same request line, headers and framing without the body:
        # a refusal decided on headers answers again, while a daemon that
        # closes without answering, or waits for the body, still fails here.
        # The replay is recorded in the case row (compare_case).
        try:
            replay = _exchange(port, method, path, headers, body, headers_only=True, **options)
        except Exception as failed:
            raise RuntimeError(f"{type(lost).__name__}: {lost}; headers-only replay: "
                               f"{type(failed).__name__}: {failed}") from lost
        print(f"transport: {method} {path} lost its response to {type(lost).__name__} ({lost}); "
              f"headers-only replay answered {replay['status']}", file=sys.stderr, flush=True)
        replay["_transport_replay"] = f"{type(lost).__name__}: {lost}"
        return replay


def _exchange(port: int, method: str, path: str, headers, body: bytes | None, *,
              timeout: float, compare_length: bool, body_bytes: bool, chunked: bool,
              headers_only: bool) -> dict:
    started_at = time.time()
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    c.putrequest(method, path, skip_host=any(k.lower() == "host" for k, _ in headers),
                 skip_accept_encoding=True)
    for k, v in headers:
        c.putheader(k, v)
    data = body
    if body is not None and chunked:
        c.putheader("Transfer-Encoding", "chunked")
        width = max(1, (len(body) + 3) // 4)
        data = (body[i:i + width] for i in range(0, len(body), width))
    elif body is not None:
        c.putheader("Content-Length", str(len(body)))
    if body and not headers_only:
        # A daemon that refuses a body and closes with the rest of it unread
        # makes its stack reset the connection, and Windows discards a
        # received response the reset overtakes before it is read. The Rust
        # daemon did so until #860 (it now discards the rest and closes by
        # lingering; the Python daemon never did), and this harness also
        # drives fixture servers that still do. Read after the send,
        # 1024 of 2000 refusals were lost on a Windows 11 host (2026-10-19):
        # 882 of 1000 decided on the headers, 142 of 1000 after reading a
        # 4 MiB body, chunked or not. A receive already waiting before the
        # body is sent, as mcp_wire posts it, lost 0 of 2000 there (#830);
        # elsewhere a small residual remains (HOST_DISCARDS_ON_RESET). A send
        # cut off by the refusal is not an error when the response is
        # complete; with no complete response the read's error is raised,
        # for call() to judge. Any other send failure, such as a timeout
        # because the daemon answered early but never read the body, still
        # fails the case.
        try:
            r, raw, send_exc = send_while_reading(c, method, data, encode_chunked=chunked)
            if send_exc is not None and not isinstance(send_exc, CUT_OFF_BY_REFUSAL):
                raise send_exc
        except Exception:
            c.close()
            raise
        return _response(c, r, raw, path, started_at, compare_length, body_bytes)
    try:
        if headers_only:
            c.endheaders()
        else:
            c.endheaders(data, encode_chunked=chunked)
    except CUT_OFF_BY_REFUSAL:
        # A server can send its refusal before the request finishes. Read
        # that response; a missing or failed response remains a case error.
        pass
    if headers_only:
        try:
            c.sock.settimeout(min(timeout, 5.0))
            deadline = time.monotonic() + min(timeout, 5.0)
            while True:
                prefix = c.sock.recv(16, socket.MSG_PEEK)
                if len(prefix) >= 12:
                    if prefix[9:12] == b"100":
                        raise RuntimeError("early refusal sent an interim 100 Continue")
                    break
                if not prefix or time.monotonic() >= deadline:
                    raise RuntimeError("early refusal did not send a final status")
                time.sleep(0.001)
        except Exception:
            c.close()
            raise
    try:
        r = c.getresponse()
        raw = r.read()
    except Exception:
        c.close()
        raise
    return _response(c, r, raw, path, started_at, compare_length, body_bytes)


def _response(c, r, raw: bytes, path: str, started_at: float, compare_length: bool,
              body_bytes: bool) -> dict:
    hdrs = {k.lower(): v for k, v in r.getheaders() if k.lower() in HEADERS_COMPARED
            or (compare_length and k.lower() == "content-length")}
    ctype = hdrs.get("content-type", "")
    if ctype.startswith("application/json") and not body_bytes:
        try:
            payload = {"json": json.loads(raw), "raw": raw.decode("utf-8")}
        except ValueError:
            payload = {"bytes": raw.decode("latin-1")}
    else:
        payload = {"bytes": raw.decode("latin-1")}
    c.close()
    if path == "/api/agents?view=coordination" and isinstance(payload.get("json"), dict) \
            and "snapshot_at" in payload["json"]:
        payload["_clock_window"] = [started_at, time.time()]
    return {"status": r.status, "headers": hdrs, **payload}


def bearer(token: str) -> tuple[str, str]:
    return ("Authorization", f"Bearer {token}")


# ---- normalizers (rule-based, recorded with the goldens) -------------------------------

def normalize_memory(reading: dict) -> dict:
    """Free readings retain the oracle's per-source keys and scalar kinds."""
    invalid = {"invalid_memory": reading}
    rss = {"rss_bytes", "rss_peak_bytes"}
    source = reading.get("source")
    if source == "unavailable":
        return reading if set(reading) == {"source"} else invalid
    if source == "process":
        required, optional = {"source", "near_limit"}, rss
        if reading.get("near_limit") is not None or not (rss & set(reading)):
            return invalid
    elif source == "cgroup":
        required = {"source", "current_bytes", "working_set_bytes", "limit_bytes",
                    "used_fraction", "near_limit", "events"}
        optional = rss | {"anon_bytes", "file_bytes"}
        limit, fraction, flag = (reading.get(k) for k in ("limit_bytes", "used_fraction", "near_limit"))
        if limit is not None and type(limit) is not int:
            return invalid
        if limit:
            if type(fraction) is not float or type(flag) is not bool:
                return invalid
        elif fraction is not None or flag is not None:
            return invalid
        events = reading.get("events")
        if not isinstance(events, dict) or not set(events) <= {"max", "oom", "oom_kill"} \
                or any(type(v) is not int for v in events.values()):
            return invalid
    else:
        return invalid
    if not required <= set(reading) <= required | optional:
        return invalid
    counts = (rss | {"current_bytes", "working_set_bytes", "anon_bytes", "file_bytes"}) & set(reading)
    if any(type(reading[k]) is not int for k in counts):
        return invalid
    out = dict(reading)
    for k in counts:
        out[k] = "<free int>"
    if source == "cgroup":
        out["limit_bytes"] = None if limit is None else "<free int>"
        out["used_fraction"] = None if fraction is None else "<free float>"
        out["near_limit"] = None if flag is None else "<free bool>"
        out["events"] = {k: "<free int>" for k in events}
    return out


def normalize_health(body: dict, declared: list[str], *, golden: bool = False) -> dict:
    body = json.loads(json.dumps(body))
    for k in sorted(HEALTH_DECLARED_ONLY_PYTHON & set(body)):
        declared.append(f"health.{k} (python only)")
        body.pop(k)
    # Free values are replaced only where present: a missing key must still diff.
    if isinstance(body.get("version"), str):
        body["version"] = "<free str>"
    if isinstance(body.get("updates"), dict):
        u = body["updates"]
        if isinstance(u.get("checked_at"), (int, float)) and not isinstance(u.get("checked_at"), bool):
            u["checked_at"] = "<free number>"
        if "latest_release" in u and (u["latest_release"] is None or isinstance(u["latest_release"], str)):
            u["latest_release"] = "<free str|null>"
    lb = body.get("last_backup")
    if isinstance(lb, dict) and isinstance(lb.get("age_hours"), (int, float)) \
            and not isinstance(lb.get("age_hours"), bool):
        lb["age_hours"] = "<free number>"  # measured against the clock at answer time
    # A recorded oracle is already normalized. The raw candidate always
    # validates its kinds, including strings that imitate our placeholders.
    if not golden and isinstance(body.get("memory"), dict):
        body["memory"] = normalize_memory(body["memory"])
    if isinstance(body.get("db"), str) and body["db"].startswith("error: "):
        body["db"] = "error: <free>"
    for key in ("init_refusal", "not_ready"):
        if isinstance(body.get(key), str):
            # The reason text is free (spec L); its kind, before the first ": ", is not.
            body[key] = body[key].split(": ", 1)[0][:60] + ": <free>"
    emb = body.get("embedder")
    if isinstance(emb, dict) and set(emb) == {"backend", "device", "dtype"} \
            and emb["backend"] in ("torch", "onnx") and (emb["dtype"] is None or isinstance(emb["dtype"], str)):
        # Backend-dependent: Python reports dtype null for ONNX and a string for torch.
        body["embedder"] = {"device": emb["device"], "backend": "<torch|onnx>", "dtype": "<str|null>"}
    return body


def seed_clock_scrub(resp: dict) -> dict:
    """Golden replay only: entries seeded into a template carry the moment
    they were seeded, which a later replay cannot reproduce."""
    resp = json.loads(json.dumps(resp))
    body = resp.get("json")
    if isinstance(body, dict) and isinstance(body.get("entries"), list):
        for e in body["entries"]:
            if isinstance(e, dict):
                for k in ("timestamp", "superseded_at"):
                    if isinstance(e.get(k), (int, float)) and not isinstance(e.get(k), bool):
                        e[k] = "<seed clock>"
    return resp


def normalize_search(body: dict) -> dict:
    """Scores and access counts are free (spec.md "Free"); presence and type are not."""
    for e in body.get("entries", []) if isinstance(body.get("entries"), list) else []:
        if isinstance(e, dict):
            if isinstance(e.get("score"), (int, float)) and not isinstance(e["score"], bool):
                e["score"] = "<free number>"
            if isinstance(e.get("access_count"), int) and not isinstance(e["access_count"], bool):
                e["access_count"] = "<free int>"
    return body


def snapshot_clock_valid(resp: dict) -> bool:
    window = resp.get("_clock_window")
    body = resp.get("json")
    value = body.get("snapshot_at") if isinstance(body, dict) else None
    return (isinstance(window, list) and len(window) == 2
            and all(type(t) in (int, float) for t in window)
            and type(value) in (int, float) and window[0] <= value <= window[1])


# Per-route response scrubs registered by run_scenarios/ modules
# (register_response_scrub), by unquoted path without the query.
RESPONSE_SCRUBS: dict = {}


def register_response_scrub(path: str, scrub) -> None:
    """Normalize every answer for ``path`` with ``scrub(resp) -> resp``."""
    if path in RESPONSE_SCRUBS:
        raise ValueError(f"a response scrub for {path} is already registered")
    RESPONSE_SCRUBS[path] = scrub


STATS_CLOCKS = (("retrieval_log", "last_event_at"), ("last_true_drop", "at"))


def stats_clocks(resp: dict):
    """Only the two wall clocks already free in the memory_stats comparator."""
    body = resp.get("json")
    if resp.get("status") == 200 and isinstance(body, dict):
        for parent, leaf in STATS_CLOCKS:
            value = body.get(parent)
            if isinstance(value, dict) and leaf in value:
                yield value, leaf


def normalize_response(resp: dict, path: str, declared: list[str], *, golden: bool = False) -> dict:
    resp = json.loads(json.dumps(resp))
    if urllib.parse.unquote(path.split("?")[0]) == "/api/stats":
        for parent, leaf in stats_clocks(resp):
            if type(parent[leaf]) is float and math.isfinite(parent[leaf]):
                parent[leaf] = "<stats clock>"
    if path == "/api/agents?view=coordination" and snapshot_clock_valid(resp):
        resp["json"]["snapshot_at"] = "<request clock>"
    resp.pop("_clock_window", None)
    resp.pop("_transport_replay", None)
    if urllib.parse.unquote(path.split("?")[0]) == "/health" and "json" in resp:
        resp["json"] = normalize_health(resp["json"], declared, golden=golden)
    if urllib.parse.unquote(path.split("?")[0]) == "/api/search" and isinstance(resp.get("json"), dict):
        resp["json"] = normalize_search(resp["json"])
    scrub = RESPONSE_SCRUBS.get(urllib.parse.unquote(path.split("?")[0]))
    if scrub is not None:
        resp = scrub(resp)
    if "json" in resp and isinstance(resp["json"], dict) and resp["status"] in (400, 500):
        err = resp["json"].get("error")
        if isinstance(err, str) and err.startswith("memory bank not ready: "):
            # service.py:1430: the reason text is free, the shape is not.
            ok = re.fullmatch(r"memory bank not ready: .+ \(next retry in \d+s\)", err, re.S)
            resp["json"]["error"] = "memory bank not ready: <reason> (next retry in <n>s)" if ok else err
            return resp
        # Free wording for 400/500 messages that are not public codes.
        if isinstance(err, str) and (" " in err or ":" in err):
            resp["json"]["error"] = "<free text>"
    return resp


def raw_diffs(py: dict, rs: dict, normalized: dict) -> list[str]:
    """What a by-value comparison cannot see: number spellings, key order
    and ``ensure_ascii``, everywhere the normalized value is not free."""
    if "raw" not in py or "raw" not in rs:
        return []
    out = []
    if py["raw"].isascii() != rs["raw"].isascii():
        out.append(f"raw: ensure_ascii differs (python ascii={py['raw'].isascii()}, rust ascii={rs['raw'].isascii()})")

    def walk(a, b, n, path):
        if _free(n):
            return
        if isinstance(n, dict) and isinstance(a, tuple) and a[0] == "obj" and isinstance(b, tuple) and b[0] == "obj":
            ka = [k for k, _ in a[1] if k in n]
            kb = [k for k, _ in b[1] if k in n]
            if ka != kb:
                out.append(f"raw {path}: key order python {ka} vs rust {kb}")
            da, db = dict(a[1]), dict(b[1])
            for k, v in n.items():
                if k in da and k in db:
                    walk(da[k], db[k], v, f"{path}.{k}")
        elif isinstance(n, list) and isinstance(a, list) and isinstance(b, list):
            for i, (x, y, m) in enumerate(zip(a, b, n)):
                walk(x, y, m, f"{path}[{i}]")
        elif isinstance(a, tuple) and a[0] == "num" and isinstance(b, tuple) and b[0] == "num":
            if a[1] != b[1]:
                out.append(f"raw {path}: number python {a[1]} vs rust {b[1]}")
        elif isinstance(n, str) and isinstance(a, str) and a == n:
            # The literal as json.dumps (ensure_ascii) writes it must be in
            # the Rust body: isascii() alone cannot see DEL or escape style.
            want = json.dumps(n)
            if want in py["raw"] and want not in rs["raw"]:
                out.append(f"raw {path}: string not written as json.dumps writes it: {want[:80]}")
    walk(_raw_tree(py["raw"]), _raw_tree(rs["raw"]), normalized.get("json"), "")
    return out


def diff_values(a, b, path="") -> list[str]:
    if isinstance(a, dict) and isinstance(b, dict):
        out = []
        for k in sorted(set(a) | set(b)):
            if k not in b:
                out.append(f"{path}.{k}: only in python")
            elif k not in a:
                out.append(f"{path}.{k}: only in rust")
            else:
                out += diff_values(a[k], b[k], f"{path}.{k}")
        return out
    if isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
        return [d for i, (x, y) in enumerate(zip(a, b)) for d in diff_values(x, y, f"{path}[{i}]")]
    # Type-strict: Python's True == 1 and 1 == 1.0 must still diff on the wire.
    if type(a) is not type(b) or a != b:
        return [f"{path}: python {json.dumps(a)[:200]} vs rust {json.dumps(b)[:200]}"]
    return []


# ---- scenarios ------------------------------------------------------------------------

class Scenario:
    name = ""
    case_in_flight: str | None = None  # named by a scenario error
    config_yaml: str | None = None
    env: dict[str, str] = {}
    settle = True          # wait until both report db + embedder
    snapshot_settle = True  # early HTTP witnesses still wait before measuring bank state
    # What Daemon.start waits for before any case (pseudolife_memory/
    # readiness.py): None is /health `ready: true` (initialized, stored
    # principals loaded). A daemon that never becomes ready by design waits
    # for the stages it can still finish, so /health `pending` is the same
    # in every run: ("principals",) on a reachable bank whose init is
    # refused or blocked, () (the first HTTP answer) on an unreachable one.
    start_stages: tuple[str, ...] | None = None
    hold_lease = False     # take each bank's writer lease before the daemons start
    unreachable_database = False  # HTTP-only cases never initialize storage/models
    read_only_bank = False
    golden_replay = False
    # Whether a golden holds the bank as well: None for every scenario whose
    # bank starts empty. False suits one that checks its own rows, because a
    # whole bank changes with every schema version.
    golden_db_state: bool | None = None
    native_validation = False  # the timeline validates Rust against an independent contract
    ci_fixture = False
    settle_with_search = False
    # Per side, the arm's captured clock windows for dbstate.normalize: set
    # by the runner before each bank-state normalization.
    clock_windows: dict | None = None

    def clock_window(self, side: str) -> list | None:
        return (self.clock_windows or {}).get(side)

    def timeline(self, procs: dict, holders: list) -> list[dict]:
        """Scenarios whose answers depend on time (lease, backoff, reaper):
        return cases already answered (``_answers``), or [] to use cases()."""
        return []

    def prepare_template(self, dsn: str) -> None:
        """Seed the template bank through Python's own write paths."""

    def prepare_home(self, home: Path) -> dict[str, str]:
        """Optional per-arm files/environment, confined to the disposable home."""
        if not self.ci_fixture:
            return {}
        # Gate/auth/recovery CI needs an embedder, not a downloaded model;
        # both arms use the existing 1,024-dimensional offline fixture.
        import onnxruntime
        import yaml
        from embedding_fixture import create
        model = home / "model"
        create(model, dimension=1024)
        path = home / "data/config.yaml"
        config = yaml.safe_load(path.read_text(encoding="utf-8")) if path.exists() else {}
        config = config or {}
        config["embedding"] = {"model_name": str(model), "backend": "onnx", "device": "cpu",
                               "cpu_dtype": "fp32", "query_prefix": "", "max_seq_length": 32}
        path.write_text(yaml.safe_dump(config), encoding="utf-8")
        runtime = Path(onnxruntime.__file__).parent / "capi"
        library = runtime / "onnxruntime.dll" if os.name == "nt" else next(runtime.glob("libonnxruntime.so.*"))
        return {"ORT_DYLIB_PATH": str(library), "PSEUDOLIFE_DAEMON_ONNX_DIR": str(model),
                "PSEUDOLIFE_DAEMON_ORT_THREADS": "1", "OMP_NUM_THREADS": "1",
                "TOKENIZERS_PARALLELISM": "false"}

    def cleanup_home(self, home: Path) -> None:
        """Restore fixture permissions before a later pass removes the home."""

    def cases(self) -> list[dict]:
        return []

    def normalize_db(self, state: dict, before: dict, side: str) -> dict:
        return dbstate.normalize(state, DB_NONDETERMINISTIC, before)

    def snapshot_db(self, dsn: str) -> dict:
        return dbstate.dump(dsn)

    def validate_snapshot(self, state: dict, before: dict) -> None:
        """Check a native scenario's final bank against its seed and contract."""

    def configure_daemons(self, procs: dict) -> None:
        """Optional explicit dependency seams, declared by the scenario."""



def case(name, method, path, headers=(), body=None, declared=None):
    return {"name": name, "method": method, "path": path, "headers": list(headers),
            "body": body, "declared": declared}


class LeaseHeld(Scenario):
    """Another session holds the writer lease from before the start: /health
    is 503 and names the holder, a call is refused with the time of the next
    try, and the daemon is ready once the lease is free, without a restart.

    Rust alone, against the values below, like ``DbLost``."""
    name = "lease-held"
    native_validation = True
    settle = False
    start_stages = ("principals",)  # the held lease keeps init not_ready until the timeline releases it
    hold_lease = True
    HOLDER = "another process holds the writer lease on bank"
    HELD = {"status": "degraded", "ready": False, "pending": ["init"], "not_ready": HOLDER}
    REFUSED = {"error": f"memory bank not ready: {HOLDER} (next retry in <n>s)"}
    SERVING = {"status": "ok", "ready": True, "pending": []}
    WAIT_S = 90

    def __init__(self):
        self.env = {"PSEUDOLIFE_MCP_TOKEN": T_DEFAULT}

    def prepare_home(self, home):
        self.ci_fixture = True  # needs an embedder to become ready, not a real model
        return super().prepare_home(home)

    def timeline(self, procs, holders):
        port = procs["rust"].port
        search = "/api/search?q=x"

        def until(done):
            """The last /health answer, once ``done`` or after ``WAIT_S``."""
            deadline = time.monotonic() + self.WAIT_S
            while True:
                got = call(port, "GET", "/health")
                if done(got.get("json") or {}) or time.monotonic() > deadline:
                    return got
                time.sleep(0.2)

        def said(text):
            """A message without the bank, the backend and the seconds it names."""
            before, held, after = text.partition(self.HOLDER)
            retry = re.search(r" \(next retry in \d+s\)$", after)
            return before + held + (" (next retry in <n>s)" if retry else "") if held else text

        def checked(label, path, got, status, want):
            body = got.get("json") or {}
            seen = {k: said(body[k]) if isinstance(body[k], str) else body[k] for k in want if k in body}
            c = case(label, "GET", path)
            c["_answers"] = ({"status": status, "json": want}, {"status": got["status"], "json": seen})
            return c

        out = self.partial = [
            checked("health while the lease is held", "/health", until(lambda b: b.get("not_ready")), 503, self.HELD)]
        out.append(checked("search before the next try", search,
                           call(port, "GET", search, [bearer(T_DEFAULT)]), 500, self.REFUSED))
        release(holders)
        if self.settle_with_search:
            # A deliberate break runs: without its backoff the daemon does not
            # try again by itself, and a call makes it.
            call(port, "GET", search, [bearer(T_DEFAULT)])
        out.append(checked("health after the lease is free", "/health",
                           until(lambda b: b.get("ready")), 200, self.SERVING))
        return out


def assert_disposable(conn) -> None:
    """The server's own name for this database must be a disposable one
    before the harness alters or deletes anything in it."""
    from rust.harness_support.database_guard import assert_disposable_database
    name = assert_disposable_database(conn)
    if not pg.DISPOSABLE_NAME.fullmatch(name):
        raise RuntimeError(f"refusing to modify non-disposable database {name!r}")


def take_leases(dsns):
    import psycopg
    holders = []
    for dsn in dsns:
        conn = psycopg.connect(dsn, autocommit=True)
        conn.execute("SELECT pg_advisory_lock(hashtextextended('pseudolife-bank-writer', 0))")
        holders.append(conn)
    return holders


def release(holders):
    for h in holders:
        # PostgreSQL lets go of a closed session's lock a moment later.
        with h:
            h.execute("SELECT pg_advisory_unlock_all()")
    holders.clear()


class DbLost(Scenario):
    """Storage exists, then the database refuses new connections: /health's
    ping, which opens a connection of its own, fails (degraded, 503); allowed
    again, the daemon is ready without a restart.

    Rust alone, against the values below: the rest of /health is not what
    this scenario is about, and it changes with every release."""
    name = "db-lost"
    native_validation = True
    REFUSED = {"status": "degraded", "db": "error: <free>", "ready": False, "pending": []}
    SERVING = {"status": "ok", "db": "ok", "ready": True, "pending": []}

    def __init__(self):
        self.env = {"PSEUDOLIFE_MCP_TOKEN": T_DEFAULT}

    def prepare_home(self, home):
        self.ci_fixture = True  # needs an embedder to become ready, not a real model
        return super().prepare_home(home)

    def timeline(self, procs, holders):
        import psycopg

        def health(label, status, want):
            got = call(procs["rust"].port, "GET", "/health")
            body = got.get("json") or {}
            c = case(label, "GET", "/health")
            c["_answers"] = ({"status": status, "json": want},
                             {"status": got["status"], "json": {k: body[k] for k in want if k in body}})
            return c

        db = pg.name(f"{pg.PREFIX}db_lost_rs")
        if not pg.DISPOSABLE_NAME.fullmatch(db):
            raise RuntimeError(f"refusing to fence non-disposable database {db!r}")
        with psycopg.connect(pg.dsn(pg.name(f"{pg.PREFIX}db_lost_t")), autocommit=True) as conn:
            assert_disposable(conn)
            conn.execute(f'ALTER DATABASE "{db}" WITH ALLOW_CONNECTIONS false')
            try:
                refused = health("health while the database refuses connections", 503, self.REFUSED)
            finally:
                conn.execute(f'ALTER DATABASE "{db}" WITH ALLOW_CONNECTIONS true')
        return [refused, health("health after connections are allowed again", 200, self.SERVING)]


class StaticBuild(Scenario):
    """Every file in the committed Console build, with no storage/model dependency."""
    name = "static-build"
    settle = False
    start_stages = ()  # no database: never initializes
    unreachable_database = True
    read_only_bank = True
    env = {"PSEUDOLIFE_MCP_TOKEN": T_DEFAULT,
           "PL_HARNESS_STATIC_DIR": str(daemons.CONSOLE_DIST)}

    def cases(self):
        root = daemons.CONSOLE_DIST
        assert not (root / "next").exists(), "the oracle has no /ui/next build"
        c = [case("root " + method, method, "/") for method in ("GET", "POST", "PUT")]
        c += [case("static " + path, "GET", path) for path in
              ("/ui", "/ui/", "/ui/assets/", "/ui/next/", "/ui/graph/view",
               "/ui/%2e%2e/pyproject.toml", "/ui/../pyproject.toml", "/ui/a%00b")]
        built = [case("built " + p.relative_to(root).as_posix(), "GET",
                      "/ui/" + urllib.parse.quote(p.relative_to(root).as_posix()))
                 for p in sorted(root.rglob("*")) if p.is_file()]
        for b in built:
            b["static_contract"] = True
        c += built
        c += [case("static " + method, method, "/ui/theme.js") for method in ("POST", "HEAD")]
        return c


class StaticPaths(StaticBuild):
    name = "static-paths"
    golden_replay = True

    def timeline(self, procs, holders):
        yield from self.cases()
        if type(self) is StaticPaths and os.name != "nt":
            for d in procs.values():
                index = d.cwd / "static" / "index.html"
                index.unlink()
                index.symlink_to(d.cwd / "outside" / "secret.txt")
            for path in ("/ui/", "/ui/unknown/route"):
                yield case("outside index " + path, "GET", path)
            for d in procs.values():
                index = d.cwd / "static" / "index.html"
                index.unlink()
                index.symlink_to("sub/index.html")
            yield case("inside index fallback", "GET", "/ui/unknown/route")
            for d in procs.values():
                index = d.cwd / "static" / "index.html"
                index.unlink()
                index.symlink_to("index.html")
            for path in ("/ui/", "/ui/unknown/route"):
                yield case("index loop " + path, "GET", path)

    def prepare_home(self, home):
        root = home / "static"
        (root / "sub").mkdir(parents=True)
        for name, body in {"index.html": b"shell", "notice.txt": b"notice",
                           "sub/index.html": b"directory", "image.svg": b"<svg/>",
                           "data.json": b'{"a": 1}', "unknown.pl_http_unknown": b"opaque"}.items():
            (root / name).write_bytes(body)
        outside = home / "outside"
        outside.mkdir()
        (outside / "secret.txt").write_bytes(b"outside")
        sibling = home / "static-x"
        sibling.mkdir()
        (sibling / "secret.txt").write_bytes(b"sibling")
        # Junctions are available without Windows symlink privileges. File
        # symlinks are exercised on Linux; both arms get the same fixtures.
        if os.name == "nt":
            import subprocess
            subprocess.run(["cmd", "/c", "mklink", "/J", str(root / "escape"), str(outside)],
                           check=True, capture_output=True)
            subprocess.run(["cmd", "/c", "mklink", "/J", str(root / "prefix-escape"), str(sibling)],
                           check=True, capture_output=True)
        else:
            (root / "escape").symlink_to(outside, target_is_directory=True)
            (root / "prefix-escape").symlink_to(sibling, target_is_directory=True)
            (root / "notice.js").symlink_to(root / "notice.txt")
            (root / "loop-a").symlink_to("loop-b")
            (root / "loop-b").symlink_to("loop-a")
            (root / "unreadable.txt").write_bytes(b"unreadable")
            (root / "unreadable.txt").chmod(0)
            (root / "linked-index").mkdir()
            (root / "linked-index" / "index.html").symlink_to(outside / "secret.txt")
            (root / "inside-index").mkdir()
            (root / "inside-index" / "index.html").symlink_to("../notice.txt")
            (root / "unsearchable").mkdir()
            (root / "unsearchable" / "child.txt").write_bytes(b"hidden")
            (root / "unsearchable").chmod(0)
        return {"PL_HARNESS_STATIC_DIR": str(root), "PSEUDOLIFE_DAEMON_STATIC_DIR": str(root)}

    def cases(self):
        paths = ["/ui/", "/ui/sub", "/ui/sub/", "/ui/missing", "/ui/image.svg",
                 "/ui/data.json", "/ui/unknown.pl_http_unknown", "/ui/../outside/secret.txt",
                 "/ui/%2e%2e/outside/secret.txt", "/ui/escape/secret.txt",
                 "/ui/escape/missing", "/ui/escape/../static/index.html",
                 "/ui/escape/../index.html"]
        paths += ["/ui/../static-x/secret.txt", "/ui/%2e%2e%2fstatic-x%2fsecret.txt",
                  "/ui/%2e%2e%5cstatic-x%5csecret.txt", "/ui/%2f__pl_http_outside%2ffile",
                  "/ui/%5c__pl_http_outside%5cfile", "/ui/notice.txt.", "/ui/notice.txt%20",
                  "/ui/C:index.html", "/ui/C:%5c__pl_http_outside%5cfile",
                  "/ui/%5c%5c127.0.0.1%5cpl_http_missing_share%5cfile",
                  "/ui/%5c%5c.%5cpipe%5cpl_http_missing_pipe"]
        paths += ["/ui/a*b", "/ui/a%7Cb", "/ui/%3C", "/ui/..%20/outside/secret.txt",
                  "/ui/..%20/static/index.html", "/ui/sub/..%20/notice.txt"]
        paths += ["/ui/../static/index.html", "/ui/../outside/../static/index.html",
                  "/ui/a/../../static/js/app.js", "/ui/js/../index.html",
                  "/ui/a/./b/../c.css", "/ui/COM0.js", "/ui/lpt0.css",
                  "/ui/prefix-escape/secret.txt"]
        if os.name == "nt":
            drive = daemons.scratch_root().drive.upper()
            paths = [f"/ui/{drive}index.html" if p == "/ui/C:index.html" else p for p in paths]
            other = "R" if drive == "Q:" else "Q"
            paths += [f"/ui/{other}:x", f"/ui/{other}:%5capp%5cstatic%5cx",
                      f"/ui/%5c%5c%3f%5c{other}:%5cx"]
            paths += ["/ui/NUL", "/ui/nul.txt", "/ui/a/CON", "/ui/COM1.js",
                      "/ui/lpt9.css", "/ui/COM%C2%B9", "/ui/AUX%20.txt", "/ui/CONOUT$",
                      "/ui/index.html:private", "/ui/a:b/index.html",
                      "/ui/..%5cstatic%5cindex.html", "/ui/C:..%5cstatic%5cindex.html"]
        odd_segments = (".. .", ".. ..", "... ", ".... ", ". .")
        paths += ["/ui/" + urllib.parse.quote(p) + "/notice.txt" for p in odd_segments]
        if os.name != "nt":
            paths += ["/ui/notice.js", "/ui/loop-a", "/ui/unreadable.txt",
                      "/ui/linked-index", "/ui/linked-index/index.html",
                      "/ui/linked-index/", "/ui/inside-index"]
            paths.append("/ui/unsearchable/child.txt")
        out = [case("path " + p, "GET", p) for p in paths]
        if os.name == "nt":
            for c in out:
                if "..%20/" in c["path"]:
                    c["refusal_policy"] = "parent-space-refusal"
                if any("/" + urllib.parse.quote(p) + "/" in c["path"] for p in odd_segments):
                    c["refusal_policy"] = "parent-space-refusal"
        return out

    def cleanup_home(self, home):
        if os.name != "nt":
            blocked = home / "static" / "unsearchable"
            if blocked.exists():
                blocked.chmod(0o700)


class StaticMissing(StaticPaths):
    name = "static-missing"

    def prepare_home(self, home):
        env = super().prepare_home(home)
        (home / "static" / "index.html").unlink()
        return env

    def cases(self):
        return [case("no index " + p, "GET", p) for p in ("/ui", "/ui/", "/ui/missing", "/ui/sub")]


class StaticRootLink(StaticPaths):
    name = "static-root-link"

    def prepare_home(self, home):
        super().prepare_home(home)
        (home / "serve").mkdir()
        alias = home / "serve" / "console"
        if os.name == "nt":
            import subprocess
            subprocess.run(["cmd", "/c", "mklink", "/J", str(alias), str(home / "static")],
                           check=True, capture_output=True)
        else:
            alias.symlink_to(home / "static", target_is_directory=True)
        return {"PL_HARNESS_STATIC_DIR": str(alias), "PSEUDOLIFE_DAEMON_STATIC_DIR": str(alias)}

    def cases(self):
        out = [case("linked root " + p, "GET", p) for p in
                ("/ui", "/ui/notice.txt", "/ui/missing", "/ui/escape/missing",
                 "/ui/../static/index.html", "/ui/%2e%2e/static/index.html")]
        return out


class BodyLimits(Scenario):
    name = "body-limits"
    settle = False
    start_stages = ()  # no database: never initializes
    unreachable_database = True
    read_only_bank = True
    env = {"PSEUDOLIFE_MCP_TOKEN": T_DEFAULT}

    def cases(self):
        import body_cases
        return body_cases.cases(case, bearer(T_DEFAULT))


class BodyViewOpen(BodyLimits):
    name = "body-view-open"
    env = {}

    def cases(self):
        import body_cases
        return body_cases.view_cases(case)


class BodyTextWindow(BodyLimits):
    name = "body-text-window"

    def cases(self):
        import body_cases
        return body_cases.text_window_cases(case, bearer(T_DEFAULT))


class BodyPairBudget(BodyLimits):
    name = "body-pair-budget"

    def cases(self):
        import body_cases
        return body_cases.pair_budget_cases(case)


class SecurityOpen(Scenario):
    name = "security-open"
    settle = False
    start_stages = ()  # no database: never initializes
    unreachable_database = True
    read_only_bank = True

    def cases(self):
        import security_cases
        return security_cases.open_cases(case)


class SecurityClosed(SecurityOpen):
    name = "security-closed"

    def __init__(self):
        import security_cases
        self.env = {"PSEUDOLIFE_MCP_TOKEN": security_cases.TOKEN,
                    "PSEUDOLIFE_MCP_TOKENS": "junk,rejected-map-token:default"}

    def cases(self):
        import security_cases
        return security_cases.closed_cases(case)


class SecurityEncodings(SecurityOpen):
    name = "security-encodings"
    config_yaml = "coordination:\n  allowed_principals: [alice]\n"
    env = {"PSEUDOLIFE_MCP_TOKEN": "tok-security-fixture-0001",
           "PSEUDOLIFE_MCP_TOKENS": "caf\u00e9:alice"}

    def cases(self):
        import security_cases
        return security_cases.encoding_cases(case)


class SecurityEncodingPriority(SecurityEncodings):
    name = "security-encoding-priority"
    env = {"PSEUDOLIFE_MCP_TOKEN": "caf\u00c3\u00a9",
           "PSEUDOLIFE_MCP_TOKENS": "caf\u00e9:alice"}

    def cases(self):
        return [c for c in super().cases() if c["name"] == "map before singular authority"]


class SecurityTerminalByte(SecurityOpen):
    name = "security-terminal-byte"
    env = {"PSEUDOLIFE_MCP_TOKEN": "caf\u00e0"}

    def cases(self):
        import security_cases
        return security_cases.ending_cases(case)


SCENARIOS = {s.name: s for s in (SecurityOpen, SecurityClosed, SecurityEncodings,
                                  SecurityEncodingPriority, SecurityTerminalByte,
                                  LeaseHeld, DbLost, StaticBuild, StaticPaths, StaticMissing,
                                  StaticRootLink, BodyLimits, BodyViewOpen, BodyPairBudget, BodyTextWindow)}

from background_sessions import register as register_background_sessions
SCENARIOS.update(register_background_sessions(sys.modules[__name__]))
from background_maintenance import register as register_background_maintenance
SCENARIOS.update(register_background_maintenance(sys.modules[__name__]))

RUN_SCENARIOS = HERE / "run_scenarios"


def load_scenario_families(directory: Path = RUN_SCENARIOS, registered: dict | None = None) -> dict[str, type]:
    """Each ``directory/*.py`` module's ``register(harness)`` scenarios, by
    file name then the order register returns them (run_scenarios/README.md);
    a name already in ``registered`` (default SCENARIOS) is refused."""
    registered = SCENARIOS if registered is None else registered
    found: dict[str, type] = {}
    for path in sorted(directory.glob("*.py")):
        spec = importlib.util.spec_from_file_location(f"run_scenarios.{path.stem}", path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module   # dataclasses and pickling look a module up by name
        spec.loader.exec_module(module)
        for scn in module.register(sys.modules[__name__]):
            if scn.name in registered or scn.name in found:
                raise ValueError(f"{path.name}: scenario {scn.name!r} is already registered")
            found[scn.name] = scn
    return found


SCENARIOS.update(load_scenario_families())


# ---- running ---------------------------------------------------------------------------

def rust_env(extra: dict[str, str]) -> dict[str, str]:
    out = dict(extra)
    for key in ("ORT_DYLIB_PATH", "PSEUDOLIFE_DAEMON_ONNX_DIR", "PSEUDOLIFE_DAEMON_MUTANT",
                "PSEUDOLIFE_DAEMON_ORT_THREADS"):
        if os.environ.get(key):
            out.setdefault(key, os.environ[key])
    out.setdefault("PSEUDOLIFE_DAEMON_STATIC_DIR", str(daemons.CONSOLE_DIST))
    return out


def common_env(scn: Scenario, dsn: str) -> dict[str, str]:
    env = {"PSEUDOLIFE_RELEASE_CHECK": "0", "PSEUDOLIFE_PLUGIN_DIR": str(REPO / "plugin")}
    if dsn:
        env["PSEUDOLIFE_MCP_DATABASE_URL"] = dsn
    env.update(scn.env)
    return env


def settled(port: int, token: str | None, *, check_db: bool = True) -> bool:
    """Init finished: health is ok with a db and an embedder, and a blank
    search (which runs ``ensure_init`` under the service lock, then answers
    without touching the bank) succeeds."""
    try:
        body = call(port, "GET", "/health", timeout=30).get("json") or {}
        if not (body.get("status") == "ok" and (not check_db or body.get("db") == "ok")
                and "embedder" in body):
            return False
        r = call(port, "GET", "/api/search?q=", [bearer(token)] if token else [], timeout=300)
        return r["status"] == 200
    except OSError:
        return False


def wait_settled(ports: list[int], timeout: float = 600.0, token: str | None = None,
                 *, check_db: bool = True) -> None:
    deadline = time.monotonic() + timeout
    pending = set(ports)
    while pending and time.monotonic() < deadline:
        pending = {p for p in pending if not settled(p, token, check_db=check_db)}
        if pending:
            time.sleep(2)
    if pending:
        raise RuntimeError(f"daemons on {sorted(pending)} did not settle within {timeout}s")


def scenario_error(exc: BaseException, scn: Scenario) -> str:
    """The exception, with the case in flight and the deepest harness line it passed through.

    A Windows dev VM golden run failed once on a bare "TimeoutError: [WinError
    10060]" that named neither (#830)."""
    where = [f"case {scn.case_in_flight!r}"] if scn.case_in_flight else []
    frames = [f for f in traceback.extract_tb(exc.__traceback__)
              if Path(f.filename).is_absolute() and Path(f.filename).resolve().parent == HERE]
    if frames:
        where.append(f"at {Path(frames[-1].filename).name}:{frames[-1].lineno} in {frames[-1].name}")
    return f"{type(exc).__name__}: {exc}" + (f" ({'; '.join(where)})" if where else "")


def settle_before_cases(scn: Scenario, ports: list[int]) -> None:
    if scn.settle:
        wait_settled(ports, token=scn.env.get("PSEUDOLIFE_MCP_TOKEN"), check_db=not scn.settle_with_search)


def session_end_contract() -> tuple[dict, dict]:
    """(oracle, candidate) answers the invalid-SessionEnd case requires."""
    headers = {"content-type": "application/json; charset=utf-8",
               "cache-control": "no-store", "x-content-type-options": "nosniff"}
    oracle = {"status": 200, "headers": headers, "json": {"ok": True}, "raw": '{"ok": true}'}
    want = {"status": 400, "headers": dict(headers), "json": {"error": "invalid_json"},
            "raw": '{"error": "invalid_json"}'}
    return oracle, want


def compare_case(c: dict, py: dict | None, rs: dict, *, golden: bool = False) -> dict:
    declared: list[str] = []
    # A replayed early refusal (call) is evidence, never part of the comparison.
    replays = {}
    if py is not None and "_transport_replay" in py:
        py = dict(py)
        replays["python"] = py.pop("_transport_replay")
    if "_transport_replay" in rs:
        rs = dict(rs)
        replays["rust"] = rs.pop("_transport_replay")
    row = {"case": c["name"], "method": c["method"], "path": c["path"][:120],
           "python_status": py and py["status"], "rust_status": rs["status"], "diffs": [], "declared": None}
    if replays:
        row["transport_replays"] = replays
    if c.get("static_contract") and py is not None and not golden:
        py = python312_static_contract(c, py, row)
    if c["method"] == "GET" and urllib.parse.unquote(c["path"].split("?")[0]) == "/api/stats":
        for side, response in (("python", py), ("rust", rs)):
            for parent, leaf in stats_clocks(response or {}):
                value = parent[leaf]
                recorded = golden and side == "python" and value == "<stats clock>"
                if value is not None and not recorded and not (type(value) is float and math.isfinite(value)):
                    row["diffs"].append(f"{side}: stats {leaf} must be a finite float or null")
    if c["path"] == "/api/agents?view=coordination":
        for side, response in (("python", py), ("rust", rs)):
            if response and isinstance(response.get("json"), dict) and "snapshot_at" in response["json"]:
                recorded = golden and side == "python" and response["json"]["snapshot_at"] == "<request clock>"
                if not recorded and not snapshot_clock_valid(response):
                    row["diffs"].append(f"{side}: snapshot_at is outside its captured request window")
    if c.get("session_end_invalid_json"):
        row["declared"] = "invalid SessionEnd: Python succeeds without closing; Rust refuses"
        oracle, want = session_end_contract()
        if golden:
            oracle, want = golden_scrub(oracle), golden_scrub(want)
        row["diffs"] = diff_values(oracle, py) + diff_values(want, rs)
        return row
    if c.get("refusal_policy") in {"lexical-outside-root", "parent-space-refusal"}:
        sys.path.insert(0, str(REPO))
        headers = {"content-security-policy": "default-src 'self'; script-src 'self'; "
                   "style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; "
                   "font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; "
                   "frame-ancestors 'none'; form-action 'self'",
                   "x-frame-options": "DENY", "referrer-policy": "no-referrer",
                   "x-content-type-options": "nosniff"}
        headers.update({"content-type": "text/plain", "cache-control": "no-store", "content-length": "9"})
        want = {"status": 403, "headers": headers, "bytes": "forbidden"}
        row["substitution"] = c["refusal_policy"]
        row["diffs"] = diff_values(want, rs)
        return row
    if "expected_status" in c and py is not None and py["status"] != c["expected_status"]:
        row["diffs"].append(f"oracle status {py['status']} differs from contract {c['expected_status']}")
    if "expected_error" in c and c["expected_error"] is not None and py is not None:
        got = py.get("json", {}).get("error")
        if got != c["expected_error"]:
            row["diffs"].append(f"oracle error {got!r} differs from contract {c['expected_error']!r}")
    if "security_priority" in c:
        row["security_priority"] = c["security_priority"]

    if c["declared"]:
        row["declared"] = c["declared"]
        want = {"error": NOT_IMPLEMENTED, "path": urllib.parse.unquote(c["path"].split("?")[0])}
        if rs["status"] != 501 or rs.get("json") != want:
            row["diffs"].append(f"declared case: rust must answer 501 {want}, got {rs['status']} {rs.get('json') or rs.get('bytes', '')[:120]}")
        h = rs["headers"]
        if (h.get("content-type"), h.get("cache-control"), h.get("x-content-type-options")) != \
                ("application/json; charset=utf-8", "no-store", "nosniff"):
            row["diffs"].append(f"declared case: JSON transport headers wrong: {h}")
        return row
    a = normalize_response(py, c["path"], declared, golden=golden)
    b = normalize_response(rs, c["path"], [])
    a.pop("raw", None)
    b.pop("raw", None)
    a.pop("number_tokens", None)
    b.pop("number_tokens", None)
    row["diffs"] += diff_values(a, b)
    if "number_tokens" in py:
        row["diffs"] += diff_values(number_tokens(py, a), number_tokens(rs, b), "number_tokens")
    if not row["diffs"]:
        row["diffs"] = raw_diffs(py, rs, a)
    row["declared_omissions"] = declared
    if row["diffs"]:
        row["raw"] = {"python": py, "rust": rs}
    return row


def run_scenario(scn: Scenario, binary: Path, root: Path, mode: str,
                 candidate: dict | None = None) -> dict:
    tag = scn.name.replace("-", "_")
    try:
        return _run_scenario(scn, binary, root, mode, candidate)
    finally:
        # Only this scenario's three exact names, including seed failure.
        for suffix in ("t", "py", "rs"):
            pg.drop(pg.name(f"{pg.PREFIX}{tag}_{suffix}"))


def _run_scenario(scn: Scenario, binary: Path, root: Path, mode: str,
                  candidate: dict | None = None) -> dict:
    tag = scn.name.replace("-", "_")
    template = pg.name(f"{pg.PREFIX}{tag}_t")
    dsn_t = pg.create(template)
    scn.prepare_template(dsn_t)
    # The banks' state before either daemon touched them: declared writes and
    # clock values are judged against it, so changes to existing rows show.
    before = scn.snapshot_db(dsn_t)
    dbs = {"python": pg.name(f"{pg.PREFIX}{tag}_py"), "rust": pg.name(f"{pg.PREFIX}{tag}_rs")}
    if scn.native_validation:
        del dbs["python"]
    dsns = {k: pg.create(v, template=template) for k, v in dbs.items()}
    if scn.unreachable_database:
        # Port 1: a free port could be the daemon's own, chosen below.
        dsns = {k: f"postgresql://nobody:nothing@127.0.0.1:1/{pg.PREFIX}down" for k in dsns}
    procs = {}
    holders = take_leases(list(dsns.values())) if scn.hold_lease else []
    try:
        if mode == "live" and not scn.native_validation:
            home = daemons.make_home(root, f"{tag}-py", scn.config_yaml)
            env = common_env(scn, dsns["python"])
            env.update(scn.prepare_home(home))
            procs["python"] = daemons.python_daemon(home, daemons.free_port(), daemons.base_env(home, env))
        home = daemons.make_home(root, f"{tag}-rs", scn.config_yaml)
        env = common_env(scn, dsns["rust"])
        env.update(scn.prepare_home(home))
        procs["rust"] = daemons.rust_daemon(binary, home, daemons.free_port(),
                                            daemons.base_env(home, rust_env(env)))
        scn.configure_daemons(procs)
        daemons.start_all(procs, 240, stages=scn.start_stages)
        # Each arm's clock window opens at its daemon's first start (a
        # timeline restart moves started_at_unix) and closes after its dump.
        # A daemon with no start stamp (a test fake) gets no window: exact clocks.
        first_start = {side: getattr(d, "started_at_unix", None) for side, d in procs.items()}
        settle_before_cases(scn, [d.port for d in procs.values()])
        rows = []
        golden_name = scn.name
        if scn.name in {"static-build", "static-paths", "static-root-link"}:
            golden_name += "-windows" if os.name == "nt" else "-linux"
        # A candidate recording may create a golden the scenario never had.
        golden = None
        if mode == "golden" and candidate is None:
            golden = load_golden(golden_name)
        elif mode == "golden" and (GOLDENS / f"{golden_name}.json").is_file():
            try:
                golden = load_golden(golden_name)
            except ValueError:
                # A host adjustment zips cases with responses strictly; a
                # changed case list is the recording's to report, not a crash.
                golden = json.loads((GOLDENS / f"{golden_name}.json").read_text(encoding="utf-8"))
        recorded = golden["responses"] if golden else None
        cases = scn.timeline(procs, holders) or scn.cases()
        for i, c in enumerate(cases):
            scn.case_in_flight = c["name"]
            if c.get("_answers"):
                py_r, rs_r = c["_answers"]
                rs_raw = rs_r
                if py_r is None and mode == "golden":
                    py_r, rs_r = (recorded[i] if recorded and i < len(recorded) else None), golden_scrub(rs_r)
            else:
                # The empty root redirect is chunked by uvicorn, fixed-length
                # by hyper. Static entities use fixed lengths in both arms.
                compare_length = isinstance(scn, StaticBuild) and c["path"] != "/"
                py_r = call(procs["python"].port, c["method"], c["path"], c["headers"], c["body"],
                            compare_length=compare_length, body_bytes=isinstance(scn, StaticBuild),
                            chunked=c.get("chunked", False), headers_only=c.get("headers_only", False)) if "python" in procs else (recorded[i] if recorded and i < len(recorded) else None)
                rs_r = call(procs["rust"].port, c["method"], c["path"], c["headers"], c["body"],
                            compare_length=compare_length, body_bytes=isinstance(scn, StaticBuild),
                            chunked=c.get("chunked", False), headers_only=c.get("headers_only", False))
                rs_raw = rs_r
                if "python" not in procs:
                    rs_r = golden_scrub(rs_r)
                    if type(scn).prepare_template is not Scenario.prepare_template:
                        # A seeded template's entries carry the seeding moment.
                        py_r, rs_r = (seed_clock_scrub(py_r) if py_r is not None else None,
                                      seed_clock_scrub(rs_r))
            if py_r is None and mode == "golden":
                # No recorded response: a new case for a candidate recording
                # (classed by its case count), a difference for a replay.
                missing = [] if candidate is not None else [
                    "no recorded response for this case: the golden predates it"]
                rows.append({"case": c["name"], "method": c["method"], "path": c["path"][:120],
                             "python_status": None, "rust_status": rs_r["status"],
                             "diffs": missing, "declared": c["declared"]})
            elif py_r is None and scn.native_validation:
                if not c.get("_answers"):
                    raise RuntimeError("native validation requires a checked timeline observation")
                rows.append({"case": c["name"], "method": c["method"], "path": c["path"],
                             "python_status": None, "rust_status": rs_r["status"], "diffs": [],
                             "declared": c["declared"]})
            else:
                rows.append(compare_case(c, py_r, rs_r, golden=mode == "golden"))
            if candidate is not None:
                rows[-1]["_candidate"] = (c, rs_raw)
            # A generator timeline runs its next steps before the next case.
            scn.case_in_flight = None
        if not scn.settle and scn.snapshot_settle and not scn.unreachable_database:
            mapped, singular = env_auth(scn.env)
            # Hosted Windows run 38226818257 matched every response of a
            # scenario but compared initialized/empty bank catalogs.
            # Keep requests early; settle before shutdown and the bank-state
            # measurement (including recording). Reuse the recovery wait bound.
            wait_settled([d.port for d in procs.values()], timeout=240,
                         token=singular or next(iter(mapped), None),
                         check_db=not scn.settle_with_search)
    finally:
        release(holders)
        for d in procs.values():
            d.stop()
            scn.cleanup_home(d.cwd)
    states, scrubbed = {}, {}
    unchanged_diffs = []
    sides = dbs if mode != "golden" else {"rust": dbs["rust"]}
    for side, name in sides.items():
        raw = scn.snapshot_db(pg.dsn(name))
        scn.clock_windows = {**(scn.clock_windows or {}),
                             side: ([(first_start[side], time.time())]
                                    if first_start.get(side) is not None else None)}
        out = scrub_declared_rows(raw, before)
        if scn.native_validation:
            scn.validate_snapshot(out["state"], before)
        states[side] = scn.normalize_db(out["state"], before, side)
        scrubbed[side] = out["declared"]
        if scn.read_only_bank:
            # Static serving has no bank writes. Compare the complete
            # catalog/rows to this arm's pre-start state, rather than pin
            # the fixture server's template extensions into its golden.
            changes = dbstate.diff(before, raw)
            unchanged_diffs += [f"{side} changed bank: {d}" for d in changes]
            states[side] = {"unchanged_from_before": not changes}
    # A retrieval event's served scores compare within the search
    # harnesses' tolerance (dbstate.event_scores_free); all else exactly.
    db_diffs = (dbstate.diff(*dbstate.event_scores_free(states["python"], states["rust"]))
                if len(states) == 2 else [])
    db_diffs += unchanged_diffs
    # Checks a replay makes whatever the golden says; a candidate recording
    # never snapshots a run that fails them.
    independent_db = list(db_diffs) if mode == "golden" else []
    # A template seeded at record time holds run-specific values (pairing
    # hashes, seeding timestamps) a replay cannot reproduce: golden mode
    # checks bank state only for scenarios whose bank starts empty.
    seeded_template = type(scn).prepare_template is not Scenario.prepare_template
    checks_db = not seeded_template if scn.golden_db_state is None else scn.golden_db_state
    if mode == "golden" and golden and golden.get("db_state") and checks_db:
        db_diffs += dbstate.diff(golden["db_state"], golden_scrub(states["rust"]))
    result = {"scenario": scn.name, "cases": rows, "db_diffs": db_diffs, "declared_db_writes": scrubbed}
    if candidate is not None:
        result.update(record_from_candidate(scn, golden_name, golden, rows, db_diffs, independent_db,
                                            states.get("rust") if checks_db else None,
                                            seeded_template, binary, candidate.get("write", False)))
    return result


def scrub_declared_rows(state: dict, before: dict) -> dict:
    """Remove declared Python-only init writes from a state (either side),
    only where they are NEW against the pre-start state ``before``; a change
    to or a deletion of an existing row is never scrubbed. The record is
    reported, never diffed."""
    state = copy.deepcopy(state)
    declared = []
    for kind, table, key, why in DB_DECLARED:
        t = state["rows"].get(f"public.{table}")
        if not t:
            continue
        identity = t["columns"].index("key" if table == "meta" else "id")
        old = {json.dumps(r[identity], sort_keys=True)
               for r in dbstate.prior_rows(before, f"public.{table}")}
        new = [r for r in t["rows"] if json.dumps(r[identity], sort_keys=True) not in old]
        if kind == "warmup":
            # The oracle warmup runs search("warmup probe") once. A row alone
            # does not excuse sequence drift: require exactly its one nextval,
            # the original sequence definition, and no extra allocation.
            sequence = table + "_id_seq"
            prior = next((r for r in before["catalog"]["sequences"]
                          if r[:2] == ["public", sequence]), None)
            current = next((r for r in state["catalog"]["sequences"]
                            if r[:2] == ["public", sequence]), None)
            cols = t["columns"]
            probes = [r for r in new if r[cols.index("query_text")] == "warmup probe"
                      and r[cols.index("origin")] == "search"]
            if len(probes) != 1 or current is None:
                continue
            # A fresh bank has no sequence until schema init, whose shipped
            # BIGSERIAL definition is checked here before admitting id 1.
            expected = prior or ["public", sequence, "bigint", 1, 1, None]
            next_id = expected[3] if expected[5] is None else expected[5] + expected[4]
            if current[:5] != expected[:5] or current[5] != next_id or probes[0][identity] != next_id:
                continue
            current[5] = expected[5]
            keep = [r for r in t["rows"] if r is not probes[0]]
        else:
            keep = [r for r in t["rows"]
                    if json.dumps(r[identity], sort_keys=True) in old or r[identity] != key]
        if len(keep) != len(t["rows"]):
            declared.append(f"{table}{'.' + key if key else ''}: {why}")
            t["rows"] = keep
    return {"state": state, "declared": declared}


def load_golden(name: str) -> dict:
    return adjust_loaded_golden(name, json.loads((GOLDENS / f"{name}.json").read_text(encoding="utf-8")))


def adjust_loaded_golden(name: str, data: dict) -> dict:
    """The host-dependent parts of a golden, recomputed on this host for replay."""
    if name.startswith("static-build-"):
        for c, response in zip(StaticBuild().cases(), data["responses"], strict=True):
            platform_static_type(c, response)
    return data


# Builtin types CPython 3.12 added for which 3.11 has no mapping (diff of
# MimeTypes(filenames=()).types_map, 3.11.15 vs 3.12.11, 2026-11-11), so a
# 3.11 oracle on a host without them in its platform table answers
# octet-stream where the shipped 3.12 image does not. The shipped Console
# reaches only ".md"; ".markdown" and ".rst" are listed for completeness.
PY312_ADDED_BUILTIN_TYPES = {".md": "text/markdown", ".markdown": "text/markdown",
                             ".rst": "text/x-rst"}
PLATFORM_STATIC_SUFFIXES = (".webp", ".md")


def static_contract_type(path: str, *, version: tuple[int, ...] | None = None) -> tuple[str, str]:
    """(content-type, cache-control) the shipped Python 3.12 image would serve
    for ``path`` on this host (CUTOVER D7, 2026-11-07: the 3.12 image is the
    oracle contract), given the oracle interpreter ``version`` (default: this
    one). Platform tables override builtins in both versions, so on 3.12 or
    later this is exactly the interpreter's own answer."""
    sys.path.insert(0, str(REPO))
    import mimetypes
    kind = mimetypes.guess_type(path)[0]
    if kind is None and (version or tuple(sys.version_info)) < (3, 12):
        kind = PY312_ADDED_BUILTIN_TYPES.get(os.path.splitext(urllib.parse.unquote(path))[1].lower())
    kind = kind or "application/octet-stream"
    if kind.startswith("text/") and "charset" not in kind:
        kind += "; charset=utf-8"
    return kind, "max-age=86400" if kind.startswith(("font/", "image/")) else "no-store"


def platform_static_type(c: dict, response: dict) -> None:
    """Replay the 3.12 contract's two platform MIME mappings, leaving bytes exact."""
    if response["status"] != 200 or not c["path"].endswith(PLATFORM_STATIC_SUFFIXES):
        return
    kind, cache = static_contract_type(c["path"])
    response["headers"]["content-type"] = kind
    response["headers"]["cache-control"] = cache


def python312_static_contract(c: dict, py: dict, row: dict) -> dict:
    """A live oracle older than 3.12 lacks 3.12's builtin Markdown type; the
    candidate is compared against the 3.12 contract instead, and only after
    the oracle answered exactly what its own interpreter predicts."""
    if py["status"] != 200 or not c["path"].endswith(PLATFORM_STATIC_SUFFIXES):
        return py
    want, cache = static_contract_type(c["path"])
    if py["headers"].get("content-type") == want:
        return py
    # The interpreter's own table: no 3.12 additions are applied at 3.12.
    own, own_cache = static_contract_type(c["path"], version=(3, 12))
    if (py["headers"].get("content-type"), py["headers"].get("cache-control")) != (own, own_cache):
        row["diffs"].append(f"oracle content type {py['headers'].get('content-type')!r} "
                            f"differs from its interpreter's {own!r}")
    row["substitution"] = "python-3.12-static-type"
    return {**py, "headers": {**py["headers"], "content-type": want, "cache-control": cache}}


def save_golden(name: str, rows: list[dict], state: dict | None) -> None:
    GOLDENS.mkdir(exist_ok=True)
    data = golden_scrub({"normalizers": {"db_nondeterministic": [list(k) + [v] for k, v in DB_NONDETERMINISTIC.items()],
                                         "db_declared": [list(r) for r in DB_DECLARED],
                                         "health": "normalize_health in run.py",
                                         "golden": "golden_scrub in run.py"},
                         "responses": [r.pop("_python") for r in rows], "db_state": state})
    text = json.dumps(data, indent=1, sort_keys=True) + "\n"
    leaked = [p for p in _machine_paths() if p in text]
    if leaked:
        raise RuntimeError(f"golden {name} would carry machine paths {leaked}; refusing to write it")
    (GOLDENS / f"{name}.json").write_text(text, encoding="utf-8", newline="\n")


def record_from_candidate(scn: "Scenario", name: str, golden: dict | None, rows: list[dict],
                          db_diffs: list[str], independent_db: list[str], state: dict | None,
                          seeded_template: bool, binary: Path, write: bool) -> dict:
    """The candidate golden a golden-mode run just observed, classed against
    the committed one (``candidate_record``) and written only when asked.

    Responses are normalized and scrubbed exactly as ``save_golden`` does an
    oracle's; ``db_state`` is the Rust bank's where replay checks bank state
    (``state``), otherwise the committed value is kept. Refused (nothing
    written) when an undeclared case answered a deferral, or when the new
    golden, loaded as replay loads it, would not replay against the very run
    it came from."""
    captured = [row.pop("_candidate") for row in rows if "_candidate" in row]
    diffs = [f"{row['case']}: {d}" for row in rows for d in row["diffs"]]
    diffs += [f"db {d}" for d in db_diffs]
    if golden is not None and len(golden.get("responses", [])) != len(captured):
        diffs.append(f"the scenario has {len(captured)} cases; its golden recorded "
                     f"{len(golden.get('responses', []))}")
    kind = candidate_record.classify(golden is not None, diffs)
    recorded = (golden or {}).get("responses", [])
    new = golden_scrub({
        "normalizers": {"db_nondeterministic": [list(k) + [v] for k, v in DB_NONDETERMINISTIC.items()],
                        "db_declared": [list(r) for r in DB_DECLARED],
                        "health": "normalize_health in run.py",
                        "golden": "golden_scrub in run.py"},
        # A case whose comparator holds its own fixed oracle contract keeps
        # that contract as its expected side, not the candidate's answer.
        "responses": [(recorded[i] if i < len(recorded) else golden_scrub(session_end_contract()[0]))
                      if c.get("session_end_invalid_json")
                      else normalize_response(raw, c["path"], [])
                      for i, (c, raw) in enumerate(captured)],
        "db_state": state if state is not None else (golden or {}).get("db_state")})
    new[candidate_record.PROVENANCE_KEY] = candidate_record.provenance(binary)
    out = {"recorded": kind, "written": False}
    if independent_db:
        out["refused"] = f"the run fails a check replay makes regardless: {'; '.join(independent_db[:3])}"
        return out
    for c, raw in captured:
        mark = None if c["declared"] else candidate_record.deferral(raw)
        if mark:
            out["refused"] = f"case {c['name']} answered a deferral ({mark})"
            return out
    loaded = adjust_loaded_golden(name, copy.deepcopy(new))
    for i, (c, raw) in enumerate(captured):
        want, got = loaded["responses"][i], golden_scrub(raw)
        if seeded_template and not c.get("_answers"):
            want, got = seed_clock_scrub(want), seed_clock_scrub(got)
        again = compare_case(c, want, got, golden=True)["diffs"]
        if again:
            out["refused"] = (f"case {c['name']}'s entry would not replay against the run it "
                              f"came from: {'; '.join(map(str, again[:3]))}")
            return out
    if state is not None:
        again = dbstate.diff(loaded["db_state"], golden_scrub(state))
        if again:
            out["refused"] = f"the bank state would not replay: {'; '.join(again[:3])}"
            return out
    text = json.dumps(new, indent=1, sort_keys=True) + "\n"
    leaked = [p for p in _machine_paths() if p in text]
    if leaked:
        out["refused"] = f"the golden would carry machine paths {leaked}"
        return out
    if write and kind != "unchanged":
        GOLDENS.mkdir(exist_ok=True)
        (GOLDENS / f"{name}.json").write_text(text, encoding="utf-8", newline="\n")
        out["written"] = True
    return out


def summarize(results: list[dict], refusals: list[dict]) -> tuple[int, int, int]:
    cases = sum(len(r["cases"]) for r in results) + len(refusals)
    diff_cases = (sum(1 for r in results for c in r["cases"] if c["diffs"])
                  + sum(1 for r in refusals if r["diffs"]))
    db = sum(1 for r in results if r["db_diffs"])
    return cases, diff_cases, db


def main() -> int:
    global GOLDENS
    if sys.argv[1:2] == ["schema"]:
        import schema_cases
        return schema_cases.main(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == "embedding":
        import embedding
        return embedding.main(sys.argv[2:])
    ap = argparse.ArgumentParser(allow_abbrev=False)
    ap.add_argument("mode", choices=["golden", "live", "oracle", "mutants"],
                    metavar="{golden,live,mutants}")
    ap.add_argument("--rust-bin", required=True, type=Path)
    ap.add_argument("--only", nargs="*")
    ap.add_argument("--out", type=Path)
    candidate_record.refuse_oracle_record(ap)
    ap.add_argument("--golden-dir", type=Path, help="record/replay goldens in this directory")
    ap.add_argument("--no-refusals", action="store_true", help=argparse.SUPPRESS)
    ap.add_argument("--mutants", nargs="*", help="run only these mutants (default: all)")
    ap.add_argument("--fixture", action="store_true", help="use the offline embedding fixture in both arms")
    ap.add_argument("--settle-with-search", action="store_true",
                    help="use successful blank search readiness when testing health's db field")
    ap.add_argument("--record-candidate", action="store_true",
                    help="golden: re-record each scenario from the candidate (a dry run that "
                         "shows the difference unless --write is given)")
    ap.add_argument("--write", action="store_true", help="with --record-candidate: write")
    args = ap.parse_args()
    native = args.only and all(n in SCENARIOS and SCENARIOS[n].native_validation for n in args.only)
    if args.mode == "oracle" or (args.mode != "golden" and not native):
        ap.error(candidate_record.RETIRED)
    if _DATABASE_TURN_MARKER.exists():
        _turn_sys = __import__("sys")
        _turn_root = str(__import__("pathlib").Path(__file__).resolve().parents[3])
        _turn_sys.path.insert(0, _turn_root)
        try:
            from rust.harness_support.database_turn import require_turn

            require_turn(holder="standalone database harness", contain=True)
        finally:
            _turn_sys.path.remove(_turn_root)
    if args.record_candidate and args.mode != "golden":
        ap.error("--record-candidate belongs to golden mode")
    if args.write and not args.record_candidate:
        ap.error("--write needs --record-candidate")
    if args.record_candidate and os.environ.get("PSEUDOLIFE_DAEMON_MUTANT"):
        ap.error("never record a golden from a mutant: unset PSEUDOLIFE_DAEMON_MUTANT")
    if args.golden_dir:
        GOLDENS = args.golden_dir.resolve()
        GOLDENS.mkdir(parents=True, exist_ok=True)
    args.rust_bin = args.rust_bin.resolve()  # the daemon's cwd is its disposable home
    root = daemons.scratch_root()
    names = args.only or list(SCENARIOS) + ["refusals"]
    unknown = [n for n in names if n not in SCENARIOS and n not in {"refusals", "security-refusals"}]
    if unknown or not names:
        ap.error(f"unknown scenario(s) {unknown}; choose from {sorted(SCENARIOS)} or refusals")

    def one_pass(mode: str) -> tuple[list[dict], list[dict]]:
        results = []
        for n in names:
            if n not in SCENARIOS:
                continue
            scn = SCENARIOS[n]()
            scn.ci_fixture = args.fixture
            scn.settle_with_search = args.settle_with_search
            if mode == "golden" and type(scn).timeline is not Scenario.timeline and not scn.golden_replay:
                # Its own steps have no replay.
                print(f"[{n}] live-only: skipped in golden mode", flush=True)
                continue
            started = time.monotonic()
            try:
                candidate = {"write": args.write} if args.record_candidate else None
                r = run_scenario(scn, args.rust_bin, root, mode, candidate)
            except Exception as exc:  # a scenario that cannot complete is a failure, never a pass
                answered = [compare_case(c, *c["_answers"]) for c in getattr(scn, "partial", [])]
                r = {"scenario": n, "cases": answered + [{"case": "scenario error",
                                                          "diffs": [scenario_error(exc, scn)],
                                                          "declared": None}],
                     "db_diffs": [], "declared_db_writes": {}}
                for name in pg.existing():
                    if name.startswith(f"{pg.PREFIX}{n.replace('-', '_')}_"):
                        pg.drop(name)
            r["seconds"] = time.monotonic() - started
            results.append(r)
            bad = [c["case"] for c in r["cases"] if c["diffs"]]
            print(f"[{n}] cases {len(r['cases'])} diffs {len(bad)} db_diffs {len(r['db_diffs'])} {bad[:6]}",
                  flush=True)
            for d in r["db_diffs"][:12]:
                print(f"  DB DIFF {d[:400]}", flush=True)
            if args.record_candidate:
                if "recorded" not in r:
                    r["recorded"], r["refused"] = "error", "the scenario did not complete"
                print(candidate_record.summary_line(n, r["recorded"], args.write, r.get("refused")),
                      flush=True)
            if args.out:
                args.out.write_text(json.dumps({"partial": results}, indent=1), encoding="utf-8")
        return results, []

    if args.mode == "mutants":
        os.environ.pop("PSEUDOLIFE_DAEMON_MUTANT", None)
        control, control_refusals = one_pass("live")
        c_cases, c_diff, c_db = summarize(control, control_refusals)
        print(f"control: {c_diff} case diffs, {c_db} bank-state diffs", flush=True)
        if c_diff or c_db:
            print("control run is not clean; mutant results would not be attributable")
            return 1
        outcome = {}
        for m in (args.mutants or MUTANTS):
            os.environ["PSEUDOLIFE_DAEMON_MUTANT"] = m
            results, refusals = one_pass("live")
            cases, diff_cases, db = summarize(results, refusals)
            errors = [r["scenario"] for r in results if any(c["case"] == "scenario error" for c in r["cases"])]
            outcome[m] = {"diff_cases": diff_cases, "db_diff_scenarios": db, "scenario_errors": errors,
                          "changed_cases": [f"{r['scenario']}: {c['case']}" for r in results
                                            for c in r["cases"] if c["diffs"]]}
            if m in security_cases.CONTROLS:
                scenario, witness, py_status, rs_status = security_cases.CONTROLS[m]
                observed = [c for r in results if r["scenario"] == scenario
                            for c in r["cases"] if c["case"] == witness]
                row = observed[0] if len(observed) == 1 else None
                outcome[m]["witness_response"] = row
                outcome[m]["witness_caught"] = bool(row and row["diffs"]
                    and row["python_status"] == py_status and row["rust_status"] == rs_status)
            print(f"mutant {m}: {diff_cases} case diffs, {db} bank-state diffs", flush=True)
        os.environ.pop("PSEUDOLIFE_DAEMON_MUTANT", None)
        survivors = [m for m, o in outcome.items()
                     if o["scenario_errors"] or not (o["diff_cases"] or o["db_diff_scenarios"])
                     or o.get("witness_caught") is False]
        if args.out:
            args.out.write_text(json.dumps({"mutants": outcome, "survivors": survivors}, indent=1), encoding="utf-8")
        print("survivors:", survivors or "none")
        return 1 if survivors else 0

    results, refusals = one_pass(args.mode)
    cases, diff_cases, db = summarize(results, refusals)
    declared = sum(1 for r in results for c in r["cases"] if c["declared"])
    for r in results:
        for c in r["cases"]:
            if c["diffs"]:
                print(f"DIFF [{r['scenario']}] {c['case']}: {c['diffs'][:4]}")
        for d in r["db_diffs"][:20]:
            print(f"DB DIFF [{r['scenario']}] {d}")
    for r in refusals:
        if r["diffs"]:
            print(f"DIFF {r['case']}: {r['diffs']}")
    summary = {"cases": cases, "diff_cases": diff_cases, "declared_cases": declared,
               "db_state_scenarios": len(results),
               "db_diff_scenarios": db}
    print(json.dumps(summary))
    if args.out:
        args.out.write_text(json.dumps({"summary": summary, "scenarios": results, "refusals": refusals},
                                       indent=1), encoding="utf-8")
    if args.record_candidate:
        print("Goldens other than the static-* -windows/-linux pairs are shared by both OSes: "
              "replay each written one on the other OS before landing it (python "
              "rust/daemon/harness/run.py golden --rust-bin <pseudolife-daemon> --only <scenario>)")
        pending = [r for r in results if r.get("refused")
                   or (r.get("recorded") in ("changed", "new") and not r.get("written"))]
        return 1 if pending else 0
    return 1 if diff_cases or db else 0


if __name__ == "__main__":
    raise SystemExit(main())
