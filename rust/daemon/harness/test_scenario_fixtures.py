"""What ``run.py``'s scenarios rest on, checked without a daemon.

The bank ``mcp-dream-rollback`` prepares, the column reader of a bank dump
(``dbstate.py``) and the environment a harness daemon gets (``daemons.py``).
Their only tests left with the comparisons against the Python daemon (#2551),
though the code stayed.

The "Daemon clean-exit checks" step of the Linux cli-store parity shard runs
this file beside ``test_clean_exit_ci.py``, because it has a PostgreSQL, and so
does the batch's harness run. Elsewhere the database cases skip without the
disposable-bank login (``pgdisposable``).
"""
from __future__ import annotations

import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parents[2]))

import daemons  # noqa: E402
import database_gate  # noqa: E402
import dbstate  # noqa: E402
import pgdisposable  # noqa: E402
import run  # noqa: E402

# --- a harness daemon's environment ---------------------------------------------

def test_a_harness_daemon_keeps_the_callers_cpu_precision_and_no_other_setting(monkeypatch, tmp_path):
    monkeypatch.setenv("PSEUDOLIFE_EMBEDDING_CPU_DTYPE", "fp32")
    monkeypatch.setenv("PSEUDOLIFE_MCP_DATABASE_URL", "dbname=pseudolife_memory")
    env = daemons.base_env(tmp_path, {})
    assert env["PSEUDOLIFE_EMBEDDING_CPU_DTYPE"] == "fp32"
    assert "PSEUDOLIFE_MCP_DATABASE_URL" not in env


# --- banks on the disposable PostgreSQL ---------------------------------------

@pytest.fixture
def bank():
    """The DSN of a new, empty bank in the route harness's own slice."""
    if not pgdisposable.LOGIN_FILE.exists():
        database_gate.unavailable("no disposable-bank login here",
                                  "create it once on the daemon host with `pseudolife-mcp test-login "
                                  "create`, or point PSEUDOLIFE_TEST_PG_LOGIN_FILE at it")
    name = run.pg.name(run.pg.PREFIX + "fixtures")
    try:
        yield run.pg.create(name)
    finally:
        run.pg.drop(name)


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
    assert failed["run_id"] == 2 and failed["status_before_undo"] == "failed"
    assert "memory_history" in failed["warning"]
    assert stale["latest"] == reverted["run_id"] == scenario.first_run
    assert journal == [(1, seq, action) for seq, action in answers[5]["journal"]]
    assert cursor == answers[5]["cursor"]
