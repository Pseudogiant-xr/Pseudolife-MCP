"""Board golden replay (slice W2-F): the Rust daemon against the Python
daemon's recorded answers, one scripted scenario at a time, on its own
disposable bank.

usage (from rust/daemon/harness):
  python -m board.run golden  --rust-bin PATH [--only NAME ...] [--out FILE]

A scenario is a list of steps, and a step can use what earlier steps
returned (credentials, ids). Per step it compares the status, the headers
clients read and the body by value with the recording, after the rule-based
normalizers in ``norm.py``. After every write it dumps the board's tables and
diffs them row for row with the recorded state. After every scenario it
checks the audit chain, recomputes the row hashes, and requires
byte-identical canonical payload text. Only scenarios with a recording under
``goldens/`` can replay.

The ``live`` and ``mutants`` modes, ``--record`` and the ``mixed`` chain ran
the retired Python daemon beside the Rust one; they refuse and name golden
mode.

Exit status: 0 only when no step, no state and no chain check differs.
"""
from __future__ import annotations

import argparse
from contextlib import ExitStack
import hashlib
import http.client
import json
import os
import re
import sys
import time
from pathlib import Path

_DATABASE_TURN_MARKER = Path.home() / ".pseudolife-mcp/locks/test-postgres.turn-enabled"

HERE = Path(__file__).resolve().parent
HARNESS = HERE.parent
REPO = HARNESS.parents[2]
sys.path.insert(0, str(HARNESS))
sys.path.insert(0, str(REPO))
import candidate_record  # noqa: E402
import daemons  # noqa: E402
from rust.harness_support import readiness  # noqa: E402
from rust.harness_support.audit_oracle import (  # noqa: E402
    audit_hash, canonical_payload, verify_audit_chain,
)
import pgdisposable  # noqa: E402
from board import scenarios as S  # noqa: E402
from board.norm import Normalizer, Windows  # noqa: E402
from board.maintainer import SCENARIOS as MAINTAINER_SCENARIOS  # noqa: E402
from board.maintainer_refusals import SCENARIOS as MAINTAINER_REFUSALS  # noqa: E402
from board.lease_recovery import SCENARIOS as LEASE_RECOVERY_SCENARIOS  # noqa: E402
from board.conductor_wake import SCENARIOS as CONDUCTOR_WAKE  # noqa: E402

S.SCENARIOS.update(MAINTAINER_SCENARIOS)
S.SCENARIOS.update(MAINTAINER_REFUSALS)
S.SCENARIOS.update(LEASE_RECOVERY_SCENARIOS)
S.SCENARIOS.update(CONDUCTOR_WAKE)

# This harness admits only its own slice's disposable database names.
pg = pgdisposable.Slice("w2f")
GOLDENS = HERE / "goldens"
HEADERS_COMPARED = ("content-type", "cache-control", "x-pl-board")
BOARD_TABLES = ("coordination_agents", "coordination_messages", "coordination_events",
                "coordination_leases", "coordination_lease_waiters", "coordination_wakes")
SEQUENCES = ("coordination_lease_fence", "coordination_lease_waiters_ticket_seq",
             "coordination_wakes_wake_id_seq")
META_KEYS = ("coordination_bank_id", "coordination_hlc_highwater")
# The modes and selections that needed the retired Python daemon.
RETIRED = ("{what} ran the retired Python daemon beside the Rust one and left with it, and "
           "board.run has no candidate recorder; replay the recordings instead: "
           "python -m board.run golden --rust-bin PATH [--only NAME ...] "
           "(scenarios with a recording: {recorded})")



# ---- HTTP -----------------------------------------------------------------------

