"""Database state of a disposable bank, as comparable JSON.

``dump`` captures the catalog (extensions, schemas, tables, columns, types,
defaults, constraints, indexes, sequences, functions, triggers, views) and
every row of every table, ordered by its primary key (or by every column
when a table has none). ``diff`` compares two dumps after the declared
normalizers, which replace nondeterministic values by rule, never by hand:

* ``NONDETERMINISTIC`` names ``(table, column)`` pairs whose values are
  wall-clock times or random identifiers. A rule ``"clock"`` keeps only
  null-or-not (two inserts may share a clock tick on one side and not the
  other); any other rule also keeps equality between values in the same
  dump, so a write that changes WHICH rows share an identifier still shows.
  An existing row's clock is compared exactly.
* ``event_scores_free`` compares the scores a retrieval event's served
  entries carry within ``EVENT_SCORE_TOL``, as the search harnesses do.
"""
from __future__ import annotations

from contextvars import ContextVar
import json
import math
from pathlib import Path
import time as clock
import uuid
from datetime import date, datetime, time
from decimal import Decimal

import psycopg
from psycopg import sql


def _connect(*args, **kwargs):
    marker = Path.home() / ".pseudolife-mcp/locks/test-postgres.turn-enabled"
    if marker.exists():
        # Standalone comparator tests need no repository-root import path on
        # ordinary machines. Resolve the optional support package only here.
        import sys

        root = str(Path(__file__).resolve().parents[3])
        inserted = root not in sys.path
        if inserted:
            sys.path.insert(0, root)
        try:
            from rust.harness_support.database_turn import require_turn

            require_turn(holder="database state harness")
        finally:
            if inserted:
                sys.path.remove(root)
    return psycopg.connect(*args, **kwargs)

# (table, column) -> why its value is not reproducible across two runs.
NONDETERMINISTIC: dict[tuple[str, str], str] = {}

# Tables whose rows the Python oracle writes and the Rust daemon does not
# yet, with the batch that ports the writer. Each is dumped with its catalog
# and no rows, and is a declared divergence in rust/daemon/divergences.md;
# the porting batch deletes its entry and proves the rows instead.
UNPORTED_ROWS: dict[str, str] = {
    # Both daemons' autosave and clean-exit flush write the counters row (D2,
    # schema v57; Rust since B4), each on its own autosave clock, so a
    # per-step dump cannot compare it. w2e.py's counters scenarios compare the
    # row at fixed points instead (its `counters` op).
    "cms_counters": "B4",
    # Both daemons' gate activity (schema v58): each refresher writes it on
    # its own once-a-minute clock with wall-clock times, so a per-step dump
    # cannot compare it either. The writer is ported (principal_activity.rs);
    # its sequences are compared against the Python recorder's goldens
    # (goldens/principal-activity.json) and its SQL by its database tests.
    "principal_activity": "v58-clock",
    "rejected_bearers": "v58-clock",
}

