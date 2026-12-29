"""board.boundary's selections, admission and verdicts, without a database.

Whether every board database test has a selection is asked of the built test
programs (``ignored_tests.py``), not of their source.
"""
from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

from board import boundary  # noqa: E402

WORKFLOW = boundary.REPO / ".github" / "workflows" / "rust.yml"


def test_mail_exact_activity_archive_covers_both_sides_and_equality():
    import json
    from rust.harness_support.import_blocker import cold_harness_imports

    with cold_harness_imports():
        fixture = Path(__file__).with_name("goldens") / "mail-activity.json"
        recorded = json.loads(fixture.read_text(encoding="utf-8"))
    assert recorded == [
        {"now": 1000.0, "active_seconds": active_seconds,
         "last_activity": 1000.0 - active_seconds + delta,
         "wake": ({"decision": "hinted", "reason": "active"} if delta > 0
                  else {"decision": "not_needed", "reason": "no_park"})}
        for active_seconds in (0, 1, 600)
        for delta in (-0.25, 0, 0.25)
    ]


def test_the_limits_the_database_tests_write_as_numbers_are_the_daemons():
    """``recovery_db_tests`` fills a mailbox, a grant window and a page of
    grants by number, and runs only in a batch; this runs in every pull request."""
    sources = boundary.REPO / "rust/daemon/src/board"
    mail, lease, notice = ((sources / name).read_text(encoding="utf-8")
                           for name in ("mail.rs", "lease.rs", "notice.rs"))
    for source, name, limit in ((mail, "MAX_PENDING", 256), (mail, "SEND_RATE", 60),
                                (mail, "MESSAGE_TTL", 86400), (lease, "LEASE_GRANT_WINDOW", 300)):
        found = re.findall(rf"\bconst\s+{name}\s*:\s*\w+\s*=\s*(\d[\d_.]*)\s*;", source)
        assert [float(value) for value in found] == [limit], name
    drain = notice.split("fn drain_lease_grants_locked(", 1)[1].split("\n    }", 1)[0]
    assert re.findall(r'ORDER BY l\.name\s+LIMIT\s+(\d+)"', drain) == ["50"]


def test_boundary_keeps_its_slice_whatever_the_launcher_selects():
    env = dict(os.environ, PL_HARNESS_SLICE="w1a")
    result = subprocess.run(
        [sys.executable, "-c",
         "from board.boundary import pg; pg._check('pl_cf_w2f_identity_rs')"],
        cwd=HERE.parent, env=env, capture_output=True, text=True)
    assert result.returncode == 0, result.stderr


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
    assert "python -m pytest -q -p no:cacheprovider rust/daemon/harness/board/test_boundary_ci.py -ra" in step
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


@pytest.mark.parametrize(("listing", "why"), [
    # A test renamed, removed or no longer ignored leaves its selection behind.
    ("0 tests, 0 benchmarks\n", "the filter matches no ignored test"),
    ("board::clock_retry_tests::a: test\ndream::board::clock_retry_tests::b: test\n",
     "the filter also matches dream::board::clock_retry_tests::b: "),
])
def test_a_selection_that_matches_nothing_or_too_much_gets_no_bank(monkeypatch, listing, why):
    def list_only(command, **_):
        assert command[-2:] == ["--ignored", "--list"]
        return subprocess.CompletedProcess(command, 0, listing)
    monkeypatch.setattr(boundary.subprocess, "run", list_only)
    monkeypatch.setattr(boundary.pg, "create", lambda bank: pytest.fail("created a bank"))
    assert boundary.run(Path("unused"), "clock-retry", "5434").startswith(why)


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
    monkeypatch.setattr(boundary, "listed", lambda binary, selection: [selection.test])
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
