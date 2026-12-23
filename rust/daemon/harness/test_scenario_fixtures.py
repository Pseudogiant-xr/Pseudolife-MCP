"""What ``run.py``'s scenarios rest on, checked without a daemon.

The seed loader behind ``seeded`` (``seed_entries.py``, ``w2d_seed_rows.py``),
the banks ``dim-mismatch`` and ``mcp-dream-rollback`` prepare, one recorded
plain-text answer, the column reader of a bank dump (``dbstate.py``) and the
environment a harness daemon gets (``daemons.py``). Their only tests left with
the comparisons against the Python daemon (#2551), though the code stayed.

The "Daemon clean-exit checks" step of the Linux cli-store parity shard runs
this file beside ``test_clean_exit_ci.py``, because it has a PostgreSQL, and so
does the batch's harness run. Elsewhere the database cases skip without the
disposable-bank login (``pgdisposable``).
"""
from __future__ import annotations

import sys
from pathlib import Path
from unittest.mock import MagicMock

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parents[2]))

import daemons  # noqa: E402
import database_gate  # noqa: E402
import dbstate  # noqa: E402
import pgdisposable  # noqa: E402
import run  # noqa: E402
from rust.harness_support.schema import load_plan  # noqa: E402

SEED_DSN = "dbname=pl_cf_w2d_fixture"
SCHEMA = load_plan()[0]["schema_version"]


# --- the seed loader ----------------------------------------------------------

def _capture(version) -> dict:
    return {"tables": {"meta": [{"key": "schema_version", "value": version}]}, "sequences": {}}


def test_a_capture_of_another_schema_is_refused_before_connecting(monkeypatch):
    import w2d_seed_rows
    connect = MagicMock()
    monkeypatch.setattr(w2d_seed_rows.psycopg, "connect", connect)
    monkeypatch.setattr(w2d_seed_rows, "check_target", lambda dsn: None)
    for version in (SCHEMA - 1, SCHEMA + 1, str(SCHEMA)):
        with pytest.raises(ValueError, match=f"disagrees with schema plan version {SCHEMA}; re-make"):
            w2d_seed_rows.replay(SEED_DSN, _capture(version))
    connect.assert_not_called()


def test_the_seeded_entries_keep_their_captured_clock(monkeypatch):
    import seed_entries
    replay = MagicMock()
    monkeypatch.setattr(seed_entries, "replay", replay)
    monkeypatch.setattr("time.time", lambda: 1_800_000_000.0)
    seed_entries.seed(SEED_DSN)
    dsn, bank = replay.call_args.args
    assert dsn == SEED_DSN
    assert next(row["ts"] for row in bank["tables"]["entries"] if row["id"] == 1) == 1795000000.25


# --- an answer and an environment ---------------------------------------------

def test_the_tokenless_woke_answer_compares_as_a_served_body():
    case = next(c for c in run.Tokenless().cases() if c["name"] == "tokenless hook woke authorized")
    assert case["declared"] is None
    served = {"status": 200, "headers": {"content-type": "text/plain; charset=utf-8"}, "bytes": ""}
    assert run.compare_case(case, served, dict(served))["diffs"] == []
    assert run.compare_case(case, served, dict(served, status=501))["diffs"]
    assert run.compare_case(case, served, dict(served, bytes="woken"))["diffs"]


def test_a_harness_daemon_keeps_the_callers_cpu_precision_and_no_other_setting(monkeypatch, tmp_path):
    monkeypatch.setenv("PSEUDOLIFE_EMBEDDING_CPU_DTYPE", "fp32")
    monkeypatch.setenv("PSEUDOLIFE_MCP_DATABASE_URL", "dbname=pseudolife_memory")
    env = daemons.base_env(tmp_path, {})
    assert env["PSEUDOLIFE_EMBEDDING_CPU_DTYPE"] == "fp32"
    assert "PSEUDOLIFE_MCP_DATABASE_URL" not in env


# --- banks on the disposable PostgreSQL ---------------------------------------

def _quietly(action, what):
    """``action()``. pytest prints the arguments of a failing call, and a test
    must not print the address of its bank, so a failure is named without them."""
    failure = None
    try:
        return action()
    except Exception as error:
        failure = type(error).__name__
    return pytest.fail(f"{what}: {failure}", pytrace=False)


@pytest.fixture
def bank(monkeypatch):
    """The DSN of a new, empty bank in the route harness's own slice, safe to
    print: libpq reads the rest of the login from the environment."""
    from psycopg.conninfo import conninfo_to_dict, make_conninfo
    if not pgdisposable.LOGIN_FILE.exists():
        database_gate.unavailable("no disposable-bank login here",
                                  "create it once on the daemon host with `pseudolife-mcp test-login "
                                  "create`, or point PSEUDOLIFE_TEST_PG_LOGIN_FILE at it")
    name = run.pg.name(run.pg.PREFIX + "fixtures")
    try:
        parts = conninfo_to_dict(_quietly(lambda: run.pg.create(name), "no disposable bank"))
        monkeypatch.setenv("PGPASSWORD", parts.pop("password"))
        yield make_conninfo(**parts)
    finally:
        _quietly(lambda: run.pg.drop(name), f"{name} was not dropped")


