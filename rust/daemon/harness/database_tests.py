"""The daemon's and client's database tests that a bank of their own feeds.

Each test here is ``#[ignore]``: an ordinary Cargo run reports it as ignored,
and one asked for without its bank, a table or a right panics naming what is
missing. CI runs them on Linux in a step of their own ("Daemon and client
database tests", ``test_database_tests_ci.py``) from the executables the
Fixtures job built, and a group passes only when exactly the tests it names
ran and passed. By hand, with the test login's environment set:

  cargo build --locked --release --manifest-path rust/Cargo.toml --bin pseudolife-stdio
  python rust/daemon/harness/schema_ci.py --build-only --test-bin-out daemon.txt
  python rust/daemon/harness/schema_ci.py --build-only --client --test-bin-out client.txt
  python rust/daemon/harness/database_tests.py --rust-test-bin "$(cat daemon.txt)" \
      --client-test-bin "$(cat client.txt)" --out database-tests.json

The command tests each need a fresh target. Other groups share a bank within
the group and run serially. They take the same writer lease and change the
same passkeys, so in parallel processes 19 of 38 failed (23 December 2026, #2504).
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import time

import ignored_tests
import schema_cases
import writer_session_cases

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
    "cli::pairing::invite_db::tests::db_the_list_shows_a_listed_machine_as_someone_elses",
)
# Each command test starts from its own bank. One needs no schema at all.
BLANK_IMPORT = "cli::command_tests::transfer::busy_blank_target_stays_blank"
CLIENT_COMMANDS = (
    BLANK_IMPORT,
    "cli::command_tests::passkey_changes_end_only_the_affected_sign_ins",
    "cli::command_tests::suite_reservations_count_in_both_folders",
    "cli::command_tests::pairing::invites_work_without_config_or_an_address",
    "cli::command_tests::pairing::changing_ownership_keeps_a_paired_machine",
    "cli::command_tests::pairing::reinvitation_preserves_ownership_by_default",
    "cli::command_tests::pairing::pairing_checks_the_trust_store_only_for_https",
    "cli::command_tests::recovery::recovery_keeps_mail_and_audits_each_change",
    "cli::command_tests::recovery::recovery_works_before_the_audit_log",
    "cli::command_tests::recovery::rebind_needs_a_revoked_mailbox_and_its_admitted_owner",
    "cli::command_tests::recovery::a_changed_reservation_rolls_back_the_rebind",
    "cli::command_tests::transfer::import_distinguishes_local_and_portable_state",
    "cli::command_tests::transfer::the_exported_flag_replaces_the_targets",
    "cli::command_tests::transfer::numeric_values_survive_different_column_sets",
    "cli::command_tests::transfer::missing_invalidations_are_rebuilt",
    "cli::command_tests::transfer::empty_invalidations_stay_empty",
    "cli::command_tests::transfer::legacy_notes_keep_the_supplied_invalidations",
    "cli::command_tests::transfer::busy_target_stays_unchanged",
    "cli::command_tests::transfer::lost_commit_answer_calls_for_inspection",
    "cli::command_tests::transfer::export_creates_and_replaces_complete_archives",
    "cli::command_tests::transfer::output_failure_does_not_undo_a_transfer",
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
WRITER_TESTS = (writer_session_cases.RUST_TEST,)
DAEMON_TESTS = (*BANK_TESTS, *ROLE_TESTS, *EMPTY_TESTS, *TRACE_TESTS, *WRITER_TESTS)

# Opens a bank once, which creates its tables.
CREATE_BANK = schema_cases.RUST_TEST
# The longest group took 47 s on a Linux dev box (23 December 2026), most of
# it retry windows the tests wait out. A group that hangs ends early enough
# for the others to run inside the step's 10 minutes; writer_session_cases.py
# ends its own test after 300 s.
GROUP_TIMEOUT_S = 150
WRITER_TIMEOUT_S = 330


def make_runnable(binary: Path) -> None:
    """Restore the right to run ``binary``, which an artifact download drops.
    One that may be run already is left alone: it can belong to another user."""
    if not os.access(binary, os.X_OK):
        binary.chmod(binary.stat().st_mode | 0o100)


def run_tests(binary: Path, tests: tuple[str, ...], env: dict, variable: str, dsn: str) -> dict:
    """Run exactly ``tests`` one after another; accepted only when each ran
    and passed and nothing else did."""
    child = {key: value for key, value in env.items() if key != "PSEUDOLIFE_DAEMON_MUTANT"}
    child[variable] = dsn
    command = [str(binary), "--include-ignored", "--exact", *tests, "--test-threads=1"]
    try:
        make_runnable(binary)
        run = subprocess.run(command, cwd=REPO, env=child, capture_output=True, text=True,
                             encoding="utf-8", errors="replace", timeout=GROUP_TIMEOUT_S)
        code, out, err = run.returncode, run.stdout, run.stderr
    except OSError as error:  # missing, or not ours to run: this group's failure only
        code, out, err = None, "", f"{binary.name} cannot be run ({type(error).__name__}: {error.strerror})\n"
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


def without_a_database(program: str, binary: Path, env: dict) -> dict:
    """With no database named, every test a script runs must fail, for that reason.

    One that passes would pass in CI as well on the day its script stops
    naming a database, or names it wrong. So might one that fails for want of
    something else, which its script still supplies on that day. The names are
    the executable's own, so a test that is ignored and run by nothing is
    refused here too."""
    make_runnable(binary)
    ignored = ignored_tests.ignored_in(binary)
    tests = [test for test in ignored if ignored_tests.run_in_ci(program, test)]
    left = ignored_tests.unexplained(program, ignored)
    # Nor may a test reach one through the login its script creates banks with.
    # A RUST_TEST_ setting of the caller's shell can print a test's last words
    # elsewhere than read below (RUST_TEST_NOCAPTURE).
    child = {key: value for key, value in env.items() if not key.startswith(("PL_", "PSEUDOLIFE_", "RUST_TEST_"))}
    run = subprocess.run([str(binary), "--ignored", "--exact", *tests], cwd=REPO, env=child, capture_output=True,
                         text=True, encoding="utf-8", errors="replace", timeout=GROUP_TIMEOUT_S)
    failed = re.search(r"^test result: FAILED\. 0 passed; (\d+) failed;", run.stdout, re.M)
    passed = re.findall(r"^test (\S+) \.\.\. ok$", run.stdout, re.M)
    said = dict(re.findall(r"^---- (\S+) stdout ----$(.*?)(?=^---- |^failures:$|\Z)", run.stdout, re.M | re.S))
    other = [test for test in tests if test not in passed and "names no test database" not in said.get(test, "")]
    accepted = not left and not other and failed is not None and int(failed[1]) == len(tests)
    if left:
        print(ignored_tests.refusal(left), file=sys.stderr)
    for test in passed:
        print(f"{test} passed without a database: take it from bank_for_tests, which panics when none is named",
              file=sys.stderr)
    for test in other:
        print(f"{test} failed for another reason than its missing database: take the database first, so that "
              "this run can tell", file=sys.stderr)
    if not accepted:
        print(run.stdout[-2000:], run.stderr[-2000:], sep="\n", file=sys.stderr)
    return {"exit_code": run.returncode, "failed": int(failed[1]) if failed else None, "accepted": accepted}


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
    from psycopg import sql
    from rust.ci import disposable_postgres
    login, name = "pl_role_tests", "pl_cf_w1a_roles"
    # The self-hosted runner clears what an interrupted job left by this
    # prefix, lease_ci.py's own (ops/selfhosted/setup-linux-runner.sh).
    server = disposable_postgres.start(Path.home(), "pl-cli-lease-postgres-roles-")
    try:
        password = secrets.token_hex(16)
        with server.connect() as conn:
            conn.execute(sql.SQL("CREATE ROLE {} LOGIN CREATEROLE PASSWORD {}").format(
                sql.Identifier(login), sql.Literal(disposable_postgres.scram_verifier(password))))
            # Without it PostgreSQL 16 and later let a role's creator manage
            # the role but not act as it.
            conn.execute(sql.SQL("ALTER ROLE {} SET createrole_self_grant = 'set'").format(sql.Identifier(login)))
            conn.execute(sql.SQL("CREATE DATABASE {} OWNER {}").format(sql.Identifier(name), sql.Identifier(login)))
        with server.connect(name) as conn:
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


def run_all(binary: Path, client: Path, env: dict, pg, output: Path) -> dict[str, dict]:
    """Every group, whatever the others did; a group that cannot be set up
    fails under its own name. ``output`` is written after each group, so a
    run that is cut off still says which ones finished."""
    def daemon_without_a_database():
        return {"daemon_without_a_database": without_a_database(ignored_tests.DAEMON, binary, env)}

    def client_without_a_database():
        return {"client_without_a_database": without_a_database(ignored_tests.CLIENT, client, env)}

    def shared_bank():
        with bank(pg, "w1a") as dsn:
            created = run_tests(binary, (CREATE_BANK,), env, "PL_W1A_OPEN_DSN", dsn)
            return {"bank_created": created,
                    "bank_tests": run_tests(binary, BANK_TESTS, env, "PL_W1A_TEST_DSN", dsn),
                    "client_tests": run_tests(client, CLIENT_TESTS, env, "PL_W1A_TEST_DSN", dsn)}

    def client_commands():
        # The parity job already downloads the client. By hand, point
        # PL_CLIENT_UNDER_TEST at the matching build if it lives elsewhere.
        command = env.get("PL_CLIENT_UNDER_TEST", REPO / "rust/target/release/pseudolife-stdio")
        child = dict(env, PL_CLIENT_UNDER_TEST=str(Path(command).resolve()))
        checks = {}
        for test in CLIENT_COMMANDS:
            with bank(pg, "w1a") as dsn:
                variable = "PL_W1A_EMPTY_DSN"
                if test != BLANK_IMPORT:
                    checks[test + ":setup"] = run_tests(binary, (CREATE_BANK,), env, "PL_W1A_OPEN_DSN", dsn)
                    variable = "PL_W1A_TEST_DSN"
                checks[test] = run_tests(client, (test,), child, variable, dsn)
        return {"client_commands": {"accepted": all(r["accepted"] for r in checks.values()), "cases": checks}}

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
    for group in (daemon_without_a_database, client_without_a_database, shared_bank, client_commands,
                  role_tests, empty_tests,
                  trace_tests, writer_tests):
        try:
            result.update(group())
        except Exception as error:  # noqa: BLE001 - reported, and the run fails
            print(f"{group.__name__} could not run: {type(error).__name__}: {error}", file=sys.stderr)
            result[group.__name__] = {"error": type(error).__name__, "accepted": False}
        output.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
        print(f"database tests: {group.__name__} done", flush=True)
    refused = [name for name, value in result.items() if not value["accepted"]]
    print(f"database tests: FAIL ({', '.join(refused)})" if refused else "database tests: all ran and passed",
          flush=True)
    return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0], allow_abbrev=False)
    parser.add_argument("--rust-test-bin", type=Path, required=True, help="the daemon's test executable")
    parser.add_argument("--client-test-bin", type=Path, required=True, help="the client's library test executable")
    parser.add_argument("--out", type=Path, required=True, help="result JSON path")
    args = parser.parse_args(argv)
    import pgdisposable
    env = dict(os.environ, CUDA_VISIBLE_DEVICES="-1", HF_HUB_OFFLINE="1", TRANSFORMERS_OFFLINE="1")
    result = run_all(args.rust_test_bin.resolve(), args.client_test_bin.resolve(), env, pgdisposable,
                     args.out.resolve())
    return int(not all(value["accepted"] for value in result.values()))


if __name__ == "__main__":
    raise SystemExit(main())