def call(port: int, method: str, path: str, headers, body: bytes | None, timeout=180.0) -> dict:
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    c.putrequest(method, path, skip_accept_encoding=True)
    for k, v in headers:
        c.putheader(k, v)
    if body is not None:
        c.putheader("Content-Length", str(len(body)))
    c.endheaders(body)
    r = c.getresponse()
    raw = r.read()
    hdrs = {k.lower(): v for k, v in r.getheaders() if k.lower() in HEADERS_COMPARED}
    out = {"status": r.status, "headers": hdrs}
    if hdrs.get("content-type", "").startswith("application/json"):
        try:
            out["json"] = json.loads(raw)
        except ValueError:
            out["bytes"] = raw.decode("latin-1")
    else:
        out["bytes"] = raw.decode("utf-8", "replace")
    c.close()
    return out


GENERIC_TITLE = re.compile(r"session - \d{4}-\d{2}-\d{2} \d{2}:\d{2}")


def mcp_call(port: int, headers, tool: str, args: dict, timeout=180.0) -> dict:
    """One MCP tools/call on a fresh session: the structured result, an
    error result as status 422 (the board's REST statuses never use it)."""
    from mcp_wire import ACCEPT, PROTOCOL, header, request, sse_data
    base = [("Content-Type", "application/json"), ("Accept", ACCEPT), *headers]
    init = request(port, "POST", {
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": PROTOCOL, "capabilities": {},
                   "clientInfo": {"name": "board-harness", "version": "0"}}}, base, timeout)
    sid = header(init, "mcp-session-id")
    session = base + [("mcp-session-id", sid or ""), ("mcp-protocol-version", PROTOCOL)]
    request(port, "POST", {"jsonrpc": "2.0", "method": "notifications/initialized"}, session, timeout)
    r = request(port, "POST", {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                               "params": {"name": tool, "arguments": args}}, session, timeout)
    request(port, "DELETE", None, session, timeout)
    try:
        res = json.loads(sse_data(r)[0])["result"]
    except (IndexError, KeyError, ValueError):
        # A broken session flow must not compare equal on both arms.
        raise RuntimeError(f"{tool}: no tools/call result (HTTP {r['status']}): {r['body'][:300]!r}")
    text = res["content"][0]["text"]
    value = res.get("structuredContent")
    if json.loads(text) != value:
        raise RuntimeError(f"{tool}: text and structuredContent differ")
    if isinstance(value, dict) and isinstance(value.get("peers"), list):
        # Awareness: each arm's own wall clock and minute-stamped titles.
        for peer in value["peers"]:
            if isinstance(peer.get("last_reported_at"), (int, float)):
                peer["last_reported_at"] = "<time>"
            if GENERIC_TITLE.fullmatch(peer.get("title") or ""):
                peer["title"] = "<session - date time>"
    return {"status": 422 if res.get("isError") else 200, "headers": {"content-type": "mcp"},
            "json": value}


# ---- bank state ----------------------------------------------------------------------

def dump(dsn: str, extra_tables=()) -> dict:
    """The board's rows, meta keys and sequences."""
    import psycopg
    from psycopg.rows import dict_row
    out = {}
    with psycopg.connect(dsn, row_factory=dict_row) as conn:
        conn.isolation_level = psycopg.IsolationLevel.REPEATABLE_READ
        conn.execute("SET extra_float_digits = 3")
        for t in (*BOARD_TABLES, *extra_tables):
            out[t] = conn.execute(f"SELECT * FROM {t}").fetchall()
        out["meta"] = conn.execute("SELECT key, value FROM meta WHERE key = ANY(%s) ORDER BY key",
                                   (list(META_KEYS),)).fetchall()
        out["sequences"] = conn.execute(
            "SELECT sequencename, last_value FROM pg_sequences WHERE sequencename = ANY(%s) "
            "ORDER BY sequencename", (list(SEQUENCES),)).fetchall()
    return out


