"""The write path's whole-bank checks on the native daemon (slice W2-E).

  python w2e.py live --rust-bin PATH --only NAME [NAME ...] [--out FILE]
  python w2e.py mutants --rust-bin PATH --only NAME [NAME ...] [--mutants NAME ...] [--out FILE]

Two groups of scenarios are left. Each runs one native daemon on a
disposable bank.

* The clean-exit checks (``counters-restore``, ``search-after-restart``):
  ``run_clean_lifecycle`` with ``w2e_clean_state.py`` holds the whole bank to
  what each step must leave. ``w2e_shutdown.py``
  is the third one and uses this module's helpers. ``test_clean_exit_ci.py``
  runs all three in the Linux cli-store parity shard.
* The queue judges' 16 scenarios (``link-*``, ``junk-*``, ``candidate-*``,
  ``curation-*``) in ``w2e_queue_judges.py``, each step held to what the
  scenario says it must leave. ``test_queue_judges_ci.py`` runs seven of them,
  with nine deliberate breaks, in the same shard; no job runs the others.

The other 187 scenarios compared this daemon with the Python one, which was
deleted on 3 December 2026. They were removed in December 2026; their
definitions stand in this file and the ``w2e_*.py`` beside it at
``feb45ef00``.

``--features mutants`` builds the deliberate breaks ``mutants`` runs.

An operation may carry ``"settle": {"quiet_s", "timeout_s", "until"}``
(``settle_sides``: wait until the judge tables and the stub's requests are
idle) and ``"expect"``, queries whose first column must answer true
afterwards. ``external(statement)`` is a write by another process between
two calls. ``{"op": "restart", "config": ...}`` stops the daemon, writes the
config and starts it again. A scenario's ``extractor`` is the spec of a stub
chat-completions endpoint (``stub_extractor.py``), ``@STUB@`` in its config
that stub's origin. The queue judges' ``seed`` and ``seed_config`` say how
their captured seed was made (``w2e_queue_seed_rows.md``); nothing runs them.

Exit status: 0 only when no step differs.
Environment: ``ORT_DYLIB_PATH`` and ``PSEUDOLIFE_DAEMON_ONNX_DIR`` for the
daemon; the test login (``pgdisposable``) for the banks.
"""
from __future__ import annotations

import argparse
import copy
import json
import os
import re
import sys
import tempfile
import time
from pathlib import Path

_DATABASE_TURN_MARKER = Path.home() / ".pseudolife-mcp/locks/test-postgres.turn-enabled"

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import daemons  # noqa: E402
import dbstate  # noqa: E402
import pgdisposable  # noqa: E402
import run as w1a  # noqa: E402
from stub_extractor import StubExtractor  # noqa: E402

pg = pgdisposable.Slice("w2e")
TOLERANCE_FILE = HERE / "goldens" / "w2e-tolerance.json"
TOKEN = "tok-default-w2e-0001"
AUTH = ("Authorization", f"Bearer {TOKEN}")


