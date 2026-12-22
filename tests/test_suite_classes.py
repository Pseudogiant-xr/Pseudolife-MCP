"""Every test file is listed once in tests/suite_classes.txt, and a run collects them all."""
from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

import pytest
import yaml

from tests import suite_classes

ROOT = Path(__file__).resolve().parents[1]
TESTS = ROOT / "tests"


def test_every_test_file_is_classified_exactly_once_and_every_listed_one_exists():
    classes = suite_classes.load()
    on_disk = {path.name for path in TESTS.glob("test_*.py")}
    assert sorted(on_disk - set(classes)) == [], "classify each new test file in tests/suite_classes.txt"
    assert sorted(set(classes) - on_disk) == [], "a listed test file no longer exists; remove its line"
    names = [line.split()[1] for line in suite_classes.CLASSES_FILE.read_text(encoding="utf-8").splitlines()
             if line.strip() and not line.startswith("#")]
    assert names == sorted(names), "keep tests/suite_classes.txt in name order"


def test_this_guard_and_the_classifier_are_live():
    classes = suite_classes.load()
    assert classes["test_suite_classes.py"] == "live"
    assert classes["test_suite_lock.py"] == "live"


@pytest.mark.parametrize("line, message", [
    ("live tests/test_x.py", "want"), ("frozen test_x.txt", "want"), ("kept test_x.py", "want"),
    ("live test_x.py extra", "want"), ("live x.py", "want"),
    # The frozen class left with its files (29 November 2026).
    ("frozen test_x.py", "want"),
])
def test_a_malformed_line_is_refused_with_its_number(tmp_path, line, message):
    path = tmp_path / "suite_classes.txt"
    path.write_text(f"# header\nlive test_a.py\n{line}\n", encoding="utf-8")
    with pytest.raises(ValueError, match=rf"suite_classes.txt:3: {message}"):
        suite_classes.load(path)


def test_a_repeated_file_is_refused(tmp_path):
    path = tmp_path / "suite_classes.txt"
    path.write_text("live test_a.py\nlive test_a.py\n", encoding="utf-8")
    with pytest.raises(ValueError, match="classified twice"):
        suite_classes.load(path)


def _collect(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, "-m", "pytest", "--collect-only", "-q", "-p", "no:cacheprovider",
                           *args], cwd=ROOT, capture_output=True, text=True, timeout=600,
                          env={**{k: v for k, v in os.environ.items() if k != "PYTEST_ADDOPTS"},
                               "PSEUDOLIFE_SUITE_LOCK": "off"})


_NODE = re.compile(r"^tests/(test_[^/\s:]+\.py)::")


def _collected_files(stdout: str) -> set[str]:
    """The test files a --collect-only run printed nodes of. Only node lines
    (tests/test_x.py::...) count: a warning printed during collection, such as
    `tests/test_x.py:911: SyntaxWarning: ...`, starts with the same prefix."""
    return {match[1] for line in stdout.splitlines() if (match := _NODE.match(line))}


def test_only_node_lines_count_as_collected_files():
    stdout = ("tests/test_a.py::test_one\ntests/test_a.py::test_two[x]\n"
              "tests/test_b.py:911: SyntaxWarning: invalid escape sequence '\\s'\n"
              "tests/test_c.py::TestClass::test_three\n")
    assert _collected_files(stdout) == {"test_a.py", "test_c.py"}


def test_no_test_file_has_an_invalid_escape():
    # Python 3.12 prints a SyntaxWarning for each when it compiles the file
    # (3.11 a DeprecationWarning), and a fresh collection prints it among
    # the node lines.
    import warnings
    bad = []
    for path in sorted(TESTS.glob("*.py")):
        with warnings.catch_warnings():
            warnings.simplefilter("error", SyntaxWarning)
            warnings.simplefilter("error", DeprecationWarning)
            try:
                compile(path.read_text(encoding="utf-8"), str(path), "exec")
            except SyntaxError as error:
                if "escape" in str(error):
                    bad.append(f"{path.name}:{error.lineno}")
    assert bad == [], bad


