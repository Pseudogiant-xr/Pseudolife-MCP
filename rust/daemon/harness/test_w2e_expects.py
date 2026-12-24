"""The kept w2e scenarios' checks read only the rows they mean.

Each SQL test runs on a disposable bench database with the schema, some
unrelated rows and the scenario's own: the check holds there, and the state
it guards against still fails it. The seed captures and the queue judges'
contract are pinned by digest.
"""
import importlib
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parents[2]))

ZERO_VECTOR = "array_fill(0, ARRAY[1024])::vector"


@pytest.fixture
def harness(monkeypatch):
    import pgdisposable as pg
    from rust.cli_harness.run_names import RunNames
    h = importlib.import_module("w2e")
    monkeypatch.setattr(pg, "NAMES", RunNames())
    return h


@pytest.fixture
def bank(harness):
    import pgdisposable
    if not pgdisposable.LOGIN_FILE.exists():
        import database_gate
        database_gate.unavailable("no disposable-bank login here",
                                  "create it once on the daemon host with `pseudolife-mcp test-login "
                                  "create`, or point PSEUDOLIFE_TEST_PG_LOGIN_FILE at it")
    import psycopg
    from rust.harness_support.schema import ensure_schema
    pg = pgdisposable.Slice("w2e")
    name = pg.name("pl_cf_w2e_real_expects")
    dsn = pg.create(name)
    try:
        with psycopg.connect(dsn, autocommit=True) as conn:
            ensure_schema(conn)
            yield conn, dsn
    finally:
        pg.drop(name)


def holds(conn, query) -> bool:
    row = conn.execute(query).fetchone()
    return bool(row and row[0])


@pytest.mark.parametrize("name,expected", [
    ("w2e_queue_seed_rows.json", "ab08f5b5e968a2ecfc23171a1c7900e30afd1634c5c4fbc42510936655d3f719"),
    ("w2e_queue_contract.json", "51f13877fac006b1856fd9dbaf2658898e2a679a0043b6d4de15ae65002002f8"),
    # The shutdown and commit-loss templates (w2e_shutdown_seed.replay).
    ("commit_loss_seed_rows.json", "c47cdfb9c0866526e20ef68347a3bb7729a6012208cdedfd61353d47182ddecc"),
])
def test_queue_seed_capture_is_pinned(name, expected):
    import hashlib

    capture = (HERE / name).read_text(encoding="utf-8")
    assert hashlib.sha256(capture.encode()).hexdigest() == expected


def test_queue_candidate_reopen_wait_requires_both_moved_bindings(bank):
    from psycopg.types.json import Jsonb
    from w2e_queue_judges import CANDIDATES_DONE, DISMISSED_PAIR, candidate_reopen_wait

    conn, _ = bank
    generation, previous, next_evidence = "1" * 64, "a" * 64, "b" * 64

    def meta(key, value):
        conn.execute("INSERT INTO meta(key,value) VALUES (%s,%s) "
                     "ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value", (key, Jsonb(value)))

    def judged(value, complete):
        meta("deep_candidates_judged", {"ts": 12, "generation": value, "complete": complete})

    def decision(number, state, fingerprint):
        meta(f"automatic_review_decision_v1:{number}",
             {"queue": "candidate", "pair": list(DISMISSED_PAIR), "state": state,
              "evidence_fingerprint": fingerprint})

    meta("deep_last_apply", {"ts": 12})
    judged(generation, True)
    decision(1, "reopened", "0" * 64)
    decision(2, "active", previous)
    wait = candidate_reopen_wait(generation, previous)
    assert holds(conn, CANDIDATES_DONE)
    assert not holds(conn, wait)
    decision(2, "reopened", previous)
    decision(3, "active", next_evidence)
    assert not holds(conn, wait)
    judged("2" * 64, False)
    assert not holds(conn, wait)
    judged("2" * 64, True)
    decision(3, "active", previous)
    assert not holds(conn, wait)
    decision(3, "active", next_evidence)
    decision(2, "reopened", "9" * 64)
    assert not holds(conn, wait)
    decision(2, "reopened", previous)
    assert holds(conn, wait)


def entry(conn, text, access_count=0, reinforcements=0, explicit=0):
    conn.execute(
        "INSERT INTO entries (band, text, embedding, ts, access_count, reinforcements, "
        f"explicit_reinforcements) VALUES ('flat', %s, {ZERO_VECTOR}, 1.0, %s, %s, %s)",
        (text, access_count, reinforcements, explicit))


def test_search_after_restart_counts_only_the_scenarios_entries(bank, harness):
    conn, _ = bank
    (query,) = [q for op in harness.SCENARIOS["search-after-restart"]["ops"]
                if op["op"] == "restart" for q in op["expect"]]
    texts = [op["args"]["text"] for op in harness.SCENARIOS["search-after-restart"]["ops"]
             if op.get("name") == "memory_store"]
    assert len(texts) == 2 and any("'" in t for t in texts)
    entry(conn, "A real entry read once.", access_count=1)
    entry(conn, "Another real entry read once.", access_count=1)
    entry(conn, texts[0], access_count=1)
    entry(conn, texts[1], access_count=1)
    assert not holds(conn, "SELECT count(*) = 2 FROM entries WHERE access_count = 1")
    assert holds(conn, query)
    # The near miss: a search whose access bump was lost fails it.
    conn.execute("UPDATE entries SET access_count = 0 WHERE text = %s", (texts[1],))
    assert not holds(conn, query)


def test_rust_reads_a_zero_budget_as_no_budget():
    # The guide promises that a zero time budget turns the limit off. No Rust
    # test covers it, so this pins the line in recall.rs that does it.
    src = (HERE.parent / "src" / "recall.rs").read_text(encoding="utf-8")
    assert ("time_budget: (rc.time_budget_seconds > 0.0)"
            ".then_some(rc.time_budget_seconds)") in src
