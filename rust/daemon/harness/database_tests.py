"""The daemon's and client's database tests that a bank of their own feeds.

Each test here is ``#[ignore]``: an ordinary Cargo run reports it as ignored,
and one asked for without its bank, a table or a right panics naming what is
missing. ``startup_ci.py`` part 2 runs them on Linux from the executables the
Fixtures job built, and a group passes only when exactly the tests it names
ran and passed.

The tests of one group share a bank and run one after another: they take the
same writer lease and change the same passkeys, so in parallel processes 19
of 38 failed (23 December 2026, #2504).
"""
from __future__ import annotations

from contextlib import contextmanager
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]

# The bank the daemon creates at today's schema; PL_W1A_TEST_DSN names it.
BANK_TESTS = (
    "console_sessions::tests::db_a_code_stores_only_its_hash_redeems_once_and_only_at_its_origin",
    "console_sessions::tests::db_a_principal_revocation_commits_with_its_sessions",
    "console_sessions::tests::db_listing_revoking_loading_and_last_use",
    "console_sessions::tests::db_old_codes_and_dead_sessions_are_pruned_after_a_day",
    "console_sessions::tests::db_principal_revoke_and_redeem_revoke_sessions_in_their_transaction",
    "console_sessions::tests::db_revoking_or_re_pairing_a_principal_ends_its_sessions",
    "console_sessions::tests::db_the_refresher_loads_sessions_and_writes_their_use",
    "console_sessions::tests::db_two_redemptions_of_one_code_make_one_session",
    "principal_activity::tests::db_write_batch_upserts_and_prunes",
    "principals::tests::db_refresh_reads_rows_and_keeps_view_on_failure",
    "principals::tests::db_refresher_writes_activity_when_due",
    "principals::tests::db_shadow_refresher_connections_are_read_only",
    "routes::signin::tests::db_a_redemption_the_client_abandons_still_signs_in",
    "routes::signin::tests::db_a_revocation_the_client_abandons_still_signs_out",
    "routes::signin::tests::db_each_loopback_alias_redeems_and_only_hashes_are_stored",
    "routes::signin::tests::db_link_sign_in_list_and_revoke",
    "routes::signin_passkey_tests::db_a_challenge_the_browser_abandons_is_still_refunded",
    "routes::signin_passkey_tests::db_a_key_with_no_sign_in_principal_names_the_recovery",
    "routes::signin_passkey_tests::db_a_passkey_sign_in_the_browser_abandons_still_signs_in_and_refunds",
    "routes::signin_passkey_tests::db_a_passkey_signs_the_browser_in_and_a_revoked_key_signs_it_out",
    "routes::signin_passkey_tests::db_a_rebind_the_browser_abandons_still_signs_the_old_browsers_out",
    "routes::signin_passkey_tests::db_a_revoke_the_browser_abandons_still_signs_the_keys_browsers_out",
    "routes::signin_passkey_tests::db_only_the_principal_a_bind_was_issued_for_can_complete_it",
    "routes::signin::tests::paired::db_a_code_pairs_the_machine_that_redeems_it_and_no_other",
    "routes::signin::tests::paired::db_a_dead_code_pairs_nothing_and_the_answer_does_not_say_why",
    "routes::signin::tests::paired::db_a_machine_paired_anew_or_revoked_takes_its_browsers_with_it",
    "routes::signin::tests::paired::db_a_paired_machine_signs_a_browser_in_as_itself",
    "routes::signin::tests::paired::"
    "db_a_paired_machines_dead_link_signs_nobody_in_and_the_answer_does_not_say_why",
    "routes::signin::tests::paired::db_two_machines_racing_for_one_code_pair_one",
    "routes::signin_passkey_tests::challenges::db_a_challenge_is_for_one_browser_once_in_time_and_at_one_address",
    "routes::signin_passkey_tests::challenges::db_a_passkey_signs_nobody_in_as_a_revoked_machine",
    "routes::signin_passkey_tests::challenges::db_the_browser_gets_the_hash_of_the_payload_to_sign",
    "storage::tests::db_bank_id_retry_gate_and_cache",
    "storage::tests::db_dead_writer_session_reconnects_without_a_handover",
    "storage::tests::db_dimension_mismatch_is_refused",
    "storage::tests::db_live_writer_session_is_kept",
    "storage::tests::db_non_number_epoch_restarts_at_one",
    "storage::tests::db_reconnect_after_another_writer_flags_the_handover",
    "storage::tests::db_reconnect_failing_after_the_lease_is_retried_once",
    "storage::tests::db_reconnect_refused_while_another_writer_holds_the_lease",
    "storage::tests::db_reconnect_refuses_a_bank_restamped_while_disconnected",
    "storage::tests::db_second_writer_is_refused_and_epoch_counts",
    "storage::tests::db_unreachable_reconnect_is_tolerated_and_retried_after_its_window",
)
# The client's own tests on that same bank (its library test executable).
CLIENT_TESTS = (
    "cli::pairing::invite_db::tests::db_re_inviting_a_revoked_name_ends_its_console_sessions",
    "cli::pairing::invite_db::tests::db_revoking_a_principal_ends_its_console_sessions",
)
# These create a database role, so they get a login that may, on a server of
# its own (``role_bank``).
ROLE_TESTS = (
    "storage::tests::db_shadow_never_takes_the_lease_even_after_reconnect",
    "storage::tests::db_temporary_role_is_removed_after_panic",
)
# PL_W1A_EMPTY_DSN: a database without tables.
EMPTY_TESTS = ("principals::tests::db_missing_tables_read_as_empty",)
# PL_W2D_GUARD_DSN: a bank named pl_cf_w2d_*.
TRACE_TESTS = (
    "read::cortex_search::tests::batched_traces_match_the_per_slot_read",
    "read::cortex_search::tests::served_facts_recovers_abandoned_writer_transaction",
)
# Run by writer_session_cases.py, which plays the second writer.
WRITER_TESTS = ("service::tests::db_writer_session_phases",)
DAEMON_TESTS = (*BANK_TESTS, *ROLE_TESTS, *EMPTY_TESTS, *TRACE_TESTS, *WRITER_TESTS)

