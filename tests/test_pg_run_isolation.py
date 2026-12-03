"""Per-run test-database isolation (no PG server needed).

The ``pg_conn`` fixture reaps every other backend on the test database
before truncating — correct within one run, lethal across runs: two
concurrent ``pytest tests/`` invocations sharing one database terminate
each other's live connections (AdminShutdown, a different victim set
every run). The contract pinned here is that each pytest process gets
its own private database, so the reaper can only ever hit this run's
leaked backends. An explicit ``PSEUDOLIFE_TEST_DATABASE_URL`` keeps its
connection settings and database name (CI's isolated service container uses a
fixed name).
"""

from __future__ import annotations

import os

from tests import pg_defaults, pg_fixtures


def test_default_test_db_is_private_to_this_run(monkeypatch):
    monkeypatch.delenv("PSEUDOLIFE_TEST_DATABASE_URL", raising=False)
    url = pg_fixtures.resolve_test_db_url()
    db = url.rsplit("/", 1)[1]
    assert db == f"pseudolife_memory_test_{pg_defaults.run_suffix()}"


# ── Process namespaces: Windows and WSL share one dev server ────────────────
# A run names its database after its pid, and a later run drops the ones
# whose pid is gone. A WSL pid is invisible to Windows (and the reverse), so
# on 2026-10-02 a Windows pytest session dropped a running WSL suite's
# database mid-run (78 setup errors). A run inside WSL tags its names, and
# each run prunes only its own namespace's.

def test_a_run_inside_wsl_tags_its_database_names():
    assert pg_defaults.run_suffix(123, namespace="") == "123"
    assert pg_defaults.run_suffix(123, namespace="wsl") == "wsl123"
    assert pg_defaults.own_run_pid("123", namespace="") == 123
    assert pg_defaults.own_run_pid("wsl123", namespace="wsl") == 123
    # Never another namespace's, and never a name that is not a run's.
    assert pg_defaults.own_run_pid("wsl123", namespace="") is None
    assert pg_defaults.own_run_pid("123", namespace="wsl") is None
    for other in ("gw0", "proof", "", "wsl", "wslx1"):
        assert pg_defaults.own_run_pid(other, namespace="") is None
        assert pg_defaults.own_run_pid(other, namespace="wsl") is None


def test_a_private_bank_keeps_the_runs_suffix_last_so_pruning_finds_it():
    from tests.helpers import private_bank_name

    assert private_bank_name("pseudolife_memory_test_123", "shim") == \
        "pseudolife_memory_test_shim_123"
    assert private_bank_name("pseudolife_memory_test_wsl123", "shim") == \
        "pseudolife_memory_test_shim_wsl123"
    assert private_bank_name("ci_fixed_db", "shim") == "ci_fixed_db_shim"
    suffix = private_bank_name("pseudolife_memory_test_wsl123", "shim").rsplit("_", 1)[1]
    assert pg_defaults.own_run_pid(suffix, namespace="wsl") == 123


class _PruneConn:
    def __init__(self, names):
        self.names, self.dropped = names, []

    def execute(self, sql):
        if sql.startswith("DROP DATABASE"):
            self.dropped.append(sql.split('"')[1])
            return self
        self._rows = [(name,) for name in self.names]
        return self

    def fetchall(self):
        return self._rows


def test_pruning_drops_only_this_namespaces_dead_runs(monkeypatch):
    monkeypatch.setattr(pg_fixtures, "_pid_alive", lambda pid: False)
    names = ["pseudolife_memory_test_111", "pseudolife_memory_test_wsl222",
             "pseudolife_memory_bench_333", "pseudolife_memory_bench_wsl444",
             "pseudolife_memory_test_gw0"]
    native = _PruneConn(names)
    pg_fixtures._prune_dead_run_dbs(native, namespace="")
    assert native.dropped == ["pseudolife_memory_test_111", "pseudolife_memory_bench_333"]
    wsl = _PruneConn(names)
    pg_fixtures._prune_dead_run_dbs(wsl, namespace="wsl")
    assert wsl.dropped == ["pseudolife_memory_test_wsl222", "pseudolife_memory_bench_wsl444"]


