"""No transfer-test reset may reap, migrate or truncate a production bank.

The reset site in tests/test_transfer_cli.py (``_bank``) refuses through the
frozen package's guard (``pseudolife_memory.storage.schema``). These tests
drive it as tests/test_disposable_database_guard.py drives the suite's own
reset site, against the same STUB connection, which records what it was sent
and never reaches a server. They import the package, so they retire with it;
the suite's own site and the package-free guard stay pinned in
tests/test_disposable_database_guard.py. The frozen Python evals' reset sites
and DSN guards these tests also drove were deleted with those evals.
"""
from __future__ import annotations

import psycopg
import pytest
from psycopg.conninfo import conninfo_to_dict

from pseudolife_memory.storage import schema
from tests.test_disposable_database_guard import (
    _DESTRUCTIVE,
    _IMPLICIT_DAEMON_DSNS,
    _PROBE,
    _STUB_URL,
    _StubConn,
)

from tests import test_transfer_cli as transfer_tests


@pytest.fixture
def stub_server(monkeypatch):
    """Replace psycopg.connect for the test: an admin DSN (dbname=postgres)
    gets a stub reporting ``postgres``; every other DSN gets a stub
    reporting ``stub_server.target``. ensure_schema is replaced with a
    recorder so the DDL step is observable without a server."""
    log: list[tuple[str, str]] = []
    ddl: list[str] = []

    class _Server:
        target = "pseudolife_memory"
        statements = log
        ensure_schema_calls = ddl

    def _connect(conninfo, *args, **kwargs):
        dbname = conninfo_to_dict(str(conninfo)).get("dbname")
        server_db = "postgres" if dbname == "postgres" else _Server.target
        return _StubConn(server_db, log)

    def _ensure_schema(conn):
        ddl.append(conn.server_db)

    monkeypatch.setattr(psycopg, "connect", _connect)
    monkeypatch.setattr(schema, "ensure_schema", _ensure_schema)
    monkeypatch.setattr(transfer_tests, "ensure_schema", _ensure_schema)
    monkeypatch.delenv("PSEUDOLIFE_MCP_DATABASE_URL", raising=False)
    monkeypatch.delenv(schema.PRODUCTION_DATABASE_ENV, raising=False)
    return _Server


# ── the reset sites that open their own connection ────────────────────────

def _run_transfer_bank():
    with transfer_tests._bank(_STUB_URL):
        pass


# The suite's own pg_conn site is driven by the same tests in
# tests/test_disposable_database_guard.py.
_RESET_SITES = {
    "tests/test_transfer_cli.py::_bank": _run_transfer_bank,
}
# The refusal each site raises: the transfer test uses the package's guard,
# which decides as the package-free one does.
_REFUSALS = {
    "tests/test_transfer_cli.py::_bank": schema.ProductionDatabaseError,
}


@pytest.mark.parametrize("site", sorted(_RESET_SITES))
@pytest.mark.parametrize("server_db", ["pseudolife_memory", "PSEUDOLIFE_MEMORY"])
def test_reset_refuses_the_production_bank_before_touching_it(
        site, server_db, stub_server):
    stub_server.target = server_db
    with pytest.raises(_REFUSALS[site]):
        _RESET_SITES[site]()
    sent_to_bank = [sql for db, sql in stub_server.statements if db == server_db]
    assert sent_to_bank == [_PROBE], (
        f"{site} sent statements to the production bank before (or instead "
        f"of) refusing it: {sent_to_bank}")
    destructive = [sql for _, sql in stub_server.statements
                   if _DESTRUCTIVE.search(sql)]
    assert not destructive, f"{site} ran {destructive} before refusing"
    assert stub_server.ensure_schema_calls == [], (
        f"{site} ran the DDL before refusing")