# Opens a bank once, which creates its tables.
CREATE_BANK = "storage::tests::db_open_once_for_state_compare"
# The client's library test executable, beside the daemon's.
CLIENT_TEST_BIN = "pseudolife-stdio-lib-test"
# The longest group took 47 s on a Linux dev box (23 December 2026), most of
# it retry windows the tests wait out; a hang ends well inside the part-2
# step's 26 minutes.
GROUP_TIMEOUT_S = 300
WRITER_TIMEOUT_S = 330


def run_tests(binary: Path, tests: tuple[str, ...], env: dict, variable: str, dsn: str) -> dict:
    """Run exactly ``tests`` one after another; accepted only when each ran
    and passed and nothing else did."""
    child = {key: value for key, value in env.items() if key != "PSEUDOLIFE_DAEMON_MUTANT"}
    child[variable] = dsn
    command = [str(binary), "--include-ignored", "--exact", *tests, "--test-threads=1"]
    try:
        run = subprocess.run(command, cwd=REPO, env=child, capture_output=True, text=True,
                             encoding="utf-8", errors="replace", timeout=GROUP_TIMEOUT_S)
        code, out, err = run.returncode, run.stdout, run.stderr
    except subprocess.TimeoutExpired as expired:
        code = None
        out, err = (stream.decode("utf-8", "replace") if isinstance(stream, bytes) else stream or ""
                    for stream in (expired.stdout, expired.stderr))
        err += f"\ntimed out after {GROUP_TIMEOUT_S} s\n"
    passed = re.findall(r"^test (\S+) \.\.\. ok$", out, re.M)
    summary = re.search(r"^test result: ok\. (\d+) passed; 0 failed;", out, re.M)
    accepted = (code == 0 and sorted(passed) == sorted(tests)
                and summary is not None and int(summary[1]) == len(tests))
    if not accepted:
        print(f"{variable}: expected these {len(tests)} tests to pass, {len(passed)} did", file=sys.stderr)
        print(out.replace(dsn, "<bank>"), end="")
        print(err.replace(dsn, "<bank>"), end="", file=sys.stderr)
    return {"exit_code": code, "passed": len(passed), "accepted": accepted}


@contextmanager
def bank(pg, slice_id: str):
    """A fresh disposable database of ``slice_id``, dropped afterwards."""
    space = pg.Slice(slice_id)
    name = space.name(f"{space.PREFIX}{time.time_ns()}")
    dsn = space.create(name)
    try:
        yield dsn
    finally:
        space.drop(name)