class Mcp:
    """Minimal streamable-HTTP MCP client: initialize once, then tools/call."""

    def __init__(self, port: int):
        self.port, self.session, self.ids = port, None, 0

    def _post(self, payload: dict, extra=()) -> dict | None:
        headers = [AUTH, ("Content-Type", "application/json"),
                   ("Accept", "application/json, text/event-stream"), *extra]
        if self.session:
            headers.append(("mcp-session-id", self.session))
        body = json.dumps(payload).encode()
        import http.client
        c = http.client.HTTPConnection("127.0.0.1", self.port, timeout=300)
        c.request("POST", "/mcp", body=body, headers=dict(headers))
        r = c.getresponse()
        raw = r.read()
        sid = r.getheader("mcp-session-id")
        if sid:
            self.session = sid
        ctype = r.getheader("content-type") or ""
        c.close()
        if r.status >= 300:
            raise RuntimeError(f"/mcp answered {r.status}: {raw[:300]!r}")
        if not raw.strip():
            return None
        if ctype.startswith("text/event-stream"):
            msgs = [json.loads(line[5:]) for line in raw.decode().splitlines()
                    if line.startswith("data:") and line[5:].strip()]
            return next((m for m in reversed(msgs) if "id" in m), None)
        return json.loads(raw)

    def init(self) -> None:
        self.ids += 1
        self._post({"jsonrpc": "2.0", "id": self.ids, "method": "initialize", "params": {
            "protocolVersion": "2025-03-26", "capabilities": {},
            "clientInfo": {"name": "w2e-harness", "version": "0"}}})
        self._post({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def abandon(self, name: str, args: dict, headers=()) -> None:
        self.ids += 1
        body = json.dumps({"jsonrpc": "2.0", "id": self.ids, "method": "tools/call",
                           "params": {"name": name, "arguments": args}}).encode()
        abandon(self.port, "/mcp", [AUTH, ("Content-Type", "application/json"),
                                    ("Accept", "application/json, text/event-stream"),
                                    ("mcp-session-id", self.session), *headers], body)

    def call(self, name: str, args: dict, headers=()) -> dict:
        self.ids += 1
        msg = self._post({"jsonrpc": "2.0", "id": self.ids, "method": "tools/call",
                          "params": {"name": name, "arguments": args}}, headers)
        res = msg["result"]
        value = res.get("structuredContent")
        if value is None:
            value = json.loads(res["content"][0]["text"])
        # FastMCP wraps a non-object return under "result".
        return {"isError": bool(res.get("isError")), "value": value}


CRLF = chr(13) + chr(10)


def abandon(port: int, path: str, headers: list, body: bytes, after_s: float = 0.15) -> None:
    """Send a request and close the socket before the answer: a client that
    disconnects mid-call (a killed session, a timeout)."""
    import socket
    s = socket.create_connection(("127.0.0.1", port), timeout=10)
    head = [f"POST {path} HTTP/1.1", f"Host: 127.0.0.1:{port}", f"Content-Length: {len(body)}",
            *[f"{k}: {v}" for k, v in headers], "", ""]
    s.sendall(CRLF.join(head).encode("latin-1") + body)
    time.sleep(after_s)
    s.close()


def store(text, headers=(), **kw) -> dict:
    return {"op": "tool", "name": "memory_store", "args": {"text": text, **kw},
            "headers": list(headers)}


def fact(entity, attribute, value, headers=(), **kw) -> dict:
    return {"op": "tool", "name": "memory_fact_set",
            "args": {"entity": entity, "attribute": attribute, "value": value, **kw},
            "headers": list(headers)}


def tool(name, headers=(), **args) -> dict:
    return {"op": "tool", "name": name, "args": args, "headers": list(headers)}


def outcome(task, result, headers=(), **kw) -> dict:
    return tool("memory_outcome", headers, task=task, outcome=result, **kw)


def world_set(entity, attribute, value, headers=(), **kw) -> dict:
    return tool("memory_world_set", headers, entity=entity, attribute=attribute, value=value, **kw)


def sql(statement: str, after_stop: bool = False) -> dict:
    """Seed-only: a statement run on the template (see the module docstring)."""
    return {"op": "sql", "sql": statement, "after_stop": after_stop}


def external(statement: str) -> dict:
    """An out-of-band write, run on both banks between two calls."""
    return {"op": "sql", "sql": statement, "external": True}


def trace_sql(text, entity_norm, attribute_norm) -> dict:
    """Seed-only: a memory_traces row tying ``text``'s entry to a slot."""
    return sql("INSERT INTO memory_traces (entity_norm, attribute_norm, entry_id, created_at) "
               f"SELECT '{entity_norm}', '{attribute_norm}', id, 1000.0 FROM entries "
               f"WHERE text = '{text}' ORDER BY id LIMIT 1")


def relate(src, relation, dst, **kw) -> dict:
    return tool("memory_graph_relate", src=src, relation=relation, dst=dst, **kw)


def review(action="list", **kw) -> dict:
    return tool("memory_graph_review", action=action, **kw)


def eid(canonical: str) -> str:
    return f"(SELECT id FROM entities WHERE canonical = '{canonical}')"


# SQL seed rows for lessons, which only the dream writes.
def slot_norm(s: str) -> str:
    """``cortex._norm_key`` for the ASCII names below."""
    return re.sub(r"[\s._\-/]+", "-", s.strip().casefold()).strip("-")


def _lit(v) -> str:
    if v is None:
        return "NULL"
    if isinstance(v, (int, float)):
        return repr(v)
    if isinstance(v, (list, dict)):
        return "'" + json.dumps(v).replace("'", "''") + "'::jsonb"
    return "'" + str(v).replace("'", "''") + "'"


SLOT_STAMP = 1700000000.0


def slot_embedding(seed: int) -> list[float]:
    """A 1024-dim vector (the schema's ``vector(1024)``) whose components
    are sixteenths, exact in float32, so pgvector, numpy and the daemon all
    hold the same bytes."""
    return [float(((i * seed) % 17) - 8) / 16 for i in range(1024)]


def slot_lesson(task, aspect, lesson, *, status="current", about=None, polarity="+",
                asserted=SLOT_STAMP, superseded_at=None, hlc_logical=0,
                embedding=None) -> dict:
    """A lessons row (its columns; ``embedding`` only when given)."""
    extra = {} if embedding is None else {"embedding": embedding}
    return {**extra, "entity": task, "attribute": aspect, "value": lesson, "polarity": polarity,
            "status": status, "confidence": 0.8, "origin": "agent", "support": [],
            "provenance": ["signal:1"], "asserted_at": asserted, "last_confirmed": asserted,
            "supersedes_value": None, "superseded_by_value": None,
            "superseded_at": superseded_at, "tx_time": asserted, "valid_time": asserted,
            "hlc_phys": int(asserted * 1000), "hlc_logical": hlc_logical, "writer_id": "seed",
            "session_id": None, "version": 1, "about": about, "outcome": "success"}


def slot_row_sql(store: str, row: dict) -> dict:
    """Seed-only: the row, after the seeding daemon stopped (its exit flush
    rewrites the slots it holds)."""
    table = "lessons" if store == "lesson" else "world_facts"
    cols = dict(row, entity_norm=slot_norm(row["entity"]),
                attribute_norm=slot_norm(row["attribute"]))
    values = [("'[" + ",".join(repr(x) for x in v) + "]'::vector") if k == "embedding"
              else _lit(v) for k, v in cols.items()]
    return sql(f"INSERT INTO {table} ({', '.join(cols)}) "
               f"VALUES ({', '.join(values)})", after_stop=True)


def dream(action, **kw) -> dict:
    return tool("memory_dream", action=action, **kw)


# The cms_counters row: read as it stands, or, with `stop`, after a graceful
# stop.
def counters(stop: bool = False) -> dict:
    return {"op": "counters", "stop": stop}


COUNTERS_COLUMNS = ("preset_name", "interaction_count", "logical_turn_count", "tier_queries",
                    "tier_hits", "surprise_history", "consolidation_events", "updated_at")

# The surprises in the history: the stores' own surprise tolerance.
COUNTERS_SURPRISE_TOL = 1e-5


def read_counters(dsn):
    import psycopg

    with psycopg.connect(dsn, autocommit=True) as conn:
        row = conn.execute(f"SELECT {', '.join(COUNTERS_COLUMNS)} FROM cms_counters "
                           "WHERE id = 1").fetchone()
    return None if row is None else dict(zip(COUNTERS_COLUMNS, row))


# No dreams, no reaping, nothing else writing.
COUNTERS_CONFIG = "memory:\n  dream:\n    enabled: false\n"

# The deep-dream graph the candidate and curation judges' captured seed was
# made from. min_similarity -1 lists every scope-coherent pair.
DEEP_DREAM_CONFIG = (
    "memory:\n"
    "  dream:\n    enabled: false\n"
    "  scopes:\n"
    "    exclude: [status, claude, agent, correction, noise]\n"
    "    rollup:\n      proj-a: family\n"
    "  deep_dream:\n"
    "    auto_tick: false\n"
    "    min_similarity: -1.0\n"
    "    merge_min_similarity: -1.0\n"
    "    min_entity_mentions: 1\n"
    "    top_k_candidates: 25\n"
    "    curation_min_similarity: -1.0\n"
    "    curation_top_k: 8\n"
)


def deep_config(extra: str = "") -> str:
    return DEEP_DREAM_CONFIG + extra


def snapshot_file() -> dict:
    """The newest ``graph_snapshots/graph-*.json`` (``home_op``)."""
    return {"op": "snapshot_file"}


def deep_lesson(task, aspect, lesson, seed) -> dict:
    return slot_row_sql("lesson", slot_lesson(task, aspect, lesson,
                                              embedding=slot_embedding(seed)))


DEEP_NOTES = [
    ("The Kafka Broker cluster feeds the Harbor Registry nightly.", "proj-a"),
    ("Broker Kafka handles retries for the billing-service.", "proj-a"),
    ("Tide Gauge readings land in the Ocean warehouse.", "proj-b"),
    ("Kelp Farm sensors report to the Tide Gauge hub.", "proj-b"),
    ("The orbit station alpha two telemetry is noisy.", "noise"),
    ("orbit station alpha docking schedule changed.", "conversation"),
    ("deploy runbook 2026-10-01 final covers the rollback.", "proj-a"),
    ("The deploy runbook lives in the ops wiki.", "Proj-A"),
    ("payments ledger prod reconciles every night.", "proj-b"),
    ("payments ledger exports to the Warehouse.", "proj-b"),
    ("tidecalc.py computes the tide tables; tidecalc is the module.", "proj-b"),
    ("Mentioned Orphan shows up in this note.", "status"),
    ("The deploy agent pushes images to the Harbor Registry.", "proj-a"),
    ("postgres backs the billing-service ledger.", "proj-a"),
]

DEEP_SEED = [
    *[store(t, source=s) for t, s in DEEP_NOTES],
    # rescore (an agent edge stored at 0.8) and a hard violation
    relate("deploy agent", "uses", "Harbor Registry", origin="agent"),
    relate("billing-service", "runs-on", "postgres", origin="agent"),
    relate("Warehouse", "related-to", "Ocean", confidence=0.45, origin="agent"),
    # an exact duplicate (same token set) and a name-contained third
    relate("Kafka Broker", "uses", "Harbor Registry"),
    relate("Broker Kafka", "related-to", "billing-service"),
    relate("Kafka Broker Cluster", "related-to", "Warehouse"),
    relate("Tide Gauge", "related-to", "Ocean"),
    relate("Kelp Farm", "related-to", "Ocean"),
    relate("orbit station alpha", "related-to", "Ocean"),
    relate("orbit station alpha two", "related-to", "Ocean"),
    # a name-contained pair the event-slug veto keeps out of the merge queue
    relate("deploy runbook 2026-10-01 final", "related-to", "Warehouse"),
    relate("deploy runbook", "related-to", "Warehouse"),
    # analyzer duplicates: a merge pair and a file and its stem
    relate("payments ledger", "related-to", "Warehouse"),
    relate("payments ledger prod", "related-to", "Warehouse"),
    relate("tidecalc.py", "related-to", "Ocean"),
    relate("tidecalc", "related-to", "Ocean"),
    # junk: zero structure (one fact), tombstoned at degree 1 and 2, a junk
    # name with two facts, a kept name
    fact("QQ", "color", "blue"),
    relate("ZZ", "related-to", "Ocean"),
    relate("alpha, beta", "related-to", "Ocean"),
    relate("alpha, beta", "related-to", "Warehouse"),
    fact("WW", "color", "red"),
    fact("WW", "size", "large"),
    relate("KK", "related-to", "Ocean"),
    # a fact naming an orphan-shaped entity, lesson-minted nodes
    fact("Named Orphan", "status", "parked"),
    outcome("ship the release", "success", about="release checklist"),
    # world duplicates across entities, identifier-keyed siblings
    world_set("Host A", "os", "Debian 12", source_url="https://example.org/a"),
    world_set("Host B", "os", "Debian 12", source_url="https://example.org/b"),
    world_set("Host A", "distro", "Debian bookworm", source_url="https://example.org/a"),
    world_set("arxiv:2602-05665", "title", "Graph memory", source_url="https://arxiv.org/a"),
    world_set("arxiv:2602-05666", "title", "Graph memory", source_url="https://arxiv.org/b"),
    # a pending link proposal (its pair leaves the candidates) and a
    # dismissed pair
    review("propose", proposals=[{"src": "Tide Gauge", "relation": "related-to",
                                  "dst": "Harbor Registry"}]),
    review("dismiss_pair", src="Kelp Farm", dst="Harbor Registry"),
    trace_sql(DEEP_NOTES[12][0], "harbor-registry", "receives"),
    # lessons with fixed embeddings: a near-verbatim cross-key pair, aspect
    # siblings, a dismissed pair
    deep_lesson("Rotate Keys", "Cadence", "Rotate keys quarterly.", 3),
    deep_lesson("Rotate Secrets", "Cadence", "Rotate secrets quarterly.", 3),
    deep_lesson("Rotate Keys", "Owner", "The security team owns rotation.", 5),
    deep_lesson("Ship Release", "Checklist", "Run the checklist.", 7),
    deep_lesson("Ship Release", "Freeze", "Freeze merges a day ahead.", 7),
    sql("INSERT INTO dismissed_pairs (a_norm, b_norm, dismissed_at) VALUES "
        "('lesson:rotate-keys|owner', 'lesson:ship-release|checklist', 1), "
        "('junk:kk', 'junk:kk', 1)", after_stop=True),
    # junk tombstones (accepted junk verdicts), one with a NULL display
    # (norm_name(None) is "", the norm of the "-" entity below: at degree 1
    # only that tombstone lets the apply delete it)
    sql("INSERT INTO merge_decisions (proposal_id, entity_display, into_display, status, score, "
        "reason, decided_by, decided_at) VALUES (NULL, 'ZZ', NULL, 'accepted', NULL, 'junk: x', "
        "'agent', 1), (NULL, 'alpha, beta', NULL, 'accepted', NULL, 'junk: y', 'agent', 2), "
        "(NULL, NULL, NULL, 'accepted', NULL, 'junk: z', 'agent', 3)", after_stop=True),
    sql("INSERT INTO entities (canonical, display, etype, created_at) VALUES "
        "('dash-node', '-', NULL, 1700000000.0)", after_stop=True),
    sql("INSERT INTO edges (src_id, relation, dst_id, confidence, origin, asserted_at) VALUES "
        f"({eid('dash-node')}, 'related-to', {eid('ocean')}, 0.8, NULL, 1.0)", after_stop=True),
    # scope attribution (only the dream writes it): disjoint scopes drop a pair
    sql("INSERT INTO entity_sources (entity_id, source, count, origin, updated_at) "
        f"VALUES ({eid('harbor-registry')}, 'proj-a', 1, 'derived', 0), "
        f"({eid('ocean')}, 'proj-b', 1, 'derived', 0), "
        f"({eid('kafka-broker')}, 'proj-a', 1, 'manual', 0)", after_stop=True),
    # pending proposals (only the dream files them): merges with judge votes
    # sharing an endpoint, an already-proposed merge, a pending junk row
    sql("INSERT INTO entity_proposals (kind, entity_id, into_id, score, reason, created_at, "
        "judge_verdict, judge_confidence, judge_note, judge_model, judged_at) VALUES "
        f"('merge', {eid('tide-gauge')}, {eid('kelp-farm')}, 0.71, 'write-dedup: a', 1, "
        "'relate', 0.8, 'relate:related-to distinct sensors', 'judge-a', 2), "
        f"('merge', {eid('tide-gauge')}, {eid('ocean')}, 0.6, 'write-dedup: b', 1, "
        "'reject', 0.9, 'different', 'judge-a', 2), "
        f"('merge', {eid('orbit-station-alpha-two')}, {eid('orbit-station-alpha')}, NULL, "
        "'write-dedup: c', 1, NULL, NULL, NULL, NULL, NULL)", after_stop=True),
    sql("INSERT INTO entity_proposals (kind, entity_id, score, reason, created_at) VALUES "
        f"('junk', {eid('ww')}, NULL, 'too-short', 1)", after_stop=True),
    # entities whose evidence is gone: two unmentioned (the census and the
    # sweep's cap), one an entry mentions, one a fact names
    sql("INSERT INTO entities (canonical, display, etype, created_at) VALUES "
        "('orphan-node', 'Orphan Node', NULL, 1700000000.0), "
        "('orphan-two', 'Orphan Two', NULL, 1700000100.0), "
        "('mentioned-orphan', 'Mentioned Orphan', NULL, 1700000000.0), "
        "('named-orphan-x', 'Named Orphan', NULL, 1700000000.0)", after_stop=True),
]

JUDGE_NOTES = [
    "Alpha Node runs the nightly batch on rack one.",
    "Alpha Node reboots every Sunday morning.",
    "The Alpha Service exposes the billing API to partners.",
    "Alpha Service writes its audit logs to the archive.",
    "Beta Node caches the search index in memory.",
    "The Beta Store keeps the order history in Postgres.",
    "Gamma Node schedules the render queue.",
    "The Gamma Tool converts the render output to video.",
    "Delta Node mirrors the package registry.",
    "The Delta Unit measures the cooling loop pressure.",
    "Llama 26B answers the long questions.",
    "Llama 4B answers the quick questions.",
    "Epsilon Node backs up the wiki.",
    "The Epsilon Box stores the spare drives.",
]

JUDGE_ENTITIES = ["Alpha Node", "Alpha Service", "Beta Node", "Beta Store", "Gamma Node",
                  "Gamma Tool", "Delta Node", "Delta Unit", "Llama 26B", "Llama 4B",
                  "Epsilon Node", "Epsilon Box"]

JUDGE_SEED = [
    *[store(t, source="proj-a") for t in JUDGE_NOTES],
    *[relate(n, "related-to", "Hub") for n in JUDGE_ENTITIES],
    # a pair settled as distinct before any judge saw it
    sql("INSERT INTO dismissed_pairs (a_norm, b_norm, dismissed_at) VALUES "
        "('epsilon-box', 'epsilon-node', 1)", after_stop=True),
]

JUDGE_SETTLE = {"quiet_s": 3.0, "timeout_s": 240.0}


def judge_config(mode="shadow", tiebreak="off", second="judge-two", third=None, extra=""):
    """The merge judge's config: second and third opinions on the shared
    stub's own endpoints, every other sweep step off."""
    text = ("memory:\n"
            "  dream:\n    enabled: true\n    sweep_interval_seconds: 0.25\n"
            "    min_batch: 1000000\n    idle_seconds: 1000000000\n"
            "  lessons:\n    infer_outcomes: false\n"
            "  deep_dream:\n"
            "    auto_tick: false\n    analyzer_file_duplicates: false\n"
            "    link_judge_mode: \"off\"\n    junk_judge_mode: \"off\"\n"
            "    curation_judge_mode: \"off\"\n    candidate_judge_mode: \"off\"\n"
            f"    judge_mode: \"{mode}\"\n    judge_tiebreak_mode: \"{tiebreak}\"\n")
    if second:
        text += f"    judge_second_url: \"@STUB@/second/v1\"\n    judge_second_model: \"{second}\"\n"
    if third:
        text += f"    judge_third_url: \"@STUB@/third/v1\"\n    judge_third_model: \"{third}\"\n"
    return text + extra


def V(verdict, confidence, relation=None, note=None) -> dict:
    """One stub verdict."""
    out = {"verdict": verdict, "confidence": confidence}
    if relation is not None:
        out["relation"] = relation
    if note is not None:
        out["note"] = note
    return out


def judge_evidence_change(entity: str) -> dict:
    """A new edge on ``entity`` (its degree moves), then the settle."""
    op = external("INSERT INTO edges (src_id, relation, dst_id, confidence, origin, asserted_at) "
                  f"VALUES ({eid(entity)}, 'uses', {eid('hub')}, 0.8, NULL, 1.0)")
    op["settle"] = dict(JUDGE_SETTLE)
    return op


def judge_scenario(config: str, stub: dict, ops: list) -> dict:
    return {"config": config, "seed": JUDGE_SEED, "extractor": stub, "shared_stub": True,
            "ops": ops}


def expect(op: dict, *queries: str) -> dict:
    """``op`` with queries that must answer true on both banks after it."""
    return {**op, "expect": [*op.get("expect", ()), *queries]}


def judge_restart(config: str, until: str | None = None) -> dict:
    """Both daemons restarted on ``config``, then the judges' settle."""
    op = {"op": "restart", "config": config, "settle": dict(JUDGE_SETTLE)}
    if until:
        op["settle"]["until"] = until
    return op


def _table(state, name):
    return state["rows"].get(f"public.{name}")


# A served entry's ``surprise``: an entry each side stored itself holds its
# own surprise (``1 - max_sim`` over its own embeddings), so the logged value
# compares as a stored surprise does, within the measured ``surprise_abs``.
EVENT_SURPRISE_TOL = json.loads(TOLERANCE_FILE.read_text(encoding="utf-8"))["surprise_abs"]
EVENT_TOLERANCES = {**dbstate.EVENT_TOLERANCES, "surprise": EVENT_SURPRISE_TOL}


def _float_pair_free(x, y) -> None:
    dbstate.pair_floats(x, y, EVENT_TOLERANCES)


def run_root(prefix: str = "w2e") -> Path:
    """Keep each invocation's homes and evidence separate, including on failure."""
    return Path(tempfile.mkdtemp(prefix=f"{prefix}-{os.getpid()}-", dir=daemons.scratch_root()))


def start_stubs(scn: dict, names) -> dict[str, StubExtractor]:
    """One started stub per name when the scenario declares an extractor
    (``shared_stub``: one for both daemons, another for the seed)."""
    if "extractor" not in scn:
        return {}
    stubs: dict[str, StubExtractor] = {}
    try:
        for n in names:
            if scn.get("shared_stub") and n == "rust" and "python" in stubs:
                stubs[n] = stubs["python"]
                continue
            stubs[n] = StubExtractor(scn["extractor"], n).start()
    except BaseException:
        close_stubs(stubs)
        raise
    return stubs


def close_stubs(stubs: dict[str, StubExtractor]) -> None:
    for stub in stubs.values():
        stub.close()


def side_key(side: str) -> str:
    """The bearer key a side sends to a shared stub."""
    return f"side-{side}"


def side_auth(side: str) -> str:
    from stub_extractor import auth_digest
    return auth_digest(f"Bearer {side_key(side)}")


def scenario_config(scn: dict, stub: StubExtractor | None) -> str | None:
    """The scenario's config, ``@STUB@`` replaced by the stub's origin."""
    config = scn.get("config")
    if config and stub is not None:
        config = config.replace("@STUB@", stub.origin)
    return config


JUDGE_TABLES = ("entity_proposals", "merge_decisions", "dismissed_pairs", "edge_proposals",
                "entities", "edges", "meta", "curation_judgments")


def judge_digest(dsn: str) -> str:
    import psycopg
    parts = []
    with psycopg.connect(dsn, autocommit=True) as conn:
        for t in JUDGE_TABLES:
            row = conn.execute(f"SELECT md5(COALESCE(string_agg(x, '|' ORDER BY x), '')) "
                               f"FROM (SELECT t::text AS x FROM {t} t) s").fetchone()
            parts.append(row[0])
    return ",".join(parts)


def settle_sides(spec: dict, dsns: dict, stubs: dict, scn: dict) -> None:
    """Wait until each side's background work is idle: ``until`` (a query
    whose first column must be true) holds, then neither the judge tables
    nor the side's stub requests change for ``quiet_s`` seconds."""
    import psycopg
    quiet = float(spec.get("quiet_s", 3.0))
    deadline = time.monotonic() + float(spec.get("timeout_s", 180.0))
    for side, dsn in dsns.items():
        if spec.get("until"):
            while True:
                with psycopg.connect(dsn, autocommit=True) as conn:
                    ok = conn.execute(spec["until"]).fetchone()[0]
                if ok:
                    break
                if time.monotonic() > deadline:
                    raise RuntimeError(f"{side}: settle condition never held: {spec['until']}")
                time.sleep(0.2)
        last, since = None, time.monotonic()
        while True:
            count = stubs[side].count(side_auth(side) if scn.get("shared_stub") else None) \
                if stubs else 0
            snap = (judge_digest(dsn), count)
            if snap != last:
                last, since = snap, time.monotonic()
            elif time.monotonic() - since >= quiet:
                break
            if time.monotonic() > deadline:
                raise RuntimeError(f"{side}: background work did not settle")
            time.sleep(0.2)


def extractor_env(scn: dict, stub: StubExtractor | None, side: str | None = None) -> dict:
    """The dream-extractor endpoint variables pointing a daemon at its stub
    (``shared_stub``: with the side's own key on every judge endpoint)."""
    if stub is None:
        return {}
    spec = scn.get("extractor") or {}
    env = {"PSEUDOLIFE_DREAM_BASE_URL": stub.base_url,
           "PSEUDOLIFE_DREAM_MODEL": spec.get("model", "stub-model")}
    if scn.get("shared_stub") and side:
        for name in ("PSEUDOLIFE_DREAM_API_KEY", "PSEUDOLIFE_JUDGE_API_KEY",
                     "PSEUDOLIFE_JUDGE_SECOND_API_KEY", "PSEUDOLIFE_JUDGE_THIRD_API_KEY"):
            env[name] = side_key(side)
    if scn.get("extractor_fallback"):
        env["PSEUDOLIFE_DREAM_FALLBACK_BASE_URL"] = stub.fallback_base_url
        env["PSEUDOLIFE_DREAM_FALLBACK_MODEL"] = spec.get("fallback_model", "stub-fallback-model")
    return env


def _request_label(req: dict | None, short: bool = True) -> str:
    if req is None:
        return "<none>"
    digest = req.get("sha256")
    digest = (digest[:16] if short else digest) if digest else "-"
    return f"{req['method']} {req['path']} sha256={digest}"


def extractor_summary(requests: list[dict]) -> list[dict]:
    return [{"method": r["method"], "path": r["path"], "sha256": r["sha256"],
             "authorization": r.get("authorization")} for r in requests]


def extractor_unanswered(side: str, requests: list[dict]) -> list[str]:
    return [f"extractor {side}: unanswered {_request_label(r, short=False)}"
            for r in requests if not r.get("answered")]


def side_env(scn: dict, dsn: str, extra: dict | None = None) -> dict:
    env = {"PSEUDOLIFE_RELEASE_CHECK": "0", "PSEUDOLIFE_PLUGIN_DIR": str(w1a.REPO / "plugin"),
           "PSEUDOLIFE_MCP_DATABASE_URL": dsn, "PSEUDOLIFE_MCP_TOKEN": TOKEN}
    env.update(scn.get("env", {}))
    env.update(extra or {})
    return env


# rust/daemon/src/store.rs SELF_SIMILARITY_EPSILON: a surprise below it is an
# exact duplicate's, stored as exactly 0.
SELF_SIMILARITY_EPSILON = 1e-5


def offline_fixture_model(env) -> bool:
    """Whether ``env`` points the daemon at embedding_fixture.py's mean-pooled
    1,024-dimensional graph (the shape ``harness_fixture`` in
    rust/daemon/src/embed.rs admits), whose vectors follow from its text."""
    root = env.get("PSEUDOLIFE_DAEMON_ONNX_DIR")
    if not root:
        return False
    try:
        config = json.loads((Path(root) / "config.json").read_text(encoding="utf-8"))
        pooling = json.loads((Path(root) / "1_Pooling/config.json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return False
    return (config.get("model_type") == "bert" and config.get("vocab_size") == 9
            and config.get("hidden_size") == 1024 and pooling.get("pooling_mode_mean_tokens") is True)


def fixture_surprises(texts):
    """Each store's surprise when ``texts`` are stored in order into an empty
    flat bank under the offline fixture: 1 for the first, then one minus the
    best cosine against the earlier stores (store.rs ``surprise_from``)."""
    from embedding_fixture import mean_unit_vector

    vectors, surprises = [], []
    for text in texts:
        vector = mean_unit_vector(text)
        best = max((sum(a * b for a, b in zip(vector, other)) for other in vectors), default=None)
        surprise = 1.0 if best is None else min(1.0, 1.0 - best)
        surprises.append(0.0 if surprise < SELF_SIMILARITY_EPSILON else surprise)
        vectors.append(vector)
    return surprises


def saved_counter_history_matches(value, expected):
    if not value or value["preset_name"] != "flat" or value["interaction_count"] != len(expected):
        return False
    history = value["surprise_history"]
    if not isinstance(history, dict) or set(history) != {"flat"}:
        return False
    flat = history["flat"]
    return (bool(value["updated_at"]) and isinstance(flat, list) and len(flat) == len(expected)
            and all(type(a) in (int, float) and abs(a - b) <= COUNTERS_SURPRISE_TOL
                    for a, b in zip(flat, expected)))


def restart_served_diffs(entries, served, prior=None):
    if not isinstance(served, list) or any(
            not isinstance(item, dict) or not isinstance(item.get("components"), dict)
            for item in served):
        return ["search did not persist the served entries and score components"]
    expected = [{"entry_id": entry["id"], "score": entry.get("score"), "rank": i,
                 "via": entry.get("via"), "bank": entry.get("bank")} for i, entry in enumerate(entries)]
    projected = [{key: value for key, value in item.items() if key != "components"} for item in served]
    _float_pair_free(expected, projected)
    diffs = [f"retrieval event served{diff}" for diff in w1a.diff_values(expected, projected)]
    if prior is not None:
        initial = copy.deepcopy(prior)
        current = {row["entry_id"]: copy.deepcopy(row["components"]) for row in served}
        _float_pair_free(initial, current)
        diffs += [f"retrieval event components after restart{diff}"
                  for diff in w1a.diff_values(initial, current)]
    return diffs


# rust/daemon/src/config.rs DEFAULT_QUERY_PREFIX: what the daemon embeds a
# search query with when the config sets no embedding.query_prefix.
DEFAULT_QUERY_PREFIX = ("Instruct: Given a web search query, retrieve relevant passages that "
                        "answer the query\nQuery:")


# The normalized BM25 each clean-exit search serves, in rank order, on an
# empty bank. "build cache" has one candidate (its tag filter leaves one), so
# it is the best and scores 1. The restart query shares "bench" and "port"
# with the first restart text but only "Postgres", which both texts hold,
# with the second, whose BM25 normalizes to 0. Under the offline fixture both
# restart texts embed alike (every word is out of vocabulary), so their dense
# scores tie and BM25 alone decides the order: the rank pins the lexical
# fusion, not the embedding order.
def clean_search_bm25():
    return {
        ("counters-restore", "build cache"): [("The counters note about the build cache.", 1.0)],
        ("search-after-restart", RESTART_QUERY): [(RESTART_TEXTS[0], 1.0),
                                                  (RESTART_TEXTS[1], 0.0)],
    }


def fixture_search_expectation(name, op, stored):
    """The served rows and params a clean-exit search logs on an empty bank
    under the offline fixture; ``stored`` maps each stored text to its
    (entry id, expected surprise)."""
    import w2e_clean_state
    from embedding_fixture import mean_unit_vector

    args = op["args"]
    query = mean_unit_vector(DEFAULT_QUERY_PREFIX + args["query"])
    hits = []
    for text, bm25 in clean_search_bm25()[(name, args["query"])]:
        entry_id, surprise = stored[text]
        dense = sum(a * b for a, b in zip(query, mean_unit_vector(text)))
        hits.append((entry_id, dense, bm25, surprise))
    # A tag filter leaves only the tagged entries as candidates.
    candidates = len(hits) if args.get("tags") else len(stored)
    return {"served": w2e_clean_state.served_rows(hits),
            "params": w2e_clean_state.search_params(args.get("top_k", 1), args.get("tags"),
                                                    candidates)}


def run_clean_lifecycle(name, scn, tag, binary, root, owned, mutant):
    """Run a clean-exit scenario on the native daemon alone and hold every
    step to the whole bank state it must leave (``w2e_clean_state``): each
    store and search, each graceful stop, and each restart. Under the offline
    embedding fixture on an empty bank the computed values are pinned too:
    each store's surprise and vector, and each search's served rows."""
    import psycopg
    import w2e_clean_state as clean
    from background_sessions import graceful_stop
    from collections import Counter
    from embedding_fixture import mean_unit_vector
    from w2e_shutdown_seed import replay

    if scn["seed"]:
        raise ValueError("clean-exit scenario requires a captured seed")
    seed = pg.name(f"pl_cf_w2e_{tag}_t")
    owned.append(seed)
    replay(pg.create(seed), name)
    bank = pg.name(f"pl_cf_w2e_{tag}_rs")
    owned.append(bank)
    dsn = pg.create(bank, template=seed)
    home = daemons.make_home(root, f"{tag}-rs", scn["config"])
    env = w1a.rust_env(side_env(scn, dsn))
    if mutant:
        env["PSEUDOLIFE_DAEMON_MUTANT"] = mutant
    fixture = offline_fixture_model(env)
    # Every computed value is pinned only under the offline fixture. Under
    # another model the first store's surprise is still 1 (the band is empty).
    pinned = fixture
    daemon = daemons.rust_daemon(binary, home, daemons.free_port(), daemons.base_env(home, env))
    steps = []
    served = Counter()
    # The dump the previous step ended on: each step starts by comparing the
    # bank with it, so a write landing after a step's answer still differs.
    last = {}

    def carried(before):
        found = [f"between steps: {diff}" for diff in clean.between_diffs(last["state"], before)]
        last["state"] = before
        return found

    try:
        def start(before, config):
            daemon.start(300)
            w1a.wait_settled([daemon.port], token=TOKEN)
            warmup = wait_warmups({"rust": dsn}, {"rust": before}) if warmup_expected(
                {"config": config}) else []
            client = Mcp(daemon.port)
            client.init()
            return client, warmup

        def stop():
            before = dbstate.dump(dsn)
            found = carried(before)
            graceful_stop(daemon)
            stopped = dbstate.dump(dsn)
            found += [f"graceful stop: {diff}" for diff in clean.stop_diffs(before, stopped, served)]
            served.clear()
            last["state"] = stopped
            return stopped, found

        client, diffs = start(dbstate.dump(dsn), scn["config"])
        last["state"] = dbstate.dump(dsn)
        steps.append({"step": 0, "op": {"op": "init"}, "diffs": diffs})
        hit_ids = None
        pre_restart_components = None
        surprises = []
        # Every stored text in order (a text stored twice counts twice) and
        # the latest (entry id, expected surprise) of each.
        texts = []
        stored = {}
        for index, op in enumerate(scn["ops"], 1):
            diffs = []
            if op["op"] == "restart":
                stopped, diffs = stop()
                (home / "data/config.yaml").write_text(op["config"], encoding="utf-8")
                client, warmup = start(stopped, op["config"])
                diffs += warmup
                booted = dbstate.dump(dsn)
                last["state"] = booted
                restarted = w1a.scrub_declared_rows(booted, stopped)["state"]
                for row in stopped["rows"]["public.meta"]["rows"]:
                    if row[0] == "writer_lease_epoch":
                        row[1] += 1
                diffs.extend(f"restart: {diff}" for diff in dbstate.diff(stopped, restarted))
                answer = {"isError": False, "value": None}
            elif op["op"] == "counters":
                if op["stop"]:
                    diffs += stop()[1]
                value = read_counters(dsn)
                count = len(surprises) if op["stop"] else 2
                # Pinned: the fixture's own surprises; otherwise the values
                # the stores persisted.
                expected = fixture_surprises(texts)[:count] if pinned else surprises[:count]
                if not saved_counter_history_matches(value, expected):
                    diffs.append("saved counter history differs from the successful stores")
                answer = {"isError": False, "value": value}
            elif op["op"] == "tool" and op["name"] in {"memory_store", "memory_search"}:
                before = dbstate.dump(dsn)
                diffs += carried(before)
                began = time.time()
                answer = run_op(op, daemon.port, client, dsn)
                window = (began, time.time())
                after = dbstate.dump(dsn)
                if op["name"] == "memory_search" and answer and not answer["isError"]:
                    event = clean.logged_search(after, op["args"]["query"])
                    if event and "mcp_serve" not in (event["params"] or {}):
                        # The reply can precede a slow projection commit. Stats reads
                        # through the same writer, so wait behind that statement
                        # before pinning the complete bank for this step and the next.
                        stats = run_op(tool("memory_stats"), daemon.port, client, dsn)
                        if not stats or stats["isError"]:
                            diffs.append("could not settle the search projection")
                        after = dbstate.dump(dsn)
                last["state"] = after
                if not answer or answer["isError"]:
                    diffs.append(f"{op['name']} did not succeed")
                elif op["name"] == "memory_store":
                    text = op["args"]["text"]
                    if pinned:
                        surprise = fixture_surprises([*texts, text])[-1]
                    else:
                        surprise = None if texts else 1.0
                    diffs += clean.store_diffs(
                        before, after, text=text, source=op["args"].get("source", "agent"),
                        tags=op["args"].get("tags", []), window=window, surprise=surprise,
                        vector=mean_unit_vector(text) if fixture else None)
                    with psycopg.connect(dsn, autocommit=True) as conn:
                        entry = conn.execute(
                            "SELECT id, surprise FROM entries WHERE text = %s "
                            "ORDER BY id DESC LIMIT 1", (text,)).fetchone()
                    if answer["value"].get("stored") is not True or not entry:
                        diffs.append("fixture store did not persist its entry")
                    else:
                        # MCP's answer rounds surprise; the history is
                        # compared with the full persisted value.
                        surprises.append(entry[1])
                        texts.append(text)
                        stored[text] = (entry[0], surprise)
                else:
                    items = answer["value"].get("entries", [])
                    served.update(item["id"] for item in items)
                    expected = fixture_search_expectation(name, op, stored) if pinned else None
                    diffs += clean.search_diffs(before, after, query=op["args"]["query"],
                                                window=window, expected=expected)
                    if name == "search-after-restart":
                        if {item["text"] for item in items} != set(RESTART_TEXTS):
                            diffs.append("search did not return both restart fixture entries")
                        ids = {item["id"] for item in items}
                        if hit_ids is not None and ids != hit_ids:
                            diffs.append("search returned different entry IDs after restart")
                        hit_ids = ids
                        logged = clean.logged_served(after, op["args"]["query"])
                        diffs.extend(restart_served_diffs(items, logged, pre_restart_components))
                        if pre_restart_components is None and isinstance(logged, list):
                            pre_restart_components = {
                                row["entry_id"]: row["components"] for row in logged
                                if isinstance(row, dict) and "entry_id" in row
                                and "components" in row
                            }
            else:
                raise ValueError(f"{name}: no whole-state contract for step {op!r}")
            if op.get("expect"):
                with psycopg.connect(dsn, autocommit=True) as conn:
                    for query in op["expect"]:
                        row = conn.execute(query).fetchone()
                        if not row or not row[0]:
                            diffs.append(f"expect rust: {query}")
            steps.append({"step": index, "op": op, "diffs": diffs, "rust": answer})
        return {"scenario": name, "steps": steps, "stats": {},
                "pins": {"fixture_values": pinned, "fixture_vectors": fixture}}
    finally:
        daemon.stop()


def expect_diffs(op: dict, dsns: dict) -> list[str]:
    """``op["expect"]``: queries whose first column must answer true on
    each bank once the operation (and its settle) is done, so a scenario
    whose sides both miss the path it is written for still fails."""
    import psycopg
    out = []
    for query in op.get("expect", ()):
        for side, dsn in dsns.items():
            with psycopg.connect(dsn, autocommit=True) as conn:
                row = conn.execute(query).fetchone()
            if not (row and row[0]):
                out.append(f"expect {side}: {query}")
    return out


def warmup_expected(scn: dict) -> bool:
    """Whether the startup warmup probe (spec S17) writes its retrieval
    event: ``memory.retrieval_log.enabled`` (default on) gates every event
    row on both daemons."""
    import yaml
    memory = (yaml.safe_load(scn.get("config") or "") or {}).get("memory") or {}
    return bool((memory.get("retrieval_log") or {}).get("enabled", True))


def warmup_landed(dsn: str, before: dict) -> bool:
    """The warmup probe's event row is committed: a ``warmup probe`` search
    event whose id the pre-start state did not hold (a template may keep its
    seeding daemon's probe)."""
    import psycopg
    t = before["rows"].get("public.retrieval_events", {})
    prior = [r[t["columns"].index("id")] for r in t.get("rows", [])]
    # Only an id past the pre-start sequence is new.
    issued = max([r[5] or 0 for r in before.get("catalog", {}).get("sequences", [])
                  if r[1] == "retrieval_events_id_seq"] or [0])
    with psycopg.connect(dsn, autocommit=True) as conn:
        return conn.execute(
            "SELECT 1 FROM retrieval_events WHERE query_text = 'warmup probe' "
            "AND origin = 'search' AND NOT (id = ANY(%s::bigint[])) AND id > %s",
            (prior, issued)).fetchone() is not None


def wait_warmups(dsns: dict, before: dict, deadline_s: float = 300.0,
                 landed=warmup_landed) -> list[str]:
    """Wait until each side's warmup probe event has landed, up to the
    deadline, and return a difference for each side whose never did.

    ``wait_settled`` returns once init is done, but each daemon runs the
    probe after init on its own task. Before ``dbstate.dump`` read every row
    from one snapshot, it read sequences before rows, so a probe committing
    between the two reads showed its row without its ``nextval``;
    ``scrub_declared_rows`` rightly refused that pair and step 0 reported
    ``retrieval_events[...]: row only in`` one side (fact-set-tuned,
    dream-deep-dry, review-actions, 2026-10-19/20). The snapshot dump turns
    that around, since sequence values are not transactional: a probe that
    took its ``nextval`` before the dump's sequence read but committed after
    the snapshot began shows the sequence moved without its row. A probe
    still running at step 1 could also take an id the step's own search
    would have had. Waiting for the probe to land covers both."""
    pending = set(dsns)
    end = time.monotonic() + deadline_s
    while pending:
        pending = {side for side in pending if not landed(dsns[side], before[side])}
        if not pending or time.monotonic() >= end:
            break
        time.sleep(0.25)
    return [f"warmup: {side}'s startup probe event did not land within {deadline_s:g}s"
            for side in sorted(pending)]


RESTART_QUERY = "which port does the bench Postgres use"

RESTART_TEXTS = ("The bench Postgres listens on port 5434 on the dev box.",
                 "The live bank's Postgres container is never used for tests.")


# ── scenarios ─────────────────────────────────────────────────────────────

SCENARIOS: dict[str, dict] = {
    # Restore counters and lazy access counts through an observed clean exit.
    # Keep periodic saves outside this phase: reads deliberately do not move
    # the autosave fingerprint, so a timer firing between store and search
    # would make the expected query count nondeterministic.
    "counters-restore": {
        "clean_stop": True,
        "config": COUNTERS_CONFIG,
        "env": {"PSEUDOLIFE_MCP_AUTOSAVE_SECONDS": "3600"},
        "seed": [],
        "ops": [
            store("The counters note about the build cache.", source="pseudolife-mcp",
                  tags=["counter-cache"]),
            store("The counters note about the token rotation.", source="pseudolife-mcp"),
            # Select the access-count witness independently of embedding rank.
            tool("memory_search", query="build cache", top_k=1, tags=["counter-cache"]),
            {"op": "restart", "config": COUNTERS_CONFIG},
            dict(counters(), expect=[
                "SELECT interaction_count = 2 AND tier_queries = 1 "
                "AND (tier_hits->>'flat')::int = 1 FROM cms_counters WHERE id = 1",
                "SELECT access_count = 1 FROM entries WHERE text = "
                "'The counters note about the build cache.'",
            ]),
            store("The counters note after the restart.", source="pseudolife-mcp"),
            counters(),
            dict(counters(stop=True), expect=[
                "SELECT interaction_count = 3 AND tier_queries = 1 "
                "AND (tier_hits->>'flat')::int = 1 FROM cms_counters WHERE id = 1",
                "SELECT access_count = 1 FROM entries WHERE text = "
                "'The counters note about the build cache.'",
            ]),
        ],
    },
    # A search over entries the daemon stored itself, before and after a
    # restart.
    "search-after-restart": {
        "clean_stop": True,
        "env": {"PSEUDOLIFE_MCP_AUTOSAVE_SECONDS": "3600"},
        "config": None,
        "seed": [],
        "ops": [
            *[store(t) for t in RESTART_TEXTS],
            dict(tool("memory_search", query=RESTART_QUERY, top_k=2, verbose=True), expect=[
                f"SELECT count(*) = 1 FROM retrieval_events WHERE query_text = '{RESTART_QUERY}'"]),
            # A restart writes some config: the default board setting, unchanged.
            {"op": "restart", "config": "coordination:\n  enabled: true\n",
             "expect": ["SELECT count(*) = 2 FROM entries WHERE access_count = 1 AND text IN ("
                        + ", ".join("'%s'" % t.replace("'", "''") for t in RESTART_TEXTS) + ")"]},
            dict(tool("memory_search", query=RESTART_QUERY, top_k=2, verbose=True), expect=[
                f"SELECT count(*) = 2 FROM retrieval_events WHERE query_text = '{RESTART_QUERY}'"]),
        ],
    },
}

import w2e_queue_judges  # noqa: E402

_QUEUE_JUDGES = w2e_queue_judges.scenarios(sys.modules[__name__])
SCENARIOS.update(_QUEUE_JUDGES)

# counters-save-off is caught by counters-restore; the rest by the queue
# judge scenario named beside each in w2e_queue_judges.py.
MUTANTS = ["counters-save-off", *w2e_queue_judges.MUTANTS]


# ── running ───────────────────────────────────────────────────────────────

def run_op(op: dict, port: int, mcp: Mcp, dsn: str) -> dict | None:
    if op["op"] == "tool":
        return mcp.call(op["name"], op["args"], [tuple(h) for h in op.get("headers", [])])
    raise ValueError(f"no runner for step {op!r}")


# Operations on the daemon's data directory rather than the daemon.
HOME_OPS = ("snapshot_file",)


def home_op(op: dict, home: Path) -> dict:
    """``snapshot_file``: the newest ``graph_snapshots/graph-*.json`` (its
    tables, each a list of rows) and the number of such files."""
    snaps = home / "data" / "graph_snapshots"
    names = sorted(p.name for p in snaps.glob("graph-*.json")) if snaps.is_dir() else []
    tables = json.loads((snaps / names[-1]).read_text(encoding="utf-8")) if names else {}
    return {"isError": False, "value": {"files": len(names), "tables": tables}}


def run_scenario(name: str, binary: Path, root: Path, mutant: str | None = None) -> dict:
    owned = []
    try:
        scn = SCENARIOS[name]
        if name in _QUEUE_JUDGES:
            return w2e_queue_judges.run_native(
                sys.modules[__name__], name, scn, binary, root, owned, mutant)
        return run_clean_lifecycle(name, scn, name.replace("-", "_"), binary, root, owned, mutant)
    finally:
        for database in reversed(owned):
            pg.drop(database)


def main() -> int:
    ap = argparse.ArgumentParser(allow_abbrev=False)
    ap.add_argument("mode", choices=["live", "mutants"])
    ap.add_argument("--rust-bin", type=Path, required=True)
    ap.add_argument("--only", nargs="+", required=True, choices=SCENARIOS, metavar="NAME")
    ap.add_argument("--out", type=Path)
    ap.add_argument("--mutants", nargs="*", choices=MUTANTS, metavar="NAME")
    args = ap.parse_args()
    if _DATABASE_TURN_MARKER.exists():
        _turn_sys = __import__("sys")
        _turn_root = str(__import__("pathlib").Path(__file__).resolve().parents[3])
        _turn_sys.path.insert(0, _turn_root)
        try:
            from rust.harness_support.database_turn import require_turn

            require_turn(holder="standalone database harness", contain=True)
        finally:
            _turn_sys.path.remove(_turn_root)
    names = args.only
    args.rust_bin = args.rust_bin.resolve()
    root = run_root()
    results = []
    if args.mode == "mutants":
        caught = {}
        for m in args.mutants or MUTANTS:
            diffs = 0
            for n in names:
                r = run_scenario(n, args.rust_bin, root, mutant=m)
                diffs += sum(len(s["diffs"]) for s in r["steps"])
            caught[m] = diffs
            print(f"mutant {m}: {diffs} diffs")
        summary = {"mutants": caught, "uncaught": [m for m, d in caught.items() if d == 0]}
        print(json.dumps(summary))
        if args.out:
            args.out.write_text(json.dumps(summary, indent=1), encoding="utf-8")
        return 1 if summary["uncaught"] else 0
    for n in names:
        if args.out:
            args.out.write_text(json.dumps({"complete": False, "planned_scenarios": names,
                                           "scenarios": results}, default=str), encoding="utf-8")
        r = run_scenario(n, args.rust_bin, root)
        results.append(r)
        for s in r["steps"]:
            for d in s["diffs"][:6]:
                print(f"DIFF [{n}] step {s['step']} {json.dumps(s['op'])[:90]}: {d}")
    steps = sum(len(r["steps"]) for r in results)
    diff_steps = sum(1 for r in results for s in r["steps"] if s["diffs"])
    summary = {"scenarios": len(results), "steps": steps, "diff_steps": diff_steps}
    # Which computed values a clean-exit run pinned (run_clean_lifecycle).
    pins = {r["scenario"]: r["pins"] for r in results if "pins" in r}
    if pins:
        summary["pins"] = pins
    print(json.dumps(summary))
    if args.out:
        args.out.write_text(json.dumps({"complete": True, "planned_scenarios": names,
                                       "summary": summary, "scenarios": results}, indent=1,
                                       default=str), encoding="utf-8")
    return 1 if diff_steps else 0


if __name__ == "__main__":
    raise SystemExit(main())
