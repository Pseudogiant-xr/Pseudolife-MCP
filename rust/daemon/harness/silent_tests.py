"""No Rust test passes without its database, or stays ignored unnoticed.

42 database tests found no bank, returned and counted as passed for weeks
(#2504). Two rules keep that from coming back:

* **A bank variable is read only where a missing bank panics**
  (``unsafe_names``, over the source, in every pull request). A test that
  takes a bank then fails in an ordinary run, however deep its fixture is,
  unless it is ``#[ignore]``.
* **Every ignored test is in a selection, or in KNOWN with its reason**
  (``unselected``, over the names the test executables list themselves, in
  startup_ci.py part 2 on Linux, so in every batch).

What stays open, by decision (#2504, 23 and 24 December 2026):

* A bank variable not called ``*_DSN`` or ``*DATABASE_URL``, one whose name is
  put together at run time or written as a raw string (``var(r"X_DSN")``), and
  the product's own ``PSEUDOLIFE_MCP_DATABASE_URL``.
* A test that gives up early, or never comes to its read, for want of something
  other than a bank.
* A new test that takes one of the ``OLD`` variables through a fixture that has
  it, or whose read replaces an old one in the same file: ``OLD`` counts reads.
* The other way round, ``.envs([("X_DSN", dsn)])`` is refused although it only
  gives a child its bank: write ``.env("X_DSN", dsn)``.
* The second rule covers the unit tests of the daemon and of the client's
  library, as built on Linux: not those of the client program itself
  (``argv.rs``), integration tests or tests ignored only on Windows. It goes by
  name, so a client test with the full name of a selected daemon test counts as
  selected.
"""
from __future__ import annotations

from pathlib import Path
import re
import subprocess

HERE = Path(__file__).resolve().parent
RUST = HERE.parents[1]

# A comment, a raw string, a string or a character.
LEXEME = re.compile(
    r'//[^\n]*|/\*.*?\*/|\bb?r(?P<hash>#*)".*?"(?P=hash)|b?"(?:[^"\\]|\\.)*"'
    r"|'(?:[^'\\\n]|\\(?:x\w\w|u\{\w+\}|.))'", re.S)
# Not the product's own PSEUDOLIFE_MCP_DATABASE_URL: no test takes a bank from it.
BANK = re.compile(r'"(\w+_DSN|(?!PSEUDOLIFE_MCP_)\w*DATABASE_URL)"')
READ = re.compile(r"\bvar(?:_os)?\(\s*$")
# What stands between a call's brackets, up to four more pairs deep.
INSIDE = r"[^()]*"
for _ in range(4):
    INSIDE = rf"(?:[^()]|\({INSIDE}\))*"
# The read itself panics, at most behind `.ok()` and `.filter(..)`. A panic inside
# another call, as in `.map(|d| open(&d).unwrap())`, never sees a missing bank.
PANICS = re.compile(rf"\s*\)\s*(?:\.ok\(\)\s*|\.filter\({INSIDE}\)\s*)*\.(?:expect\(|unwrap\(\))")
# Given to a child, cleared, or looked for in a text.
MENTION = re.compile(r"(?:\.(?:env|env_remove|contains|expect)|\bremove_var)\(\s*$")

# Reads that go on without a bank, by file and variable, and how many. The
# older tests here return without one; the script named runs them with it and
# checks that they ran. New tests take none of these (database_tests.py).
OLD = {
    ("daemon/src/shadow_tests.rs", "PL_SHADOW_REFRESH_DSN"): 1,  # startup_ci.py
    ("daemon/src/bank.rs", "PL_PGS_WRITER_GUARD_DSN"): 1,  # startup_ci.py
    ("daemon/src/bank.rs", "PL_PGS_MUTATION_DSN"): 1,  # startup_ci.py
    ("daemon/src/startup.rs", "PL_PGS_STARTUP_DSN"): 1,  # startup_cases.py
    ("daemon/src/service.rs", "PL_PGS_CLOCK_RETRY_DSN"): 1,  # clock_retry_cases.py
    ("daemon/src/storage/tests.rs", "PL_W1A_OPEN_DSN"): 2,  # schema_cases.py, test_schema_executor.py
    # Not a test: `doctor --disposable-proof` answers without one.
    ("shim/src/cli/doctor/mod.rs", "PSEUDOLIFE_TEST_DATABASE_URL"): 2,
}

