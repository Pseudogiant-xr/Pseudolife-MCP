"""board.boundary's selections, admission and verdicts, without a database.

The coverage tests read the daemon's source: every ``#[ignore]`` test that
needs a disposable board bank must be run by a selection, and CI must run
that selection or ``NOT_IN_CI`` must say why not. A test needs the bank when
its reason names ``board.boundary`` or ``PL_W2F_BOARD_DSN``, or when its body,
or a function of its file that its body calls, uses the board fixture DSN
(``fixture_dsn::`` or ``PL_W2F_BOARD_DSN``), so a test whose reason says
something else is still found.
"""
from __future__ import annotations

import os
import re
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

from board import boundary  # noqa: E402

SRC = boundary.REPO / "rust" / "daemon" / "src"
WORKFLOW = boundary.REPO / ".github" / "workflows" / "rust.yml"
IGNORE = re.compile(r'^(\s*)#\[ignore\s*=\s*"([^"]*)"\]')
FN = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)")
INLINE_MOD = re.compile(r"^(\s*)(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{")
# Use of the board fixture DSN: its module path (board/fixture_dsn.rs) or its
# variable. A file's own helper that happens to be named fixture_dsn is not it.
BOARD_FIXTURE = re.compile(r"\bfixture_dsn::|PL_W2F_BOARD_DSN")
PATH_MOD = re.compile(r'#\[path\s*=\s*"([^"]+)"\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;')


def file_module(path: Path) -> list[str]:
    """The module path of a source file, following #[path] inclusions."""
    relative = path.relative_to(SRC)
    for parent in path.parent.glob("*.rs"):
        for target, name in PATH_MOD.findall(parent.read_text(encoding="utf-8")):
            if (parent.parent / target).resolve() == path.resolve():
                return [*file_module(parent), name]
    parts = list(relative.with_suffix("").parts)
    if parts[-1] in ("main", "mod"):
        parts.pop()
    return parts


def functions(lines: list[str]) -> list[tuple[str, int, int]]:
    """Each fn's name and line span, up to the next fn at its indent or less."""
    starts = [(index, m[1], len(line) - len(line.lstrip()))
              for index, line in enumerate(lines) if (m := FN.match(line))]
    spans = []
    for position, (start, name, indent) in enumerate(starts):
        end = next((later for later, _, other in starts[position + 1:] if other <= indent),
                   len(lines))
        spans.append((name, start, end))
    return spans


def board_tests_in(text: str) -> list[list[str]]:
    """Each #[ignore] test in one file that needs the board bank, as its
    inline module path and name."""
    lines = text.splitlines()
    spans = functions(lines)
    helpers = {name for name, start, end in spans
               if BOARD_FIXTURE.search("\n".join(lines[start:end]))}
    found = []
    for index, line in enumerate(lines):
        match = IGNORE.match(line)
        if not match:
            continue
        name, start, end = next(span for span in spans if span[1] > index)
        body = "\n".join(lines[index:end])
        by_reason = "board.boundary" in match[2] or "PL_W2F_BOARD_DSN" in match[2]
        by_use = bool(BOARD_FIXTURE.search(body)) or any(
            re.search(rf"\b{re.escape(helper)}\s*\(", body) for helper in helpers - {name})
        if not (by_reason or by_use):
            continue
        indent = len(match[1])
        inline = []
        for earlier in reversed(lines[:index]):
            outer = INLINE_MOD.match(earlier)
            if outer and len(outer[1]) < indent:
                inline.insert(0, outer[2])
                indent = len(outer[1])
        found.append([*inline, name])
    return found


def board_database_tests() -> list[str]:
    """The libtest path of each #[ignore] test that needs the board bank."""
    return ["::".join([*file_module(path), *test])
            for path in sorted(SRC.rglob("*.rs"))
            for test in board_tests_in(path.read_text(encoding="utf-8"))]


def covers(selection: boundary.Selection, test: str) -> bool:
    return test == selection.test if selection.exact else test.startswith(selection.test)


def test_the_scan_finds_the_known_board_database_tests():
    tests = board_database_tests()
    for known in ("board::host_db_tests::host_identity_through_dispatch",
                  "service::tests::board_heartbeat_during_paused_initialization",
                  "board::db::tests::board_statement_timeout_keeps_a_tighter_server_bound"):
        assert known in tests


def test_the_scan_finds_a_board_test_by_its_use_of_the_fixture():
    source = """
mod tests {
    fn fixture() -> String {
        crate::board::fixture_dsn::board_dsn()
    }

    #[tokio::test]
    #[ignore = "needs a database"]
    async fn through_a_helper() {
        let dsn = fixture();
    }

    #[test]
    #[ignore = "needs a database"]
    fn directly() {
        let _ = std::env::var("PL_W2F_BOARD_DSN");
    }

    #[test]
    #[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
    fn another_harness() {
        let dsn = other_dsn();
    }
}
"""
    assert board_tests_in(source) == [["tests", "through_a_helper"], ["tests", "directly"]]