@pytest.mark.parametrize("site", sorted(_RESET_SITES))
def test_reset_refuses_the_bank_the_daemon_dsn_names(
        site, stub_server, monkeypatch):
    stub_server.target = "renamed_bank"
    monkeypatch.setenv("PSEUDOLIFE_MCP_DATABASE_URL",
                       "host=127.0.0.1 port=5433 dbname=renamed_bank user=u")
    with pytest.raises(_REFUSALS[site]):
        _RESET_SITES[site]()
    assert [sql for db, sql in stub_server.statements
            if db == "renamed_bank"] == [_PROBE]


@pytest.mark.parametrize("site", sorted(_RESET_SITES))
def test_reset_checks_the_server_first_then_proceeds_on_a_disposable_db(
        site, stub_server):
    """The guard is the FIRST statement, ahead of the reap — a check that
    ran after pg_terminate_backend would already have killed the daemon."""
    stub_server.target = "pseudolife_memory_test_4242"
    _RESET_SITES[site]()
    sent = [sql for db, sql in stub_server.statements
            if db == "pseudolife_memory_test_4242"]
    assert sent[0] == _PROBE, sent
    reap = next(i for i, sql in enumerate(sent) if "pg_terminate_backend" in sql)
    truncate = next(i for i, sql in enumerate(sent) if sql.startswith("TRUNCATE"))
    assert 0 < reap < truncate
    assert stub_server.ensure_schema_calls


@pytest.fixture
def clean_env(monkeypatch):
    monkeypatch.delenv("PSEUDOLIFE_MCP_DATABASE_URL", raising=False)
    monkeypatch.delenv(schema.PRODUCTION_DATABASE_ENV, raising=False)


@pytest.mark.parametrize("site", sorted(_RESET_SITES))
def test_a_test_pointing_the_daemon_dsn_at_its_own_db_can_still_reset(
        site, stub_server, monkeypatch):
    # What conftest leaves behind when no daemon DSN was exported.
    monkeypatch.setenv(schema.PRODUCTION_DATABASE_ENV, "pseudolife_memory")
    monkeypatch.setenv(
        "PSEUDOLIFE_MCP_DATABASE_URL",
        "postgresql://u:p@127.0.0.1:5433/pseudolife_memory_test_4242")
    stub_server.target = "pseudolife_memory_test_4242"
    _RESET_SITES[site]()
    sent = [sql for db, sql in stub_server.statements
            if db == "pseudolife_memory_test_4242"]
    assert sent[0] == _PROBE
    assert any(sql.startswith("TRUNCATE") for sql in sent)


def test_a_dsn_naming_no_database_falls_back_to_pgdatabase_like_libpq(
        clean_env, monkeypatch):
    monkeypatch.setenv("PGDATABASE", "pseudolife_memory")
    monkeypatch.delenv("PGSERVICE", raising=False)
    assert schema.dsn_database_name("host=h port=5433") == "pseudolife_memory"
    assert schema.dsn_database_name(
        "host=h dbname=replay_copy") == "replay_copy"


@pytest.mark.parametrize("site", sorted(_RESET_SITES))
@pytest.mark.parametrize("dsn", _IMPLICIT_DAEMON_DSNS)
def test_reset_refuses_before_touching_a_bank_the_daemon_dsn_names_implicitly(
        site, dsn, stub_server, monkeypatch):
    monkeypatch.delenv("PGDATABASE", raising=False)
    monkeypatch.delenv("PGSERVICE", raising=False)
    monkeypatch.setenv("PSEUDOLIFE_MCP_DATABASE_URL", dsn)
    stub_server.target = "live_bank"
    with pytest.raises(_REFUSALS[site]):
        _RESET_SITES[site]()
    sent_to_bank = [sql for db, sql in stub_server.statements
                    if db == "live_bank"]
    assert sent_to_bank in ([], [_PROBE]), sent_to_bank
    assert not [sql for _, sql in stub_server.statements
                if _DESTRUCTIVE.search(sql)]
    assert stub_server.ensure_schema_calls == []


# Two spellings each of the hardened guards' regex missed: a ?dbname= query
# parameter (libpq lets it override the path) and a percent-encoded name.