# Ignored unit tests no harness of CI's runs, by reason.
KNOWN = {
    "another test starts it as a child": (
        "cli::expose::tailscale::tests::wedge_helper",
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
        "cli::update::unattended::tests::daemon_proxy_child",
    ),
    "ci.yml runs it by name": ("cli::update::tests::update_prompt_background_resume",),
    "by hand: it needs a real Codex CLI, Docker host, schedule or network": (
        "cli::migrate_flat::docker_tests::a_stalled_sink_does_not_hold_up_the_timeout",
        "cli::migrate_flat::docker_tests::the_runner_hands_over_stderr_before_the_child_exits",
        "cli::update::clients::tests::a_real_codex_reapproves_the_hooks_a_release_update_moved",
        "cli::update::postgres::tests::a_real_container_moves_to_the_release_definition_and_a_failed_one_is_restored",
        "cli::update::postgres::tests::a_real_host_moves_once_per_release_and_never_across_collation_libraries",
        "cli::update::tests::github_discovery_handles_network_failures_and_redirects_over_loopback",
        "cli::update::unattended::schedule::reschedule::real_tests::"
        "a_real_schedule_reads_back_and_is_re_created_against_a_new_url",
        "setup::codex::marketplace::tests::a_real_codex_pins_its_marketplace_to_the_release",
    ),
    "by hand: a golden, a timing or a comparison with captured data": (
        "dream::run::stall_tests::dump_the_golden_answers",
        "graph_insight::tests::graph_insight_bank_scale_timing",
        "read::cortex_search::tests::differential_cases_from_harness",
        "read::rerank::tests::rerank_dump",
        "slots::tests::full_docs_corpus",
    ),
    "a known defect, until #2357 is fixed": (
        "stores::cortex_write::tests::a_shorter_value_that_reorders_its_numbers_is_not_an_echo",
    ),
}


def unsafe_names(text: str) -> list[str]:
    """Each bank variable a source file names where a missing bank could go
    unnoticed: a read that does not panic, or a constant, a list or a wrapper
    whose read cannot be judged here."""
    code = LEXEME.sub(lambda each: each[0] if BANK.fullmatch(each[0]) else "" if each[0][0] == "/" else '""', text)
    found = []
    for name in BANK.finditer(code):
        before = code[max(0, name.start() - 200):name.start()]
        if not (MENTION.search(before) or READ.search(before) and PANICS.match(code, name.end())):
            found.append(name[1])
    return found


def ignored_in(binary: Path) -> list[str]:
    """The ignored tests a test executable says it has."""
    run = subprocess.run([str(binary), "--list", "--ignored"], capture_output=True, text=True, encoding="utf-8",
                         timeout=60)
    names = re.findall(r"^(\S+): test$", run.stdout, re.M)
    if run.returncode or not names:
        raise ValueError(f"{binary.name} listed no ignored tests (exit {run.returncode})")
    return names


def unselected(names: list[str]) -> list[str]:
    """The ignored tests that no harness runs and KNOWN does not explain."""
    from board import boundary
    import database_tests
    import startup_ci
    explained = {*database_tests.DAEMON_TESTS, *database_tests.CLIENT_TESTS, *startup_ci.BANK_IDENTITY_CHECKS,
                 *(name for group in KNOWN.values() for name in group)}
    return [name for name in names if name not in explained and not any(
        name == each.test if each.exact else name.startswith(each.test) for each in boundary.SELECTIONS.values())]
