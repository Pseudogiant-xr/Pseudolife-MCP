"""No Rust test passes without its database, and none is ignored unnoticed.

42 database tests found no database, returned early and counted as passed for
weeks (#2504). Three checks keep the next one from it (#2557), and none of
them judges the code around a use:

* the names of the test databases stand in ``rust/shared/bank_for_tests.rs``
  alone, whose only way to one panics when none is named (here, a word search);
* every ignored test is run by a script of CI's or listed with its reason
  (here, on the names ``cargo nextest list`` reports, in the Rust job on Linux
  and Windows; ``ignored_tests.py``);
* with no database named, every test such a script runs fails, and says that
  is why (``database_tests.py``, in every batch).

What stays open: a test that is not ignored and reads the product's own
``PSEUDOLIFE_MCP_DATABASE_URL``, or a database under a name of another shape or
one put together at run time; and a test that has its database and then gives
up early for want of something else.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import re
import subprocess
import sys

import pytest

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path[:0] = [str(HERE), str(REPO)]

import database_tests  # noqa: E402
import ignored_tests  # noqa: E402
from ignored_tests import CLIENT, DAEMON  # noqa: E402

HELPER = "rust/shared/bank_for_tests.rs"
# A whole string, which is what reading a variable takes: Rust's own
# identifiers and sentences are free to use the word, and a longer name that
# only contains an allowed one is found.
NAME = re.compile(r'"(\w*(?:_DSN|DATABASE_URL))"')
PRODUCT = "PSEUDOLIFE_MCP_DATABASE_URL"
# `doctor --disposable-proof` reads it; the Python tests' variable otherwise.
PROOF = "PSEUDOLIFE_TEST_DATABASE_URL"
PROOF_FILES = ("rust/shim/src/cli/doctor/mod.rs", "rust/shim/tests/cli_doctor_contract.rs")


def names_in(path: str, text: str) -> list[str]:
    """The test database names a Rust file may not hold."""
    if path == HELPER:
        return []
    allowed = {PRODUCT, PROOF} if path in PROOF_FILES else {PRODUCT}
    return [name for name in NAME.findall(text) if name not in allowed]


def test_the_test_databases_are_named_in_the_helper_alone():
    files = subprocess.run(["git", "ls-files", "-co", "--exclude-standard", "*.rs"], cwd=REPO, check=True,
                           capture_output=True, text=True, encoding="utf-8").stdout.splitlines()
    assert HELPER in files and len(files) > 300
    found = {path: names for path in files if (REPO / path).is_file()
             and (names := names_in(path, (REPO / path).read_text(encoding="utf-8")))}
    assert not found, (f"{found}: a test takes its database from {HELPER}, which panics when none is named; "
                       "a new database gets its name there")


@pytest.mark.parametrize("text", [
    # How a quiet test got past the check that read the code around a use.
    'let Ok(dsn) = crate::testing::bank("PL_NEW_DSN") else { return };',
    'match std::env::var("PL_NEW_DSN") { Ok(dsn) => run(dsn), Err(_) => {} }',
    'let Ok(dsn) = var("PL_NEW_DSN") else { cleanup(); return };',
    'for dsn in std::env::var("PL_NEW_DSN") { run(&dsn); }',
    'const BANK: &str = "PL_NEW_DSN";',
    'let names = ["PL_NEW_DSN", "PL_OTHER"];',
    'var("PL_NEW_DSN").ok().filter(|d| !d.is_empty()).map(|d| open(&d).unwrap());',
    'let Ok(dsn) = var(r"PL_NEW_DSN") else { return };',
    'let Ok(dsn) = var(r#"PL_NEW_DSN"#) else { return };',
    'let Ok(dsn) = var("PL_W1A_TEST_DSN") else { return };',
    'let Ok(dsn) = var_os(b"PL_NEW_DSN") else { return };',
    'let Ok(dsn) = var("FIXTURE_DATABASE_URL") else { return };',
    # An allowed name inside a longer one.
    'let Ok(dsn) = var("PSEUDOLIFE_MCP_FIXTURE_DATABASE_URL") else { return };',
    'let Ok(dsn) = var("OTHER_PSEUDOLIFE_MCP_DATABASE_URL") else { return };',
    # The Python tests' variable, outside doctor.
    'let Ok(dsn) = var("PSEUDOLIFE_TEST_DATABASE_URL") else { return };',
])
def test_a_test_database_named_outside_the_helper_is_found(text):
    assert names_in("rust/daemon/src/new_tests.rs", text)


@pytest.mark.parametrize(("path", "text"), [
    ("rust/daemon/src/new_tests.rs", "let dsn = crate::bank_for_tests::CURRENT.dsn();"),
    ("rust/daemon/src/new_tests.rs", 'let dsn = fixture_dsn(); let port = var("PL_W2F_BOARD_PORT");'),
    ("rust/shim/src/cli/transfer.rs", 'var_os("PSEUDOLIFE_MCP_DATABASE_URL")'),
    ("rust/shim/src/cli/new.rs", "const DAEMON_DSN_ENV: &str = NAME;"),
    # Rust's own identifiers, a sentence and a comment read no variable.
    ("rust/daemon/src/new_tests.rs", 'const FIXTURE_DSN: &str = "host=127.0.0.1 dbname=x"; parse(FIXTURE_DSN);'),
    ("rust/daemon/src/new_tests.rs", 'panic!("name the bank in PL_NEW_DSN"); // PL_NEW_DSN names it'),
    ("rust/shim/src/cli/doctor/mod.rs", 'std::env::var("PSEUDOLIFE_TEST_DATABASE_URL")'),
    (HELPER, 'Bank("PL_NEW_DSN")'),
])
def test_other_names_pass(path, text):
    assert names_in(path, text) == []


# What the Nextest step of each half of the Rust checks builds, by the value
# that half gives PL_LIST_IGNORED_TESTS (rust.yml, jobs `rust` and
# `rust-lint`). A test that exists in the second alone
# (tests/board_without_delivery.rs) is in no listing of the first.
BUILDS = {"default": ("--all-targets",),
          "no-default-features": ("--no-default-features", "-p", CLIENT, "--lib", "--test", "board_*",
                                  "--test", "board_without_delivery")}


def nextest_ignored(listing: str) -> dict[str, list[str]]:
    """The ignored tests by program, from ``cargo nextest list``'s JSON."""
    return {suite["binary-id"]: [name for name, case in suite["testcases"].items() if case["ignored"]]
            for suite in json.loads(listing)["rust-suites"].values()}