def test_the_scan_leaves_other_harnesses_tests_alone():
    tests = board_database_tests()
    # A file-local helper named fixture_dsn (dream/preimage_tests.rs) and the
    # startup_ci.py tests beside the board's in service.rs are not the board's.
    assert not [test for test in tests if test.startswith("dream::")]
    assert "service::tests::board_json_capabilities_roundtrip" in tests
    assert len([test for test in tests if test.startswith("service::")]) == 2


def test_every_board_database_test_has_a_selection():
    missing = [test for test in board_database_tests()
               if not any(covers(selection, test) for selection in boundary.SELECTIONS.values())]
    assert not missing, (f"no board.boundary selection runs {missing}; add one to "
                         "board/boundary.py SELECTIONS and name it in CI or NOT_IN_CI")


def test_every_selection_matches_a_board_database_test():
    tests = board_database_tests()
    stale = [name for name, selection in boundary.SELECTIONS.items()
             if not any(covers(selection, test) for test in tests)]
    assert not stale, f"selections matching no #[ignore] board database test: {stale}"


def test_every_selection_is_in_ci_or_says_why_not():
    ci, out = set(boundary.CI), set(boundary.NOT_IN_CI)
    assert len(boundary.CI) == len(ci), "CI names a selection twice"
    assert not ci & out, f"both in CI and NOT_IN_CI: {sorted(ci & out)}"
    assert ci | out == set(boundary.SELECTIONS), (
        f"in neither CI nor NOT_IN_CI: {sorted(set(boundary.SELECTIONS) - ci - out)}; "
        f"unknown: {sorted((ci | out) - set(boundary.SELECTIONS))}")
    assert all(reason.strip() for reason in boundary.NOT_IN_CI.values())
    assert "host-identity" in ci, "the owner, foreign-principal and route-lock guards run in CI"


def test_ci_runs_the_selections_in_the_linux_cli_store_shard():
    text = WORKFLOW.read_text(encoding="utf-8")
    step = text.split("- name: Board database regressions\n", 1)[1].split("\n      - ", 1)[0]
    condition = re.search(r"^\s+if: (.+)$", step, re.M)[1]
    assert "matrix.suite == 'cli-store'" in condition and "runner.os == 'Linux'" in condition
    for step_id in ("shard_setup", "cli_postgres", "storage_test"):
        assert f"steps.{step_id}.outcome == 'success'" in condition
    assert "python -m pytest -q -p no:cacheprovider -ra rust/daemon/harness/board/test_boundary_ci.py" in step
    assert "working-directory:" not in step, "harness_selection reads parity commands from the root"
    assert "PL_BOARD_BOUNDARY_TEST_BIN: rust/target/storage-test/pseudolife-daemon-storage-test" in step


@pytest.fixture
def server(monkeypatch, tmp_path):
    """Point the slice at a server; GitHub's variables cleared."""
    for name in ("GITHUB_ACTIONS", "RUNNER_TEMP"):
        monkeypatch.delenv(name, raising=False)

    def point(host_port: str, login: Path | None = None) -> None:
        monkeypatch.setattr(sys.modules["pgdisposable"], "HOST_PORT", host_port)
        monkeypatch.setattr(sys.modules["pgdisposable"], "LOGIN_FILE", login or tmp_path / "login.env")
    return point


def actions(monkeypatch, runner_temp: Path) -> None:
    monkeypatch.setenv("GITHUB_ACTIONS", "true")
    monkeypatch.setenv("RUNNER_TEMP", str(runner_temp))


def test_the_dev_box_server_is_admitted_without_the_flag(server):
    server("127.0.0.1:5434")
    assert boundary.admit(False) is None
    assert boundary.admit(True) is None


def test_another_port_is_refused_without_the_flag(server, monkeypatch, tmp_path):
    server("127.0.0.1:41234", tmp_path / "test-pg.env")
    actions(monkeypatch, tmp_path)
    assert "--ci-fixture" in boundary.admit(False)


def test_the_ci_fixture_admits_a_jobs_own_loopback_server(server, monkeypatch, tmp_path):
    server("127.0.0.1:41234", tmp_path / "test-pg.env")
    actions(monkeypatch, tmp_path)
    assert boundary.admit(True) is None


@pytest.mark.parametrize("host_port", [
    "localhost:41234", "127.0.0.2:41234", "10.0.0.5:41234", "127.0.0.1:0", "127.0.0.1:65536",
    "127.0.0.1:４１２３４", "127.0.0.1:", "127.0.0.1:41234x",
])
def test_the_ci_fixture_refuses_a_server_that_is_not_the_jobs_loopback(server, monkeypatch, tmp_path,
                                                                       host_port):
    server(host_port, tmp_path / "test-pg.env")
    actions(monkeypatch, tmp_path)
    assert boundary.admit(True) is not None