@contextmanager
def role_bank():
    """A fresh database whose owner may create roles and act as them.

    It lives on a throwaway server of its own, so the login every other step
    of the shard uses gains no right."""
    sys.path.insert(0, str(REPO))
    import psycopg
    from psycopg import sql
    from rust.ci import disposable_postgres
    login, name = "pl_role_tests", "pl_cf_w1a_roles"
    # The self-hosted runner clears what an interrupted job left by this
    # prefix, lease_ci.py's own (ops/selfhosted/setup-linux-runner.sh).
    server = disposable_postgres.start(Path.home(), "pl-cli-lease-postgres-roles-")
    try:
        password = secrets.token_hex(16)
        with psycopg.connect(server.url("postgres"), autocommit=True) as conn:
            conn.execute(sql.SQL("CREATE ROLE {} LOGIN CREATEROLE PASSWORD {}").format(
                sql.Identifier(login), sql.Literal(disposable_postgres.scram_verifier(password))))
            # Without it PostgreSQL 16 and later let a role's creator manage
            # the role but not act as it.
            conn.execute(sql.SQL("ALTER ROLE {} SET createrole_self_grant = 'set'").format(sql.Identifier(login)))
            conn.execute(sql.SQL("CREATE DATABASE {} OWNER {}").format(sql.Identifier(name), sql.Identifier(login)))
        with psycopg.connect(server.url(name), autocommit=True) as conn:
            conn.execute("CREATE EXTENSION vector")
        yield f"postgresql://{login}:{password}@{server.host}:{server.port}/{name}"
    finally:
        if not server.stop():
            print(f"the disposable PostgreSQL in {server.data_dir} is still running", file=sys.stderr)


def writer_session(binary: Path, env: dict) -> dict:
    with tempfile.TemporaryDirectory(prefix="pl-writer-tests-") as scratch:
        command = [sys.executable, str(HERE / "writer_session_cases.py"), "--rust-test-bin", str(binary),
                   "--out", str(Path(scratch) / "writer.json")]
        code = subprocess.run(command, cwd=REPO, env=dict(env, PL_HARNESS_SLICE="pgs"),
                              timeout=WRITER_TIMEOUT_S).returncode
        if code:
            print((Path(scratch) / "writer.json").read_text(encoding="utf-8")[-4000:], file=sys.stderr)
    return {"exit_code": code, "accepted": code == 0}


def run_all(binary: Path, client: Path, env: dict, pg) -> dict[str, dict]:
    """Every group, whatever the others did; a group that cannot be set up
    fails under its own name."""
    if os.name != "nt" and client.is_file():
        client.chmod(client.stat().st_mode | 0o100)  # an artifact download drops it

    def shared_bank():
        with bank(pg, "w1a") as dsn:
            created = run_tests(binary, (CREATE_BANK,), env, "PL_W1A_OPEN_DSN", dsn)
            return {"bank_created": created,
                    "bank_tests": run_tests(binary, BANK_TESTS, env, "PL_W1A_TEST_DSN", dsn),
                    "client_tests": run_tests(client, CLIENT_TESTS, env, "PL_W1A_TEST_DSN", dsn)}

    def role_tests():
        with role_bank() as dsn:
            return {"role_tests": run_tests(binary, ROLE_TESTS, env, "PL_W1A_TEST_DSN", dsn)}

    def empty_tests():
        with bank(pg, "w1a") as dsn:
            return {"empty_tests": run_tests(binary, EMPTY_TESTS, env, "PL_W1A_EMPTY_DSN", dsn)}

    def trace_tests():
        with bank(pg, "w2d") as dsn:
            return {"trace_tests": run_tests(binary, TRACE_TESTS, env, "PL_W2D_GUARD_DSN", dsn)}

    def writer_tests():
        return {"writer_tests": writer_session(binary, env)}

    result: dict[str, dict] = {}
    for group in (shared_bank, role_tests, empty_tests, trace_tests, writer_tests):
        try:
            result.update(group())
        except Exception as error:  # noqa: BLE001 - reported, and the run fails
            print(f"{group.__name__} could not run: {type(error).__name__}: {error}", file=sys.stderr)
            result[group.__name__] = {"error": type(error).__name__, "accepted": False}
    refused = [name for name, value in result.items() if not value["accepted"]]
    print(f"database tests: FAIL ({', '.join(refused)})" if refused else "database tests: all ran and passed",
          flush=True)
    return result