def normalize_state(state: dict, norm: Normalizer) -> dict:
    out = {}
    for t in (key for key in state if key not in ("meta", "sequences")):
        rows = []
        for r in state[t]:
            r = dict(r)
            payload = r.pop("payload") if t == "coordination_events" else None
            row = norm.value(r)
            if payload is not None:
                row["payload"] = norm.payload(payload)
            rows.append(json.dumps(row, sort_keys=True, default=str))
        out[t] = sorted(rows)
    meta = {}
    for r in state["meta"]:
        if r["key"] == "coordination_hlc_highwater" and isinstance(r["value"], list):
            phys, logical = r["value"]
            meta[r["key"]] = [norm.windows.hlc(phys) or "<unmatched hlc>", logical]
        else:
            meta[r["key"]] = norm.value(r["value"], "bank_id")
    out["meta"] = meta
    out["sequences"] = {r["sequencename"]: r["last_value"] for r in state["sequences"]}
    return out


def diff_state(a: dict, b: dict) -> list[str]:
    diffs = []
    for t in a:
        if a[t] == b.get(t):
            continue
        if isinstance(a[t], list):
            sa, sb = list(a[t]), list(b.get(t) or [])
            only_a = [r for r in sa if r not in sb]
            only_b = [r for r in sb if r not in sa]
            for r in only_a[:4]:
                diffs.append(f"{t}: row only in python: {r[:400]}")
            for r in only_b[:4]:
                diffs.append(f"{t}: row only in rust: {r[:400]}")
            if not only_a and not only_b:
                diffs.append(f"{t}: row multiplicity differs ({len(sa)} vs {len(sb)})")
        else:
            diffs.append(f"{t}: python {json.dumps(a[t], default=str)[:300]} vs rust "
                         f"{json.dumps(b.get(t), default=str)[:300]}")
    return diffs


def cut_note(scenario: str, more: int) -> str:
    """The note after a cut problem list. Python's lines sort first, so
    without it a cut list reads as one arm's."""
    return f"  (CHAIN [{scenario}]: +{more} more problems; --out holds them all)"


def _read_audit_events(conn) -> list[dict]:
    """Read hash inputs with round-trip float precision, including legacy banks."""
    from psycopg.rows import dict_row, tuple_row

    with conn.transaction():
        conn.execute("SET LOCAL extra_float_digits = 3")
        with conn.cursor(row_factory=tuple_row) as cur:
            cur.execute(
                "SELECT EXISTS (SELECT 1 FROM pg_attribute WHERE "
                "attrelid=to_regclass('coordination_events') AND attname='body' "
                "AND attnum>0 AND NOT attisdropped)"
            )
            has_body = cur.fetchone()[0]
        body = "body, body_salt" if has_body else "NULL::text AS body, NULL::text AS body_salt"
        with conn.cursor(name="coordination_audit", row_factory=dict_row) as cur:
            cur.itersize = 1000
            cur.execute(
                "SELECT seq, event, actor, principal, agent_id, recipient_agent_id, "
                "project, task, message_id, payload, created_at, hlc, prev_hash, hash, "
                f"{body} FROM coordination_events ORDER BY seq"
            )
            return list(cur)


def chain_check(dsn: str) -> list[str]:
    """Check the frozen audit rules against each row of a chain."""
    import psycopg
    problems = []
    with psycopg.connect(dsn, autocommit=True) as conn:
        rows = _read_audit_events(conn)
    verdict = verify_audit_chain(rows)
    if not verdict.get("ok"):
        problems.append(f"verify_audit_chain: {verdict}")
    for r in rows:
        if audit_hash(r["prev_hash"], r) != r["hash"]:
            problems.append(f"seq {r['seq']}: audit_hash differs")
        if r["payload"] != canonical_payload(json.loads(r["payload"])):
            problems.append(f"seq {r['seq']}: payload is not Python's canonical text: {r['payload'][:200]}")
    return problems


def credential_check(responses: list[dict], state: dict) -> list[str]:
    """Every credential a register returned hashes to its stored hash."""
    stored = {r["agent_id"]: r["credential_hash"] for r in state["coordination_agents"]}
    problems = []
    for resp in responses:
        body = resp.get("json")
        if isinstance(body, dict) and "credential" in body and "agent_id" in body:
            digest = hashlib.sha256(body["credential"].encode()).hexdigest()
            if stored.get(body["agent_id"], digest) != digest:
                problems.append(f"credential of {body['agent_id'][:8]} does not hash to its row")
    return problems