_CATALOG = {
    "extensions": "SELECT extname, extversion, n.nspname FROM pg_extension e "
                  "JOIN pg_namespace n ON n.oid = e.extnamespace ORDER BY extname",
    "schemas": "SELECT nspname FROM pg_namespace WHERE nspname NOT LIKE 'pg\\_%' "
               "AND nspname <> 'information_schema' ORDER BY 1",
    "columns": "SELECT table_schema, table_name, ordinal_position, column_name, data_type, "
               "udt_name, character_maximum_length, numeric_precision, is_nullable, "
               "column_default, is_identity, identity_generation, is_generated, "
               "generation_expression FROM information_schema.columns "
               "WHERE table_schema NOT IN ('pg_catalog', 'information_schema') "
               "ORDER BY 1, 2, 3",
    "constraints": "SELECT n.nspname, c.relname, con.conname, con.contype, "
                   "pg_get_constraintdef(con.oid, true) FROM pg_constraint con "
                   "JOIN pg_class c ON c.oid = con.conrelid "
                   "JOIN pg_namespace n ON n.oid = c.relnamespace "
                   "WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') ORDER BY 1, 2, 3",
    "indexes": "SELECT schemaname, tablename, indexname, indexdef FROM pg_indexes "
               "WHERE schemaname NOT IN ('pg_catalog', 'information_schema') ORDER BY 1, 2, 3",
    "sequences": "SELECT schemaname, sequencename, data_type::text, start_value, increment_by, "
                 "last_value FROM pg_sequences "
                 "WHERE schemaname NOT IN ('pg_catalog', 'information_schema') ORDER BY 1, 2",
    "functions": "SELECT n.nspname, p.proname, pg_get_function_identity_arguments(p.oid), "
                 "md5(pg_get_functiondef(p.oid)) FROM pg_proc p "
                 "JOIN pg_namespace n ON n.oid = p.pronamespace "
                 "LEFT JOIN pg_depend d ON d.objid = p.oid AND d.deptype = 'e' "
                 "WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') "
                 "AND d.objid IS NULL AND p.prokind IN ('f', 'p') ORDER BY 1, 2, 3",
    "triggers": "SELECT event_object_schema, event_object_table, trigger_name, "
                "action_timing, event_manipulation, action_statement "
                "FROM information_schema.triggers ORDER BY 1, 2, 3, 5",
    "views": "SELECT table_schema, table_name, md5(view_definition) FROM information_schema.views "
             "WHERE table_schema NOT IN ('pg_catalog', 'information_schema') ORDER BY 1, 2",
    "column_types": "SELECT n.nspname, c.relname, a.attnum, a.attname, "
                    "format_type(a.atttypid, a.atttypmod), a.attnotnull, a.attidentity::text "
                    "FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid "
                    "JOIN pg_namespace n ON n.oid = c.relnamespace "
                    "WHERE a.attnum > 0 AND NOT a.attisdropped AND c.relkind IN ('r', 'p') "
                    "AND n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') "
                    "ORDER BY 1, 2, 3",
    "sequence_bounds": "SELECT schemaname, sequencename, min_value, max_value, cache_size, cycle "
                       "FROM pg_sequences WHERE schemaname NOT IN ('pg_catalog', 'information_schema') "
                       "ORDER BY 1, 2",
    "owners_and_comments": "SELECT n.nspname, c.relname, c.relkind::text, "
                           "pg_get_userbyid(c.relowner), "
                           "obj_description(c.oid, 'pg_class') FROM pg_class c "
                           "JOIN pg_namespace n ON n.oid = c.relnamespace "
                           "WHERE n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') "
                           "ORDER BY 1, 2",
}


def _plain(value):
    if isinstance(value, (datetime, date, time)):
        return value.isoformat()
    if isinstance(value, (Decimal, uuid.UUID)):
        return str(value)
    if isinstance(value, (bytes, memoryview)):
        return bytes(value).hex()
    if isinstance(value, (list, tuple)):
        return [_plain(v) for v in value]
    if isinstance(value, dict):
        return {k: _plain(v) for k, v in value.items()}
    return value


def _tables(conn) -> list[tuple[str, str]]:
    rows = conn.execute(
        "SELECT n.nspname, c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace "
        "WHERE c.relkind IN ('r', 'p') AND n.nspname NOT IN ('pg_catalog', 'information_schema', "
        "'pg_toast') ORDER BY 1, 2").fetchall()
    return [(s, t) for s, t in rows]


# A dump's column lists and primary keys, read once after every table is
# locked (no ALTER lands until the dump ends): per table they cost two
# catalog queries per dump, 90 ms of a 516 ms dump over a bank-sized copy
# (this PC, bench Postgres, 46 tables, 2026-11-09).
_DUMP_COLUMNS: ContextVar[dict | None] = ContextVar("_DUMP_COLUMNS", default=None)


def _columns_by_table(conn) -> dict:
    """Every table's (column, data type) list in ordinal order and its
    primary key columns in key order, as the per-table queries read them."""
    cols: dict = {}
    for s, t, c, d in conn.execute(
            "SELECT table_schema, table_name, column_name, data_type FROM information_schema.columns "
            "WHERE table_schema NOT IN ('pg_catalog', 'information_schema') "
            "ORDER BY table_schema, table_name, ordinal_position"):
        cols.setdefault((s, t), []).append((c, d))
    pks: dict = {}
    for s, t, a in conn.execute(
            "SELECT n.nspname, c.relname, a.attname FROM pg_index i JOIN pg_class c ON c.oid = i.indrelid "
            "JOIN pg_namespace n ON n.oid = c.relnamespace "
            "JOIN LATERAL unnest(i.indkey) WITH ORDINALITY k(attnum, ord) ON true "
            "JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum "
            "WHERE i.indisprimary ORDER BY n.nspname, c.relname, k.ord"):
        pks.setdefault((s, t), []).append(a)
    return {"cols": cols, "pks": pks}


def _order_columns(conn, schema: str, table: str) -> list[str]:
    prefetched = _DUMP_COLUMNS.get()
    if prefetched is not None:
        return list(prefetched["pks"].get((schema, table))
                    or [c for c, _ in prefetched["cols"].get((schema, table), [])])
    pk = conn.execute(
        "SELECT a.attname FROM pg_index i JOIN pg_class c ON c.oid = i.indrelid "
        "JOIN pg_namespace n ON n.oid = c.relnamespace "
        "JOIN LATERAL unnest(i.indkey) WITH ORDINALITY k(attnum, ord) ON true "
        "JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum "
        "WHERE i.indisprimary AND n.nspname = %s AND c.relname = %s ORDER BY k.ord",
        (schema, table)).fetchall()
    if pk:
        return [r[0] for r in pk]
    cols = conn.execute(
        "SELECT column_name FROM information_schema.columns WHERE table_schema = %s "
        "AND table_name = %s ORDER BY ordinal_position", (schema, table)).fetchall()
    return [r[0] for r in cols]


