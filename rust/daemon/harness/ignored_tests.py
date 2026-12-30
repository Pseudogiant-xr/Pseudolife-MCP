"""Every ignored Rust test is run by a script of CI's, or listed here with why not.

A database test is ``#[ignore]``, so that an ordinary run reports it as
ignored instead of passed. One that no script names would then never run and
nobody would see it (#2504, #2557). The Rust job therefore lists the ignored
tests of every test program of each build it tests, on Linux and Windows, as
the programs report them (``test_quiet_tests.py``), and ``database_tests.py``
does the same for the two programs it runs, whose build differs again.

A test counts as run only by the constants the scripts themselves pass to the
test program, so a name here cannot outlive its run.
"""
from __future__ import annotations

from pathlib import Path
import re
import subprocess

# Test programs by the name `cargo nextest list` gives them.
DAEMON = "pseudolife-daemon::bin/pseudolife-daemon"
CLIENT = "pseudolife-stdio"

CHILD = "another test starts it as a child"
WINDOWS_VM = "ignored on Windows only: by hand on the Windows dev VM"
KNOWN = {
    DAEMON: {
        CHILD: ("config_io::live_table_tests::the_daemon_of_one_key_case",),
        "by hand: a golden, a timing or a comparison with captured data": (
            "dream::run::stall_tests::dump_the_golden_answers",
            "graph_insight::tests::graph_insight_bank_scale_timing",
            "read::rerank::tests::rerank_dump",
            "slots::tests::full_docs_corpus",
        ),
        "by hand: pg_tls.py compares it with libpq on a PostgreSQL container it starts": (
            "storage::tls_tests::disposable_postgres_tls_matrix",
        ),
    },
    CLIENT: {
        CHILD: (
            "cli::expose::tailscale::tests::wedge_helper",
            "cli::maintainer::setup::system::tests::timeout_output_fixture",
            "cli::migrate_flat::tests::planner_environment_child",
            "cli::migrate_flat::tests::planner_exit_child",
            "cli::update::clients::tests::client_helper_child",
            "cli::update::clients::tests::client_primary_child",
            "cli::update::clients::tests::client_runner_child",
            "cli::update::clients::tests::native_client_suspend_driver",
            "cli::update::clients::tests::ssh_configuration_child",
            "cli::update::tests::native_update_proxy_child",
            "cli::update::tests::native_update_suspend_command",
            "cli::update::tests::native_update_suspend_driver",
            "cli::update::tests::native_update_timeout_child",
            "cli::update::unattended::schedule::tests::scheduler_environment_probe",
            "cli::update::unattended::tests::daemon_proxy_child",
            "extractor_shim::autostart::tests::registration_environment_probe",
            "windows_powershell::tests::interpreter_path_probe",
        ),
        "ci.yml runs it by name": ("cli::update::tests::update_prompt_background_resume",),
        "by hand: it needs a real Codex CLI, Docker host, schedule or network": (
            "cli::migrate_flat::docker_tests::a_stalled_sink_does_not_hold_up_the_timeout",
            "cli::migrate_flat::docker_tests::the_runner_hands_over_stderr_before_the_child_exits",
            "cli::update::clients::tests::a_real_codex_reapproves_the_hooks_a_release_update_moved",
            "cli::update::postgres::tests::"
            "a_real_container_moves_to_the_release_definition_and_a_failed_one_is_restored",
            "cli::update::postgres::tests::a_real_host_moves_once_per_release_and_never_across_collation_libraries",
            "cli::update::tests::github_discovery_handles_network_failures_and_redirects_over_loopback",
            "cli::update::unattended::schedule::reschedule::real_tests::"
            "a_real_schedule_reads_back_and_is_re_created_against_a_new_url",
            "setup::codex::marketplace::tests::a_real_codex_pins_its_marketplace_to_the_release",
        ),
        WINDOWS_VM: (
            "board::host::tests::a_binding_is_written_privately_and_rewritten_only_when_it_changes",
            "cli::connect::user_env::registry_tests::"
            "the_registry_backend_writes_reads_back_and_broadcasts_a_user_value",
            "cli::update::unattended::schedule::reschedule::real_tests::"
            "a_real_task_reads_back_with_every_letter_and_its_start_date",
        ),
    },
    f"{CLIENT}::board_host": {WINDOWS_VM: ("an_admitted_route_is_bound_under_the_bank",)},
    f"{CLIENT}::board_t3_agreement": {WINDOWS_VM: (
        "an_offer_writes_the_binding_and_confirms_with_an_immediate_heartbeat",
        "a_resumed_process_confirms_its_saved_binding_in_its_first_attach",
        "a_binding_for_another_route_is_not_confirmed",
    )},
    f"{CLIENT}::board_t3_exec": {"by hand: it needs a running T3 Code": (
        "live_probe_the_installed_cli_sends_the_notice_to_the_named_thread",
    )},
    f"{CLIENT}::setup_codex": {"by hand: it needs an installed Codex CLI": (
        "installed_codex_round_trip_preserves_foreign_configuration",
    )},
}


def run_in_ci(program: str, test: str) -> bool:
    """Whether a script that CI runs asks ``program`` for ``test``."""
    import clock_retry_cases
    import database_tests
    import schema_cases
    import startup_cases
    import startup_ci
    from board import boundary
    if program == CLIENT:
        return test in database_tests.CLIENT_TESTS or test in database_tests.CLIENT_COMMANDS
    if program != DAEMON:
        return False
    board = [boundary.SELECTIONS[name] for name in boundary.CI]
    return (test in {*database_tests.DAEMON_TESTS, *startup_ci.BANK_IDENTITY_CHECKS, startup_ci.WRITER_GUARD_TEST,
                     startup_ci.HYDRATION_TEST, startup_cases.RUST_TEST, clock_retry_cases.RUST_TEST,
                     schema_cases.RUST_TEST, schema_cases.EXECUTOR_TEST,
                     *(each.test for each in board if each.exact)}
            or test.startswith((*startup_ci.SHADOW_DB_FILTERS, *(each.test for each in board if not each.exact))))


def unexplained(program: str, ignored: list[str]) -> list[str]:
    """The ignored tests of ``program`` that nothing runs and KNOWN does not explain."""
    known = {test for tests in KNOWN.get(program, {}).values() for test in tests}
    return [f"{program} {test}" for test in ignored if test not in known and not run_in_ci(program, test)]


def refusal(left: list[str]) -> str:
    return ("ignored, and nothing in CI runs it: " + ", ".join(left) + ". Name a database test in a selection "
            "(database_tests.py, startup_ci.py BANK_IDENTITY_CHECKS or board/boundary.py), or list the test with "
            "its reason in KNOWN (rust/daemon/harness/ignored_tests.py)")


def ignored_in(binary: Path) -> list[str]:
    """The ignored tests a test executable says it has."""
    run = subprocess.run([str(binary), "--list", "--ignored"], capture_output=True, text=True, encoding="utf-8",
                         timeout=60)
    names = re.findall(r"^(\S+): test$", run.stdout, re.M)
    if run.returncode or not names:
        raise ValueError(f"{binary.name} listed no ignored tests (exit {run.returncode})")
    return names