# ---- running ---------------------------------------------------------------------

class Arm:
    def __init__(self, name: str, daemon, dsn: str, retention_days: int = 90):
        self.name, self.daemon, self.dsn = name, daemon, dsn
        self.windows = Windows()
        self.norm = Normalizer(self.windows, retention_days)
        self.ctx = S.Ctx()
        self.responses: list[dict] = []

    def run(self, step: S.Step) -> dict:
        t0 = time.time()
        self.ctx.now = t0
        before = step.before(self.dsn, self.ctx) if hasattr(step, "before") else None
        if step.kind == "sleep":
            time.sleep(step.seconds)
            resp = {"status": 0}
        elif step.kind == "age":
            S.age_bank(self.dsn, step.seconds)
            self.windows.shifts.append((len(self.windows.steps) - 1, step.seconds))
            resp = {"status": 0}
        elif step.kind == "seed":
            step.fn(self.dsn, self.ctx)
            resp = {"status": 0}
        elif step.kind == "mcp":
            _, _, headers, _ = step.request(self.ctx)
            tool, args = step.mcp(self.ctx) if callable(step.mcp) else step.mcp
            resp = mcp_call(self.daemon.port, headers, tool, args, timeout=step.timeout)
        else:
            method, path, headers, body = step.request(self.ctx)
            if path in ("/api/coordination/attach", "/api/coordination/heartbeat") and body is not None:
                try:
                    self.norm.request(json.loads(body), relative=callable(step.body))
                except (ValueError, UnicodeDecodeError):
                    pass  # Malformed request cases have no deadline to preserve.
            resp = call(self.daemon.port, method, path, headers, body, timeout=step.timeout)
        self.windows.steps.append((t0, time.time()))
        if hasattr(step, "check"):
            step.check(self.dsn, self.ctx, resp, before)
        if step.save and resp.get("json") is not None:
            step.save(self.ctx, resp["json"])
        if "json" in resp:
            self.norm.learn(resp["json"])
        self.refresh_seqs()
        self.responses.append(resp)
        return resp

    def refresh_seqs(self) -> None:
        import psycopg
        with psycopg.connect(self.dsn, autocommit=True) as conn:
            rows = conn.execute(
                "SELECT seq, agent_id, recipient_agent_id, created_at, payload::jsonb->>'request_id', "
                "message_id FROM coordination_events WHERE event='send' ORDER BY seq").fetchall()
        self.norm.refresh_seqs([{"seq": r[0], "agent_id": r[1], "recipient_agent_id": r[2],
                                 "created_at": r[3], "request_id": r[4], "message_id": r[5]}
                                for r in rows])


def normalize_response(resp: dict, norm: Normalizer, extra_tables=()) -> dict:
    """A response, normalized."""
    out = {"status": resp["status"], "headers": resp.get("headers", {})}
    if "json" in resp:
        out["json"] = norm.value(resp["json"])
    if "bytes" in resp:
        out["bytes"] = resp["bytes"]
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
    numbers = (int, float, bool)
    if isinstance(a, numbers) and isinstance(b, numbers) and type(a) is not type(b):
        return [f"{path}: python {json.dumps(a)} vs rust {json.dumps(b)} (type)"]
    return [] if a == b else [f"{path}: python {json.dumps(a)[:240]} vs rust {json.dumps(b)[:240]}"]