def prior_rows(before: dict, qualified: str) -> list:
    """``before``'s rows of a table."""
    return list(before["rows"].get(qualified, {}).get("rows", []))


class _Busy(Exception):
    """A dump attempt gave way to a concurrent lock holder; retry it."""


def dump(dsn: str, timeout: float = 60.0) -> dict:
    """Every row and catalog query reads one REPEATABLE READ snapshot, so a
    write committing mid-dump (a prune cascading from dream_runs to
    dream_run_slots) cannot show one table before it and the next after.

    The snapshot's locks last until the dump ends, and a daemon's startup
    schema transaction takes ACCESS EXCLUSIVE locks in its own order, so a
    dump that waited while holding a lock could deadlock it. Every table is
    therefore locked NOWAIT before the snapshot exists, any other wait is
    cut at 100 ms, and a conflict releases everything and retries: the dump
    gives way, holding its locks through a wait of at most 100 ms (catalog
    reads of objects it did not lock). Sequence ``last_value``
    and the ``pg_get_*def`` functions are not transactional and can still be
    newer than the rows."""
    deadline = clock.monotonic() + timeout
    while True:
        try:
            return _dump_once(dsn)
        except (_Busy, psycopg.errors.LockNotAvailable, psycopg.errors.DeadlockDetected,
                psycopg.errors.UndefinedTable):
            if clock.monotonic() > deadline:
                raise
            clock.sleep(0.05)


def _dump_once(dsn: str) -> dict:
    out: dict = {"catalog": {}, "rows": {}}
    with _connect(dsn, autocommit=True) as conn:
        tables = _tables(conn)
    with _connect(dsn) as conn:
        conn.isolation_level = psycopg.IsolationLevel.REPEATABLE_READ
        conn.read_only = True
        # Neither statement takes the snapshot; the first catalog query does,
        # after every table lock is held.
        conn.execute("SET LOCAL lock_timeout = '100ms'")
        if tables:
            conn.execute(sql.SQL("LOCK TABLE {} IN ACCESS SHARE MODE NOWAIT").format(
                sql.SQL(", ").join(sql.Identifier(s, t) for s, t in tables)))
        for key, query in _CATALOG.items():
            out["catalog"][key] = [_plain(list(r)) for r in conn.execute(query).fetchall()]
        if _tables(conn) != tables:
            raise _Busy("tables changed between listing and locking")
        prefetched = _columns_by_table(conn)
        token = _DUMP_COLUMNS.set(prefetched)
        try:
            _dump_tables(conn, tables, prefetched, out)
        finally:
            _DUMP_COLUMNS.reset(token)
    return out


def _dump_tables(conn, tables, prefetched, out) -> None:
    for schema, table in tables:
        order = _order_columns(conn, schema, table)
        # Vectors and other non-JSON types read as text: exact and comparable.
        cols = prefetched["cols"].get((schema, table), [])
        select = ", ".join(
            f'"{c}"::text' if t == "USER-DEFINED" else f'"{c}"' for c, t in cols)
        ordering = ", ".join(f'"{c}"::text' for c in order) or "1"
        key = f"{schema}.{table}"
        if schema == "public" and table in UNPORTED_ROWS:
            rows = []
        else:
            rows = conn.execute(
                f'SELECT {select} FROM "{schema}"."{table}" ORDER BY {ordering}').fetchall()
        out["rows"][key] = {
            "columns": [c for c, _ in cols],
            "rows": [_plain(list(r)) for r in rows],
        }


def _finite_number(value) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def _clock_windows(windows) -> list[tuple[float, float]]:
    """``windows`` (None, or (start, end) pairs) checked: two finite
    times each, start first."""
    out = []
    for pair in windows or ():
        start, end = pair
        if not (_finite_number(start) and _finite_number(end)) or start > end:
            raise ValueError(f"a clock window is two finite times, start first: {pair!r}")
        out.append((float(start), float(end)))
    return out


