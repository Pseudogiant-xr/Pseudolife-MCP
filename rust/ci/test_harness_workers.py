"""rust/harness_support/workers.py: a run with workers passes only when every test ran."""
import os
from pathlib import Path
import subprocess
import sys

import pytest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

from rust.harness_support import workers  # noqa: E402

CONFTEST = """
import os, pytest
from rust.harness_support import workers

def pytest_configure(config):
    workers.register(config)
    worker = getattr(config, "workerinput", {}).get("workerid")
    if os.environ.get("BREAK") == "start" and worker not in (None, "gw0"):
        raise pytest.UsageError("this worker cannot start")

def pytest_sessionfinish(session):
    worker = getattr(session.config, "workerinput", {}).get("workerid")
    if os.environ.get("BREAK") == "end" and worker == "gw1":
        os._exit(3)
"""
TESTS = """
import os, pytest

@pytest.mark.parametrize("n", range(6))
def test_it(n):
    if os.environ.get("BREAK") == "test" and n == 4:
        os._exit(3)
    assert not (os.environ.get("BREAK") == "fail" and n == 4)
"""


@pytest.mark.parametrize("broken, code, says", [
    ("", 0, "12 passed"),
    # xdist alone ends this one with exit 0 and "no tests ran".
    ("start", workers.INCOMPLETE, "INCOMPLETE RUN: 12 of 12 collected tests never ran"),
    # And this one with exit 0 and "12 passed".
    ("end", workers.INCOMPLETE, "INCOMPLETE RUN: worker gw1"),
    # A test that takes its worker down is a failure with a name.
    ("test", 1, "crashed while running"),
    ("fail", 1, "FAILED test_a.py::test_it[4]"),
])
def test_only_a_run_of_every_test_passes(tmp_path, broken, code, says):
    (tmp_path / "conftest.py").write_text(CONFTEST, encoding="utf-8")
    for name in ("test_a.py", "test_b.py"):
        (tmp_path / name).write_text(TESTS, encoding="utf-8")
    env = {key: value for key, value in os.environ.items() if not key.startswith("PYTEST_")}
    env.update(PYTHONPATH=str(ROOT), BREAK=broken)
    run = subprocess.run([sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "-n", "2",
                          "--dist", "loadfile", "."], cwd=tmp_path, env=env, capture_output=True, text=True,
                         timeout=300)
    assert run.returncode == code, run.stdout + run.stderr
    assert says in run.stdout, run.stdout


def test_the_harness_folder_watches_its_workers():
    assert "workers.register(config)" in (ROOT / "rust/conftest.py").read_text(encoding="utf-8")


def test_only_the_named_files_are_split_among_workers():
    assert all((ROOT / file).is_file() for file in workers.SPLIT_FILES)
    split = "rust/ci/test_workflow.py::test_a_gate[push-false]"
    assert workers.work_unit(split) == split
    # A database file's tests share a bank or a container, so it stays whole.
    whole = "rust/daemon/harness/board/test_boundary.py::TestBoundary::test_x"
    assert workers.work_unit(whole) == "rust/daemon/harness/board/test_boundary.py"


def test_a_run_without_workers_is_left_alone():
    watch = workers.Workers()
    watch.pytest_runtest_logfinish("test_a.py::test_x", None)
    assert watch.problems() == []