def test_every_ignored_test_is_run_or_listed_with_its_reason():
    asked = os.environ.get("PL_LIST_IGNORED_TESTS")
    if asked is None:
        pytest.skip("each half of the Rust checks lists the ignored tests of the programs it built")
    programs = nextest_ignored(subprocess.run(
        ["cargo", "nextest", "list", "--locked", *BUILDS[asked], "--message-format", "json"],
        cwd=REPO / "rust", check=True, stdout=subprocess.PIPE, encoding="utf-8").stdout)
    # An empty or renamed listing is not a clean one.
    assert set(database_tests.CLIENT_TESTS) <= set(programs[CLIENT])
    if sys.platform == "linux":
        assert set(database_tests.CLIENT_COMMANDS) <= set(programs[CLIENT])
    assert DAEMON not in programs or set(database_tests.BANK_TESTS) <= set(programs[DAEMON])
    assert DAEMON in programs or asked != "default"
    left = [test for program, tests in programs.items() for test in ignored_tests.unexplained(program, tests)]
    assert not left, ignored_tests.refusal(sorted(left))


def test_an_ignored_test_nothing_runs_is_named():
    listing = json.dumps({"rust-suites": {
        "daemon": {"binary-id": DAEMON, "testcases": {
            "storage::tests::db_new": {"ignored": True}, "storage::tests::quick": {"ignored": False},
            database_tests.BANK_TESTS[0]: {"ignored": True},
            "shadow::tests::db_any": {"ignored": True}, "board::t3_db_tests::any": {"ignored": True},
            "slots::tests::full_docs_corpus": {"ignored": True}}},
        # The same names in another program are other tests.
        "client": {"binary-id": CLIENT, "testcases": {
            database_tests.CLIENT_TESTS[0]: {"ignored": True}, database_tests.BANK_TESTS[0]: {"ignored": True},
            "slots::tests::full_docs_corpus": {"ignored": True}}},
        "argv": {"binary-id": "pseudolife-stdio::bin/pseudolife-stdio", "testcases": {
            database_tests.CLIENT_TESTS[0]: {"ignored": True}}},
        "contract": {"binary-id": "pseudolife-stdio::board_new", "testcases": {"forgotten": {"ignored": True}}},
    }})
    left = [test for program, tests in nextest_ignored(listing).items()
            for test in ignored_tests.unexplained(program, tests)]
    assert left == [
        f"{DAEMON} storage::tests::db_new",
        f"{CLIENT} {database_tests.BANK_TESTS[0]}", f"{CLIENT} slots::tests::full_docs_corpus",
        f"pseudolife-stdio::bin/pseudolife-stdio {database_tests.CLIENT_TESTS[0]}",
        "pseudolife-stdio::board_new forgotten"]
    assert left[0] in ignored_tests.refusal(left)