def _tables(dsn) -> list[str]:
    import psycopg
    with psycopg.connect(dsn) as conn:
        return [row[0] for row in conn.execute("SELECT table_name FROM information_schema.tables "
                                               "WHERE table_schema = 'public' ORDER BY 1").fetchall()]


def test_a_partly_filled_bank_is_refused_and_a_fresh_one_is_seeded(bank):
    import psycopg
    import w2d_seed_rows
    with psycopg.connect(bank, autocommit=True) as conn:
        conn.execute("CREATE TABLE entries (id INT PRIMARY KEY)")  # and no ``meta``
        with pytest.raises(ValueError, match="requires a fresh disposable bank"):
            w2d_seed_rows.replay(bank, _capture(SCHEMA))
        assert _tables(bank) == ["entries"]
        conn.execute("DROP TABLE entries")
    w2d_seed_rows.replay(bank, _capture(SCHEMA))
    assert {"entries", "facts", "meta"} <= set(_tables(bank))


def test_a_dump_reads_every_tables_columns_and_key_in_order(bank):
    import psycopg
    with psycopg.connect(bank, autocommit=True) as conn:
        # The key's order (b, c, a) is neither the columns' nor the names'.
        conn.execute("CREATE TABLE multi (c INT, gone INT, a INT, b TEXT, PRIMARY KEY (b, c, a))")
        conn.execute("ALTER TABLE multi DROP COLUMN gone")
        conn.execute("INSERT INTO multi (c, a, b) VALUES (1, 2, 'x'), (2, 1, 'x'), (1, 1, 'y'), (1, 1, 'x')")
        conn.execute("CREATE TABLE keyless (n INT, tag TEXT)")
        conn.execute("INSERT INTO keyless VALUES (2, 'a'), (1, 'b'), (1, 'a')")
        conn.execute("CREATE TABLE spare (id INT PRIMARY KEY)")
        conn.execute("CREATE SCHEMA side")
        conn.execute("CREATE TABLE side.multi (k TEXT PRIMARY KEY)")
        conn.execute("INSERT INTO side.multi VALUES ('z'), ('a')")
        read, tables = dbstate._columns_by_table(conn), dbstate._tables(conn)
    assert read["cols"][("public", "multi")] == [("c", "integer"), ("a", "integer"), ("b", "text")]
    assert {table: read["pks"].get(table) for table in tables} == {
        ("public", "keyless"): None, ("public", "multi"): ["b", "c", "a"], ("public", "spare"): ["id"],
        ("side", "multi"): ["k"]}
    rows = dbstate.dump(bank)["rows"]
    assert rows["public.multi"] == {"columns": ["c", "a", "b"],
                                    "rows": [[1, 1, "x"], [1, 2, "x"], [2, 1, "x"], [1, 1, "y"]]}
    assert rows["public.keyless"] == {"columns": ["n", "tag"], "rows": [[1, "a"], [1, "b"], [2, "a"]]}
    assert rows["public.spare"] == {"columns": ["id"], "rows": []}
    assert rows["side.multi"]["rows"] == [["a"], ["z"]]


def test_dim_mismatch_prepares_one_table_of_another_width(bank):
    import psycopg
    run.DimMismatch().prepare_template(bank)
    with psycopg.connect(bank, autocommit=True) as conn:
        assert conn.execute("SELECT table_name FROM information_schema.tables "
                            "WHERE table_schema = 'public'").fetchall() == [("entries",)]
        assert conn.execute("SELECT attname, atttypmod FROM pg_attribute WHERE attrelid = "
                            "'public.entries'::regclass AND attnum > 0 ORDER BY attnum").fetchall() == [
            ("id", -1), ("embedding", 384)]


def test_dream_rollback_seeds_the_runs_its_recording_names(bank):
    """A committed run with one journal row, then a newer failed one, with the
    ids the committed recording answers with."""
    import psycopg
    scenario = run.SCENARIOS["mcp-dream-rollback"]()
    scenario.prepare_template(bank)
    with psycopg.connect(bank, autocommit=True) as conn:
        runs = conn.execute("SELECT id, status FROM dream_runs ORDER BY id").fetchall()
        journal = conn.execute("SELECT run_id, seq, action FROM dream_run_slots").fetchall()
        cursor = conn.execute("SELECT value FROM meta WHERE key = 'cortex_dream_cursor'").fetchone()[0]
    assert runs == [(1, "committed"), (2, "failed")] and scenario.first_run == 1
    answers = [r["json"] for r in run.load_golden("mcp-dream-rollback")["responses"]]
    failed, stale, _, reverted, _ = (a["structuredContent"] for a in answers[:5])
    assert failed["runs"] == [{"id": 2, "status": "failed"}]
    assert stale["latest"] == reverted["run_id"] == scenario.first_run
    assert journal == [(1, seq, action) for seq, action in answers[5]["journal"]]
    assert cursor == answers[5]["cursor"]