def start(kind: str, scn: S.Scenario, binary: Path, root: Path, dsn: str, tag: str):
    home = daemons.make_home(root, f"w2f-{tag}-{kind}", scn.config_yaml)
    env = {"PSEUDOLIFE_RELEASE_CHECK": "0", "PSEUDOLIFE_PLUGIN_DIR": str(REPO / "plugin"),
           "PSEUDOLIFE_MCP_DATABASE_URL": dsn, **scn.env}
    env = daemons.base_env(home, env)
    port = daemons.free_port()
    env["PSEUDOLIFE_DAEMON_DEBUG_BOARD"] = "1"
    # base_env scrubs these; the warmed-up scenarios need the model.
    for key in ("ORT_DYLIB_PATH", "PSEUDOLIFE_DAEMON_ONNX_DIR", "PSEUDOLIFE_DAEMON_RERANK_DIR",
                "PSEUDOLIFE_DAEMON_ORT_THREADS"):
        if os.environ.get(key):
            env[key] = os.environ[key]
    if os.environ.get("PSEUDOLIFE_DAEMON_MUTANT"):
        env["PSEUDOLIFE_DAEMON_MUTANT"] = os.environ["PSEUDOLIFE_DAEMON_MUTANT"]
    d = daemons.rust_daemon(binary, home, port, env)
    # The board's own tiers come after (wait_ready below).
    return d.start(240, stages=("principals",))