def normalize(state: dict, rules: dict[tuple[str, str], str] | None = None,
              before: dict | None = None) -> dict:
    """Replace every declared nondeterministic value with a shape token.

    With ``before`` (the bank's state before the run), a row that already
    existed keeps its exact values: a clock column may change only on rows
    the run created, so a rewritten existing timestamp still diffs. A new
    clock value must be a finite number, or it is left raw and diffs."""
    rules = NONDETERMINISTIC if rules is None else rules
    state = json.loads(json.dumps(state))
    for qualified, table in state["rows"].items():
        name = qualified.split(".", 1)[1]
        prior = set()
        if before is not None:
            prior = {json.dumps(r[0], sort_keys=True)
                     for r in before["rows"].get(qualified, {}).get("rows", [])}
        for idx, col in enumerate(table["columns"]):
            if (name, col) not in rules:
                continue
            seen: dict[str, str] = {}
            clock = rules[(name, col)].startswith("clock")
            for row in table["rows"]:
                value = row[idx]
                if value is None:
                    continue
                if clock:
                    if json.dumps(row[0], sort_keys=True) in prior:
                        continue  # an existing row: compared exactly
                    if _finite_number(value):
                        row[idx] = f"<{col}>"
                    continue
                key = json.dumps(value, sort_keys=True)
                row[idx] = seen.setdefault(key, f"<{col}#{len(seen)}>")
    return state


# Search telemetry: a retrieval event's served entries carry their score and
# fusion inputs, which rest on the embeddings and so on float32 arithmetic.
# On a copy of a real bank two daemons' dense components differed by 1.2e-7 to
# 1.4e-6 (forced real-data run, reported 2026-11-10).
EVENT_FLOAT_KEYS = frozenset({"score", "dense", "ce", "bm25", "slot", "recency", "margin"})
EVENT_SCORE_TOL = 2e-4
EVENT_TOLERANCES = {k: EVENT_SCORE_TOL for k in EVENT_FLOAT_KEYS}


def pair_floats(x, y, tolerances: dict[str, float]) -> None:
    """In place: wherever ``x`` and ``y`` hold numbers under the same key
    that ``tolerances`` names, within its tolerance of each other, both
    become ``<key>``; everything else is left for an exact comparison."""
    if isinstance(x, dict) and isinstance(y, dict):
        for k in x.keys() & y.keys():
            a, b = x[k], y[k]
            numbers = (isinstance(a, (int, float)) and isinstance(b, (int, float))
                       and not isinstance(a, bool) and not isinstance(b, bool))
            if numbers and k in tolerances and abs(a - b) <= tolerances[k]:
                x[k] = y[k] = f"<{k}>"
            else:
                pair_floats(a, b, tolerances)
    elif isinstance(x, list) and isinstance(y, list):
        for a, b in zip(x, y):
            pair_floats(a, b, tolerances)


def event_scores_free(a: dict, b: dict) -> tuple[dict, dict]:
    """Copies of two normalized dumps in which each retrieval event both
    hold (matched by id) has its served entries' ``EVENT_FLOAT_KEYS``
    within ``EVENT_SCORE_TOL`` replaced by tokens on both sides. Every other
    column, field and table is left for ``diff`` to compare exactly."""
    a, b = json.loads(json.dumps(a)), json.loads(json.dumps(b))
    ea = a.get("rows", {}).get("public.retrieval_events")
    eb = b.get("rows", {}).get("public.retrieval_events")
    if not (isinstance(ea, dict) and isinstance(eb, dict)) or ea.get("columns") != eb.get("columns") \
            or "served" not in (ea.get("columns") or []):
        return a, b
    at = ea["columns"].index("served")
    by_id = {json.dumps(r[0], sort_keys=True): r for r in eb.get("rows", [])}
    for ra in ea.get("rows", []):
        rb = by_id.get(json.dumps(ra[0], sort_keys=True))
        if rb is not None:
            pair_floats(ra[at], rb[at], EVENT_TOLERANCES)
    return a, b


def diff(a: dict, b: dict, path: str = "") -> list[str]:
    """Differences between two normalized states, as readable strings."""
    out: list[str] = []
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted(set(a) | set(b)):
            if k not in b:
                out.append(f"{path}/{k}: only in python")
            elif k not in a:
                out.append(f"{path}/{k}: only in rust")
            else:
                out += diff(a[k], b[k], f"{path}/{k}")
    elif isinstance(a, list) and isinstance(b, list) and path.endswith("/rows"):
        sa = {json.dumps(r, sort_keys=True) for r in a}
        sb = {json.dumps(r, sort_keys=True) for r in b}
        for r in sorted(sa - sb)[:10]:
            out.append(f"{path}: row only in python: {r[:300]}")
        for r in sorted(sb - sa)[:10]:
            out.append(f"{path}: row only in rust: {r[:300]}")
        if not out and a != b:
            out.append(f"{path}: same rows in a different order")
    elif type(a) is not type(b) or a != b:
        out.append(f"{path}: python {json.dumps(a)[:300]} vs rust {json.dumps(b)[:300]}")
    return out