def test_wsl_is_detected_without_microsoft_in_the_kernel_release(tmp_path):
    """A custom WSL kernel need not say "microsoft" in its release; the
    distro's environment or its interop binfmt entry still gives it away."""
    custom = "6.6.0-custom"
    nothing = tmp_path / "no-binfmt"
    assert pg_defaults._in_wsl(platform="linux", release="6.6.114.1-microsoft-standard-WSL2",
                               environ={}, binfmt=nothing)
    assert pg_defaults._in_wsl(platform="linux", release=custom,
                               environ={"WSL_DISTRO_NAME": "Ubuntu"}, binfmt=nothing)
    assert pg_defaults._in_wsl(platform="linux", release=custom,
                               environ={"WSL_INTEROP": "/run/WSL/1_interop"}, binfmt=nothing)
    binfmt = tmp_path / "binfmt_misc"
    binfmt.mkdir()
    (binfmt / "WSLInterop-late").write_text("enabled\n")
    assert pg_defaults._in_wsl(platform="linux", release=custom, environ={}, binfmt=binfmt)
    # Plain Linux (the homelab box) and Windows, whatever its environment
    # forwards, are not WSL.
    assert not pg_defaults._in_wsl(platform="linux", release=custom, environ={}, binfmt=nothing)
    assert not pg_defaults._in_wsl(platform="win32", release="11",
                                   environ={"WSL_DISTRO_NAME": "Ubuntu"}, binfmt=binfmt)


def test_env_override_wins_verbatim(monkeypatch):
    monkeypatch.delenv("PYTEST_XDIST_WORKER", raising=False)
    monkeypatch.setenv(
        "PSEUDOLIFE_TEST_DATABASE_URL",
        "postgresql://u:p@10.0.0.5:5432/ci_fixed_db",
    )
    assert pg_fixtures.resolve_test_db_url().endswith("/ci_fixed_db")


def test_env_override_gets_a_worker_suffix_under_xdist(monkeypatch):
    """A verbatim override under xdist would put every worker's reaper on
    ONE database — the exact cross-run crossfire this module exists to
    prevent, moved inside a single CI job. Under a worker, the override's
    database name gets the worker id appended; single-process runs keep
    the verbatim contract above."""
    monkeypatch.setenv("PYTEST_XDIST_WORKER", "gw3")
    monkeypatch.setenv(
        "PSEUDOLIFE_TEST_DATABASE_URL",
        "postgresql://u:p@10.0.0.5:5432/ci_fixed_db",
    )
    assert pg_fixtures.resolve_test_db_url().endswith("/ci_fixed_db_gw3")


def test_bench_autopin_decision_covers_all_three_origins():
    """The bench pin must re-pin in an xdist worker (the inherited value is
    the CONTROLLER's autopin — sharing it puts every worker's reset_bench
    reaper on one database) while leaving a user-set value alone."""
    from tests.conftest import bench_db_autopin

    # Unset: pin this process's name.
    env: dict[str, str] = {}
    assert bench_db_autopin(env) == f"pseudolife_memory_bench_{pg_defaults.run_suffix()}"
    # Inherited from a parent process's autopin (xdist worker): re-pin.
    env = {"PSEUDOLIFE_BENCH_DB": "pseudolife_memory_bench_99999",
           "_PSEUDOLIFE_BENCH_DB_AUTOPIN": "pseudolife_memory_bench_99999"}
    assert bench_db_autopin(env) == f"pseudolife_memory_bench_{pg_defaults.run_suffix()}"
    # Deliberately user-set (no matching autopin sentinel): keep it.
    env = {"PSEUDOLIFE_BENCH_DB": "my_bench"}
    assert bench_db_autopin(env) is None


def test_admin_url_targets_postgres_db(monkeypatch):
    monkeypatch.setenv(
        "PSEUDOLIFE_TEST_DATABASE_URL",
        "postgresql://u:p@10.0.0.5:5432/ci_fixed_db",
    )
    assert pg_fixtures._admin_url().endswith("/postgres")


def test_suite_scrubs_the_extractor_endpoint_from_the_environment():
    """conftest drops the PSEUDOLIFE_DREAM_* endpoint selection at import, so
    a shell with the ops values exported cannot send a dream a test starts to
    a live extractor. Timeout/token budgets are left alone."""
    from tests.conftest import (
        EXTRACTOR_ENDPOINT_ENV, scrub_extractor_endpoint_env,
    )

    env = {name: "x" for name in EXTRACTOR_ENDPOINT_ENV}
    env["PSEUDOLIFE_DREAM_TIMEOUT_SECONDS"] = "30"
    assert sorted(scrub_extractor_endpoint_env(env)) == sorted(EXTRACTOR_ENDPOINT_ENV)
    assert env == {"PSEUDOLIFE_DREAM_TIMEOUT_SECONDS": "30"}
    assert scrub_extractor_endpoint_env(env) == []          # idempotent
    # And the live process really was scrubbed at conftest import.
    assert not any(name in os.environ for name in EXTRACTOR_ENDPOINT_ENV)