def test_no_listed_test_is_also_run_and_each_has_one_reason():
    for program, reasons in ignored_tests.KNOWN.items():
        tests = [test for group in reasons.values() for test in group]
        assert len(tests) == len(set(tests)) and all(reason.strip() for reason in reasons), program
        assert not [test for test in tests if ignored_tests.run_in_ci(program, test)], program


def executable(tmp_path: Path, ignored: list[str], passing: tuple[str, ...] = (), said: dict | None = None) -> Path:
    """A test program that lists ``ignored`` and fails each but ``passing``,
    for want of a database unless ``said`` gives a test other last words."""
    path = tmp_path / "tests"
    path.write_text(f"""#!{sys.executable}
import os, sys
if "--list" in sys.argv:
    print("".join(f"{{name}}: test\\n" for name in {ignored!r}))
    raise SystemExit
assert not [name for name in os.environ if name.startswith(("PL_", "PSEUDOLIFE_", "RUST_TEST_"))]
asked = [word for word in sys.argv[1:] if "::" in word]
passed = [name for name in asked if name in {passing!r}]
for name in asked:
    print("test", name, "...", "ok" if name in passed else "FAILED")
for name in asked:
    if name not in passed:
        print(f"\\n---- {{name}} stdout ----\\n\\nthread '{{name}}' panicked at a.rs:1:1:")
        print({said or {}!r}.get(name, "PL_NEW_DSN names no test database: run this test through its script"))
print("\\n\\nfailures:\\n    " + "\\n    ".join(name for name in asked if name not in passed))
failed = len(asked) - len(passed)
print(f"\\ntest result: {{'FAILED' if failed else 'ok'}}. {{len(passed)}} passed; {{failed}} failed; 0 ignored;")
raise SystemExit(101 if failed else 0)
""", encoding="utf-8")
    path.chmod(0o755)
    return path


@pytest.mark.skipif(os.name == "nt", reason="the stand-in test program is a script; the step runs on Linux")
@pytest.mark.parametrize(("extra", "passing", "accepted", "said"), [
    ([], (), True, ""),
    ([], database_tests.BANK_TESTS[:1], False, "passed without a database"),
    ([], database_tests.BANK_TESTS[:3], False, "passed without a database"),
    (["storage::tests::db_new"], (), False, "storage::tests::db_new"),
    (["slots::tests::full_docs_corpus"], (), True, ""),
])
def test_a_selected_test_that_passes_without_a_database_is_refused(tmp_path, capsys, extra, passing, accepted, said):
    binary = executable(tmp_path, [*database_tests.BANK_TESTS[:3], *extra], tuple(passing))
    env = dict(os.environ, PL_W1A_TEST_DSN="postgresql://x", PSEUDOLIFE_TEST_PG_LOGIN_FILE="y",
               RUST_TEST_NOCAPTURE="1")
    result = database_tests.without_a_database(DAEMON, binary, env)
    assert result["accepted"] is accepted
    error = capsys.readouterr().err
    assert said in error and bool(error) is not accepted


@pytest.mark.skipif(os.name == "nt", reason="the stand-in test program is a script; the step runs on Linux")
def test_a_test_that_fails_for_want_of_something_else_is_refused(tmp_path, capsys):
    """It says nothing about the day its script names no database: with the
    other thing there, it may return early and pass."""
    first, other = database_tests.BANK_TESTS[:2]
    binary = executable(tmp_path, [first, other], said={other: "PL_SHADOW_EMBED_FIXTURE is unset"})
    result = database_tests.without_a_database(DAEMON, binary, dict(os.environ))
    assert (result["accepted"], result["failed"]) == (False, 2)
    error = capsys.readouterr().err
    assert f"{other} failed for another reason" in error and f"{first} failed" not in error
