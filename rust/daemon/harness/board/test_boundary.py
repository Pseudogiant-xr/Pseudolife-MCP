"""board.boundary's selections, admission and verdicts, without a database.

The coverage tests read the daemon's source: every ``#[ignore]`` test whose
reason names ``board.boundary`` or ``PL_W2F_BOARD_DSN`` needs a disposable
board bank, so a selection must run it, and CI must run that selection or
``NOT_IN_CI`` must say why not.
"""
from __future__ import annotations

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


def board_database_tests() -> list[str]:
    """The libtest path of each #[ignore] test that needs the board bank."""
    found = []
    for path in sorted(SRC.rglob("*.rs")):
        lines = path.read_text(encoding="utf-8").splitlines()
        for index, line in enumerate(lines):
            match = IGNORE.match(line)
            if not match or not ("board.boundary" in match[2] or "PL_W2F_BOARD_DSN" in match[2]):
                continue
            name = next(m[1] for later in lines[index + 1:] if (m := FN.match(later)))
            indent = len(match[1])
            inline = []
            for earlier in reversed(lines[:index]):
                outer = INLINE_MOD.match(earlier)
                if outer and len(outer[1]) < indent:
                    inline.insert(0, outer[2])
                    indent = len(outer[1])
            found.append("::".join([*file_module(path), *inline, name]))
    return found


def covers(selection: boundary.Selection, test: str) -> bool:
    return test == selection.test if selection.exact else test.startswith(selection.test)


def test_the_scan_finds_the_known_board_database_tests():
    tests = board_database_tests()
    for known in ("board::host_db_tests::host_identity_through_dispatch",
                  "service::tests::board_heartbeat_during_paused_initialization",
                  "board::db::tests::board_statement_timeout_keeps_a_tighter_server_bound"):
        assert known in tests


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
    assert "steps.shard_setup.outcome == 'success'" in condition
    assert "python -m board.boundary --ci --ci-fixture --test-bin" in step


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
