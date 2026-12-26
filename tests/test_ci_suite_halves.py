"""The Python suites run in halves side by side; nothing may fall between them.

ci.yml's ``test-half`` runs the full suite and ``test-lite-windows-half`` the
Windows product paths, each as two matrix jobs. ``test`` (a required check)
and ``test-lite-windows`` are gates of a few seconds that keep the names every
reader knows. What must hold: each test runs in exactly one half, a new file
without anybody listing it, and a half that failed, was cancelled, was skipped
or never started turns its gate red. How the Windows lists divide is held by
tests/test_ci_windows_lanes.py, when each job runs by
tests/test_ci_merge_queue.py and tests/test_ci_batch_passed.py.
"""
from __future__ import annotations

import importlib.util
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
CI = ROOT / ".github/workflows/ci.yml"
SCRIPT = ROOT / "ops/ci_tests.sh"
GATES = {"test": "test-half", "test-lite-windows": "test-lite-windows-half"}
posix = pytest.mark.skipif(sys.platform == "win32" or not shutil.which("bash"),
                           reason="ops/ci_tests.sh and the gates run on Linux")


def jobs():
    return yaml.safe_load(CI.read_text(encoding="utf-8"))["jobs"]


def selection(*args):
    """What ops/ci_tests.sh adds to its pytest command for these arguments:
    its own lines up to the first thing it does, then the selection printed."""
    head, found, _ = SCRIPT.read_text(encoding="utf-8").partition("\nmkdir -p ci-results\n")
    assert found, "ops/ci_tests.sh no longer decides the selection before it starts"
    result = subprocess.run(["bash", "-c", head + '\nprintf "%s\\n" ${selection[@]+"${selection[@]}"} "$@"', "ci_tests.sh", *args],
                            capture_output=True, text=True, timeout=30)
    return result.returncode, [line for line in result.stdout.splitlines() if line], result.stderr


@posix
def test_the_second_half_runs_every_file_the_first_does_not():
    # Half 2 is the whole suite (testpaths) less exactly half 1's files, so a
    # new test file runs in it without an entry anywhere.
    assert selection() == (0, [], "")
    code, first, _ = selection("--half", "1")
    assert code == 0 and first and len(first) == len(set(first))
    for path in first:
        assert re.fullmatch(r"tests/test_\w+\.py", path) and (ROOT / path).is_file(), path
    assert selection("--half", "2") == (0, [f"--ignore={path}" for path in first], "")
    assert selection("--half", "2", "-x")[1][-1] == "-x"


@posix
def test_no_file_that_needs_the_runtime_prune_runs_beside_the_batch_tools_tests():
    # test_integrate_script.py starts git processes for a quarter of an hour,
    # and the client's prune gives up when any process is just exiting (issue
    # #2490). A test that reads the prune's result would then fail by chance.
    first = selection("--half", "1")[1]
    assert "tests/test_integrate_script.py" in first
    reads = {f"tests/{path.name}" for path in (ROOT / "tests").glob("test_*.py")
             if '["' + 'pruned"]' in path.read_text(encoding="utf-8")}
    assert "tests/test_installer_native_client.py" in reads
    assert not reads & set(first)


@posix
@pytest.mark.parametrize("args", [("--half",), ("--half", ""), ("--half", "3"), ("--half", "1 2")])
def test_an_unknown_half_is_refused_and_runs_nothing(args):
    code, chosen, error = selection(*args)
    assert code == 2 and chosen == [] and "--half takes 1 or 2" in error


def test_the_selection_reaches_the_one_pytest_command():
    script = SCRIPT.read_text(encoding="utf-8")
    commands = re.findall(r"^    python -m pytest .*?(?<!\\)\n", script, re.M | re.S)
    assert len(commands) == 1 and commands[0].rstrip().endswith('${selection[@]+"${selection[@]}"} "$@"')


@pytest.mark.parametrize("gate, half", GATES.items())
def test_both_halves_run_and_neither_can_fail_unseen(gate, half):
    job = jobs()[half]
    matrix = job["strategy"]["matrix"]
    assert matrix["half"] == [1, 2] and "exclude" not in matrix
    # An include for a third half would add a job of its own.
    assert {entry["half"] for entry in matrix.get("include", [])} <= {1, 2}
    assert job["strategy"]["fail-fast"] is False
    assert job["name"] == f"{gate} half ${{{{ matrix.half }}}}"
    for part in (job, jobs()[gate], *job["steps"], *jobs()[gate]["steps"]):
        assert "continue-on-error" not in part, part.get("name")
    runs = [step["run"] for step in job["steps"] if "ci_tests.sh" in step.get("run", "") or "pytest" in step.get("run", "")]
    assert len(runs) == 1
    assert ("bash ops/ci_tests.sh --half ${{ matrix.half }}" == runs[0].strip()) if half == "test-half" else "${{ matrix.tests }}" in runs[0]
    # Two artifacts of one name in a run are refused by upload-artifact.
    upload, = (step for step in job["steps"] if step.get("uses", "").startswith("actions/upload-artifact@"))
    assert upload["with"]["name"].endswith("-${{ matrix.half }}")


def verdict(gate, result):
    """The exit code of a gate's steps when its halves ended with ``result``."""
    job, half = jobs()[gate], GATES[gate]
    cancelled = "contains(needs.*.result, 'cancelled')"
    for step in job["steps"]:
        condition = step.get("if")
        assert condition in (None, f"${{{{ {cancelled} }}}}", f"${{{{ !{cancelled} }}}}"), condition
        if condition and (result == "cancelled") is condition.startswith("${{ !"):
            continue
        env = {name: value.replace(f"${{{{ needs.{half}.result }}}}", result) for name, value in (step.get("env") or {}).items()}
        assert "${{" not in "".join(env.values()) + step["run"]
        # GitHub's own command for a step without a shell on Linux.
        done = subprocess.run(["bash", "-e", "-c", step["run"]], env={"PATH": "/usr/bin:/bin", **env}, capture_output=True, text=True, timeout=30)
        if done.returncode:
            return done.returncode, done.stdout
    return 0, ""


@posix
@pytest.mark.parametrize("gate", GATES)
def test_a_gate_passes_only_when_both_halves_passed(gate):
    # A matrix job's result is `success` only when every one of its runs is.
    assert jobs()[gate]["needs"] == ["scope", GATES[gate]]
    assert verdict(gate, "success") == (0, "")
    for result in ("failure", "cancelled", "skipped", ""):
        code, _ = verdict(gate, result)
        assert code == 1, (gate, result)
    code, said = verdict(gate, "failure")
    assert f"{gate} half 1" in said and f"{gate} half 2" in said


def test_only_the_required_gate_reports_in_a_cancelled_run():
    # A skipped required check counts as passed, so `test` runs under
    # always(). ops/integrate.py reads one gate that failed at its
    # cancelled-need step as cancelled; a second one failing beside it would
    # count as a real failure and keep the pull request out of a batch.
    always = [name for name, job in jobs().items() if "always()" in str(job.get("if", ""))]
    assert always == ["test"]
    spec = importlib.util.spec_from_file_location("_integrate_for_halves", ROOT / "ops/integrate.py")
    batch = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = batch
    try:
        spec.loader.exec_module(batch)
        workflow = yaml.safe_load(CI.read_text(encoding="utf-8"))
        assert batch._is_gate(workflow["jobs"]["test"])
        names, index = batch._gate_steps(workflow, "test", workflow)
    finally:
        sys.modules.pop(spec.name, None)
    assert names[index] == "A needed job was cancelled" and index == 0