def test_the_ci_fixture_refuses_outside_github_actions(server, monkeypatch, tmp_path):
    server("127.0.0.1:41234", tmp_path / "test-pg.env")
    monkeypatch.setenv("RUNNER_TEMP", str(tmp_path))
    assert boundary.admit(True) is not None
    monkeypatch.setenv("GITHUB_ACTIONS", "false")
    assert boundary.admit(True) is not None


def test_the_ci_fixture_refuses_a_login_outside_runner_temp(server, monkeypatch, tmp_path):
    (tmp_path / "runner").mkdir()
    server("127.0.0.1:41234", tmp_path / "home" / "test-pg.env")
    actions(monkeypatch, tmp_path / "runner")
    assert boundary.admit(True) is not None
    monkeypatch.delenv("RUNNER_TEMP")
    assert boundary.admit(True) is not None


def summary(passed: int, failed: int = 0, status: str = "ok") -> str:
    return (f"running {passed + failed} tests\n"
            f"test result: {status}. {passed} passed; {failed} failed; 6 ignored; 0 measured; "
            f"2400 filtered out; finished in 1.20s\n")


def test_a_run_passes_only_when_every_listed_test_passed():
    assert boundary.verdict(0, summary(2), ["a", "b"]) is None


@pytest.mark.parametrize("returncode,output,expected", [
    (0, summary(0), []),                        # the filter matched nothing
    (0, summary(1), ["a", "b"]),                # fewer ran than were listed
    (0, summary(3), ["a", "b"]),                # more ran than were listed
    (101, summary(1, 1, "FAILED"), ["a", "b"]),
    (0, summary(1, 1, "FAILED"), ["a", "b"]),
    (101, "thread 'main' panicked\n", ["a"]),   # no summary at all
    (0, "", ["a"]),
    (0, summary(1) + summary(1), ["a"]),
])
def test_a_run_that_is_not_evidence_fails(returncode, output, expected):
    assert boundary.verdict(returncode, output, expected) is not None


def test_redact_masks_the_dsn_and_its_password(monkeypatch):
    monkeypatch.setattr(sys.modules["pgdisposable"], "_login", lambda: ("pl_test", "p@ss/word"))
    dsn = "postgresql://pl_test:p%40ss%2Fword@127.0.0.1:41234/pl_cf_w2f_x"
    text = f"connect {dsn}\nraw p@ss/word\nother postgres://someone:x@host/db\n"
    out = boundary.redact(text, dsn)
    assert "p@ss/word" not in out and "p%40ss%2Fword" not in out and "someone" not in out
    assert "<redacted dsn>" in out


@pytest.mark.parametrize("argv,names", [
    ([], ["heartbeat"]),
    (["--host-identity"], ["host-identity"]),
    (["--clock-retry"], ["clock-retry"]),
    (["--select", "handover", "json-keys", "handover"], ["handover", "json-keys"]),
    (["--ci"], list(boundary.CI)),
])
def test_each_spelling_runs_its_selections(monkeypatch, server, tmp_path, argv, names):
    server("127.0.0.1:5434")
    binary = tmp_path / "daemon-test"
    binary.write_bytes(b"")
    ran = []
    monkeypatch.setattr(boundary, "run", lambda path, name, port: ran.append((name, port)))
    assert boundary.main([*argv, "--test-bin", str(binary)]) == 0
    assert ran == [(name, "5434") for name in names]


def test_retired_clock_names_its_replacement():
    with pytest.raises(SystemExit, match="--shared-clock"):
        boundary.main(["--clock"])


def test_one_failed_selection_runs_the_rest_and_fails_the_run(monkeypatch, server, tmp_path):
    server("127.0.0.1:5434")
    binary = tmp_path / "daemon-test"
    binary.write_bytes(b"")
    ran = []

    def run(path, name, port):
        ran.append(name)
        return "broken" if name == "json-keys" else None
    monkeypatch.setattr(boundary, "run", run)
    assert boundary.main(["--select", "json-keys", "handover", "--test-bin", str(binary)]) == 1
    assert ran == ["json-keys", "handover"]


def test_a_refused_server_runs_nothing(monkeypatch, server, tmp_path):
    server("127.0.0.1:5433")
    monkeypatch.setattr(boundary, "run", lambda *a: pytest.fail("ran against a refused server"))
    with pytest.raises(SystemExit, match="5434"):
        boundary.main(["--ci", "--test-bin", str(tmp_path / "missing")])


