"""Which tables and statements each profiled operation uses. See profile-bank.md."""
import json
import subprocess
import time

from profile_bank import SLOT, call, hook, session, store_fixture
from profile_seed import new_queries

CALLS = 8
# An idle PostgreSQL session publishes its table counters after ten seconds.
SETTLE = 11
# One row per table touched and per normalised statement. Values never appear.
TABLES = """SELECT coalesce(json_agg(t), '[]') FROM (
  SELECT relname AS table, coalesce(seq_scan, 0) AS seq, coalesce(idx_scan, 0) AS idx, n_tup_ins AS inserted,
         n_tup_upd AS updated, n_tup_del AS deleted FROM pg_stat_user_tables
  WHERE coalesce(seq_scan, 0) + coalesce(idx_scan, 0) + n_tup_ins + n_tup_upd + n_tup_del > 0
  ORDER BY relname) t;"""
STATEMENTS = """SELECT coalesce(json_agg(s), '[]') FROM (
  SELECT regexp_replace(query, '\\s+', ' ', 'g') AS query, calls, total_exec_time AS ms, rows
  FROM pg_stat_statements JOIN pg_roles ON pg_roles.oid = userid
  WHERE query NOT LIKE '%pg_stat%' ORDER BY total_exec_time DESC) s;"""
RESET = "SELECT pg_stat_statements_reset(); SELECT pg_stat_reset();"


def psql(container, sql):
    done = subprocess.run(["/usr/bin/sudo", "-n", "docker", "exec", "-i", container, "psql", "-X", "-qAt", "-v",
                           "ON_ERROR_STOP=1", "-p", "15436", "-U", "pseudolife", "-d", "profile"],
                          input=sql, capture_output=True, text=True, check=True, timeout=60)
    return done.stdout


def operations(client):
    fresh = new_queries(CALLS, "trace")
    return {
        "idle": lambda i: None,
        "store": lambda i: store_fixture(lambda args: call(client, "store", args), "database migration"),
        "search": lambda i: call(client, "search", {"query": "release checks"}),
        "search_new": lambda i: call(client, "search", {"query": fresh[i]}),
        "recall": lambda i: call(client, "recall", {"query": "session recovery"}),
        "fact_set": lambda i: call(client, "fact_set", dict(SLOT, value=f"trace {i}")),
        "fact_get": lambda i: call(client, "fact_get", SLOT),
        "hook": hook,
        "hook_project": lambda i: hook(i, "fixture-project"),
    }


def run(container):
    psql(container, "CREATE EXTENSION IF NOT EXISTS pg_stat_statements;")
    result = {"calls": CALLS}
    with session() as client:
        time.sleep(SETTLE)
        for name, operation in operations(client).items():
            psql(container, RESET)
            for i in range(CALLS):
                operation(i)
            time.sleep(SETTLE)
            result[name] = {"tables": json.loads(psql(container, TABLES)),
                            "statements": json.loads(psql(container, STATEMENTS))}
    return result