def wait_ready(port: int, timeout: float = 600.0, *, require_embedder: bool = True) -> None:
    """Wait for healthy storage and, with ``require_embedder``, the finished
    background initialization (``init`` no longer pending): the embedder alone
    shows before a Rust daemon has reseeded its clock, and until then it skips
    the lease-grant drain, so a step that grants a lease raced its notice."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            body = call(port, "GET", "/health", [], None, timeout=30).get("json") or {}
            if body.get("db") == "ok" and (not require_embedder or (
                    "embedder" in body and readiness.stages_done(body, ("init",)))):
                return
        except OSError:
            pass
        time.sleep(2)
    raise RuntimeError("the daemon did not reach the required readiness tier")


def run_scenario(scn: S.Scenario, binary: Path, root: Path) -> dict:
    import yaml

    config = yaml.safe_load(scn.config_yaml or "") or {}
    retention_days = config.get("coordination", {}).get("audit_retention_days", 90)
    tag = scn.name.replace("-", "_")
    names = {"rust": pg.name(f"pl_cf_w2f_{tag}_rs")}
    sides = ["rust"]
    golden = load_golden(scn.name)
    arms: dict[str, Arm] = {}
    rows, state_diffs, procs = [], [], {}
    with ExitStack() as cleanup:
        for side in sides:
            cleanup.callback(pg.drop, names[side])
            dsn = pg.create(names[side])
            procs[side] = start(side, scn, binary, root, dsn, tag)
            cleanup.callback(procs[side].stop)
            arms[side] = Arm(side, procs[side], dsn, retention_days)
            if hasattr(scn, "normalizer"):
                arms[side].norm = scn.normalizer(arms[side].windows, retention_days)
        for side, proc in procs.items():
            # The daemon finishes initializing: a send ticks the service
            # clock, which only the initialized service holds (W2F-SHARED-HLC).
            wait_ready(proc.port)
        for i, step in enumerate(scn.steps()):
            out = {side: arms[side].run(step) for side in sides}
            if step.kind not in ("http", "mcp") or not getattr(step, "compare", True):
                continue
            extra = getattr(scn, "extra_tables", ())
            py = golden["responses"][str(i)]
            rs = normalize_response(out["rust"], arms["rust"].norm, extra)
            diffs = diff_values(py, rs)
            rows.append({"step": i, "name": step.name, "python_status": py["status"],
                         "rust_status": rs["status"], "diffs": diffs})
            if step.write:
                states = {side: normalize_state(dump(arms[side].dsn, getattr(scn, "extra_tables", ())),
                                                arms[side].norm) for side in sides}
                ref = golden["states"].get(str(i))
                for d in diff_state(ref, states["rust"]) if ref is not None else []:
                    state_diffs.append(f"after step {i} ({step.name}): {d}")
        chain = {side: chain_check(arms[side].dsn) for side in sides}
        creds = {side: credential_check(arms[side].responses, dump(arms[side].dsn)) for side in sides}
    problems = [f"{side} chain: {p}" for side, ps in chain.items() for p in ps]
    problems += [f"{side}: {p}" for side in sides for p in sorted(set(arms[side].norm.problems))]
    problems += [f"{side}: {p}" for side, ps in creds.items() for p in ps]
    return {"scenario": scn.name, "steps": rows, "state_diffs": state_diffs, "chain": problems}


def load_golden(name: str) -> dict:
    return json.loads((GOLDENS / f"{name}.json").read_text(encoding="utf-8"))


def summarize(results) -> tuple[int, int, int, int]:
    steps = sum(len(r["steps"]) for r in results)
    diff_steps = sum(1 for r in results for s in r["steps"] if s["diffs"])
    state = sum(len(r["state_diffs"]) for r in results)
    chain = sum(len(r["chain"]) for r in results)
    return steps, diff_steps, state, chain


def recorded_scenarios() -> list[str]:
    return sorted(n for n in S.SCENARIOS if (GOLDENS / f"{n}.json").is_file())


def main() -> int:
    ap = argparse.ArgumentParser(allow_abbrev=False)
    # live, mutants, --record and the mixed chain are parsed only to refuse.
    ap.add_argument("mode", choices=["golden", "live", "oracle", "mutants"], metavar="golden")
    ap.add_argument("--rust-bin", required=True, type=Path)
    ap.add_argument("--only", nargs="+", choices=[*S.SCENARIOS, "mixed"])
    ap.add_argument("--out", type=Path)
    recorded = recorded_scenarios()
    candidate_record.refuse_oracle_record(ap, RETIRED.format(what="--record", recorded=", ".join(recorded)))
    args = ap.parse_args()
    retired = (f"{args.mode} mode" if args.mode != "golden" else
                "the mixed chain (--only mixed)" if "mixed" in (args.only or []) else None)
    if retired:
        ap.error(RETIRED.format(what=retired, recorded=", ".join(recorded)))
    if not recorded:
        ap.error(f"no scenario has a recording under {GOLDENS}: golden mode has nothing to replay")
    planned = args.only or recorded
    unrecorded = [n for n in planned if n not in recorded]
    if unrecorded:
        ap.error(f"no recording for {', '.join(unrecorded)}: golden mode replays only "
                 f"{', '.join(recorded)}")
    if _DATABASE_TURN_MARKER.exists():
        _turn_sys = __import__("sys")
        _turn_root = str(__import__("pathlib").Path(__file__).resolve().parents[4])
        _turn_sys.path.insert(0, _turn_root)
        try:
            from rust.harness_support.database_turn import require_turn

            require_turn(holder="standalone database harness", contain=True)
        finally:
            _turn_sys.path.remove(_turn_root)
    root = daemons.scratch_root()
    results = []

    def checkpoint():
        if args.out:
            args.out.write_text(json.dumps({"complete": False, "planned_scenarios": planned,
                                           "results": results}, default=str), encoding="utf-8")

    checkpoint()
    for n in planned:
        results.append(run_scenario(S.SCENARIOS[n](), args.rust_bin, root))
        checkpoint()
    steps, diff_steps, state, chain = summarize(results)
    for r in results:
        for s in r["steps"]:
            if s["diffs"]:
                print(f"DIFF [{r['scenario']}] #{s['step']} {s['name']}: {s['diffs'][:4]}")
        for d in r["state_diffs"][:12]:
            print(f"STATE [{r['scenario']}] {d}")
        for p in r["chain"][:12]:
            print(f"CHAIN [{r['scenario']}] {p}")
        if len(r["chain"]) > 12:
            print(cut_note(r["scenario"], len(r["chain"]) - 12))
    summary = {"steps": steps, "diff_steps": diff_steps, "state_diffs": state,
               "chain_problems": chain, "scenarios": len(results)}
    print(json.dumps(summary))
    if args.out:
        args.out.write_text(json.dumps({"complete": True, "planned_scenarios": planned,
                                       "summary": summary, "results": results}, indent=1,
                                       default=str), encoding="utf-8")
    return 1 if diff_steps or state or chain else 0


if __name__ == "__main__":
    raise SystemExit(main())