def test_a_hung_test_is_stopped_and_its_output_redacted(monkeypatch, capsys):
    monkeypatch.setattr(boundary, "SELECTION_TIMEOUT_SECONDS", 2)
    monkeypatch.setattr(boundary.pg, "_login", lambda: ("tester", "s3cret"))
    script = "import time; print('postgres://tester:s3cret@127.0.0.1:1/x', flush=True); time.sleep(60)"
    returncode, output = boundary.stream([sys.executable, "-c", script], dict(os.environ), "")
    assert returncode is None and "s3cret" in output
    printed = capsys.readouterr().out
    assert "postgres://***@127.0.0.1:1/x" in printed and "s3cret" not in printed


def test_a_setup_error_fails_only_its_selection(monkeypatch):
    monkeypatch.setattr(boundary, "listed", lambda binary, selection: ["a::test"])
    monkeypatch.setattr(boundary.pg, "name", lambda label: label)
    monkeypatch.setattr(boundary.pg, "_login", lambda: ("tester", "s3cret"))

    def refuse(bank):
        raise SystemExit("no test login")
    monkeypatch.setattr(boundary.pg, "create", refuse)
    why = boundary.run(Path("unused"), "host-identity", "5434")
    assert why == "setup failed (SystemExit): no test login"


# The CI entry (board/test_boundary_ci.py): it never passes by skipping
# inside GitHub Actions, and outside Actions it skips with a reason.
from board import test_boundary_ci as ci_entry  # noqa: E402


def entry_outcome(capsys) -> tuple[str, str]:
    """The CI entry's outcome as data: a skip inside a test here would mark
    this test skipped, never failed, so it is caught and compared instead."""
    try:
        ci_entry.test_every_ci_selection_passes_on_the_jobs_own_server(capsys)
    except pytest.skip.Exception as skipped:
        return "skipped", str(skipped)
    except pytest.fail.Exception as failed:
        return "failed", str(failed)
    return "passed", ""


@pytest.fixture
def in_actions(monkeypatch, tmp_path):
    monkeypatch.setenv("GITHUB_ACTIONS", "true")
    binary = tmp_path / "pseudolife-daemon-storage-test"
    binary.write_bytes(b"")
    monkeypatch.setenv(ci_entry.TEST_BIN_ENV, str(binary))
    return binary


def test_the_ci_entry_skips_outside_github_actions(monkeypatch, capsys):
    monkeypatch.delenv("GITHUB_ACTIONS", raising=False)
    monkeypatch.setattr(boundary, "main", lambda argv: pytest.fail("ran outside Actions"))
    outcome, why = entry_outcome(capsys)
    assert outcome == "skipped" and "python -m board.boundary --ci" in why


@pytest.mark.parametrize("value", [None, "", "   ", "no/such/executable"])
def test_the_ci_entry_fails_without_its_executable_in_actions(in_actions, monkeypatch, capsys, value):
    if value is None:
        monkeypatch.delenv(ci_entry.TEST_BIN_ENV)
    else:
        monkeypatch.setenv(ci_entry.TEST_BIN_ENV, value)
    monkeypatch.setattr(boundary, "main", lambda argv: pytest.fail("ran without an executable"))
    outcome, why = entry_outcome(capsys)
    assert outcome == "failed" and ci_entry.TEST_BIN_ENV in why and "ran without" not in why


def test_the_ci_entry_fails_on_a_refused_server(in_actions, monkeypatch, capsys):
    def refuse(argv):
        raise SystemExit("--ci-fixture admits only a GitHub Actions job's own loopback server")
    monkeypatch.setattr(boundary, "main", refuse)
    outcome, why = entry_outcome(capsys)
    assert outcome == "failed" and "refused to run: --ci-fixture admits" in why


def test_the_ci_entry_runs_the_ci_set_and_names_each_failed_selection(in_actions, monkeypatch, capsys):
    seen = []

    def failing(argv):
        seen.append(argv)
        print("board.boundary heartbeat: 1 test(s): service::tests::x")
        print("board.boundary heartbeat: passed")
        print("board.boundary host-identity: FAILED: the filter matches no ignored test")
        return 1
    monkeypatch.setattr(boundary, "main", failing)
    outcome, why = entry_outcome(capsys)
    assert outcome == "failed"
    assert seen == [["--ci", "--ci-fixture", "--test-bin", str(in_actions)]]
    assert "board.boundary host-identity: FAILED: the filter matches no ignored test" in why
    assert "board.boundary heartbeat: passed" in why and "1 test(s)" not in why
    # The selections' output stays in the report.
    assert "host-identity: FAILED" in capsys.readouterr().out


def test_the_ci_entry_passes_when_every_selection_passed(in_actions, monkeypatch, capsys):
    monkeypatch.setattr(boundary, "main", lambda argv: 0)
    assert entry_outcome(capsys) == ("passed", "")