def test_a_directory_run_collects_every_listed_file():
    listed = set(suite_classes.load())
    result = _collect("tests")
    assert result.returncode == 0, result.stdout[-2000:] + result.stderr[-2000:]
    collected = _collected_files(result.stdout)
    # A file that defines no test (or skips at import) collects nothing.
    assert collected <= listed, sorted(collected - listed)
    assert len(collected) >= len(listed) - 5, sorted(listed - collected)


def test_naming_a_test_file_collects_it():
    result = _collect("tests/test_suite_classes.py")
    assert result.returncode == 0, result.stdout[-2000:] + result.stderr[-2000:]
    assert "tests/test_suite_classes.py::" in result.stdout


def test_the_workflows_name_only_listed_files():
    """A workflow's pytest lists name only test files that exist (a deleted
    one fails the lane at collection)."""
    classes = suite_classes.load()
    named = set()
    for workflow in (ROOT / ".github" / "workflows").glob("*.y*ml"):
        named |= set(re.findall(r"tests/(test_[a-z0-9_]+\.py)", workflow.read_text(encoding="utf-8")))
    missing = sorted(named - set(classes))
    assert missing == [], f"a workflow names test files that no longer exist: {missing}"


def test_stress_passes_no_frozen_switch(tmp_path, monkeypatch):
    # The switch left tests/conftest.py with the frozen files; pytest refuses
    # an unknown option, so a selection under tests/ must not carry it.
    import importlib.util
    spec = importlib.util.spec_from_file_location("stress", ROOT / "rust" / "ci" / "stress.py")
    stress = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(stress)
    monkeypatch.chdir(ROOT)
    for selection in (["tests/test_suite_classes.py::test_x"], ["rust/ci/test_ci_budget.py::test_x"]):
        assert "--include-frozen" not in stress.command("pytest", selection, tmp_path, tmp_path), selection


def test_no_test_file_hides_in_a_subdirectory():
    """Only tests/test_*.py is listed; one deeper would escape the list."""
    deeper = sorted(str(p.relative_to(ROOT)) for p in TESTS.rglob("test_*.py") if p.parent != TESTS)
    assert deeper == [], f"move these into tests/ or classify them: {deeper}"


# A test that reads a rust/ file runs in the guards job, since a Rust-only
# batch skips the Python lanes on its pull request and its push.
RUST_PATH = re.compile(r"""["']rust/[^"'\s]*["']|/\s*["']rust["']"""
                       # rust.yml as a workflow path or a quoted name, not
                       # docker-compose.rust.yml (a compose overlay).
                       r"""|^\s*(?:from|import)\s+rust\b|(?:workflows/|["'])rust\.yml\b""", re.M)


def test_every_live_test_of_rust_files_runs_in_guards():
    classes = suite_classes.load()
    jobs = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8"))["jobs"]
    guards = " ".join(step.get("run", "") for step in jobs["guards"]["steps"])
    named = set(re.findall(r"tests/(test_[a-z0-9_]+\.py)", guards))
    readers = {name for name in classes if RUST_PATH.search((TESTS / name).read_text(encoding="utf-8"))}
    assert sorted(readers - named) == [], "add these to ci.yml's guards job: they read rust/ files"
    # They run on a Rust-only batch, push or merge group (scope's rust_only)
    # and on a batch of Rust and documentation (rust_docs), not on every
    # ordinary pull request.
    step = next(s for s in jobs["guards"]["steps"] if s.get("name") == "Live tests that read rust/ files")
    # (and skip on a master push whose merged batch passed guards on the same
    # tree, tests/test_ci_batch_passed.py).
    assert step["if"] == ("${{ (needs.scope.outputs.rust_only == 'true' || needs.scope.outputs.rust_docs == 'true') && "
                          "!contains(fromJSON(needs.scope.outputs.batch_passed || '[]'), 'guards') }}")
    # (Those already in the tree-wide step run on every guards run.)
    # They need the guards job's PostgreSQL, and fail rather than skip without it.
    assert jobs["guards"]["env"]["PSEUDOLIFE_REQUIRE_TEST_POSTGRES"] == "1"
    assert "postgres" in jobs["guards"]["services"]
