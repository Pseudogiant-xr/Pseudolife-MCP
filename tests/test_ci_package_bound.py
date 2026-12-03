"""CI's Python lanes install the test tooling only; the tests that still need
the frozen package are listed in rust/ci/package-bound-tests.txt and run in
one step of the Linux test job. These keep the list, the lanes that leave
its tests out and the step that runs them in agreement."""
from __future__ import annotations

import ast
import re
import shlex
from pathlib import Path

import pytest
import yaml

from rust.ci import package_bound

ROOT = Path(__file__).resolve().parents[1]
CI = ROOT / ".github" / "workflows" / "ci.yml"
PACKAGE_STEP = "Package-bound tests until the package is deleted"
# A pip install of the checkout (editable or not) or of torch.
PACKAGE_INSTALL = re.compile(r"\bpip install\b[^\n]*(?:\s-e\s|\s\.(?:\[|\s|$)|\"\.\[|torch==)")


def _jobs() -> dict:
    return yaml.safe_load(CI.read_text(encoding="utf-8"))["jobs"]


def _steps():
    for job_id, job in _jobs().items():
        for step in job.get("steps", []):
            yield job_id, step


def _test_functions(file: str) -> list[str]:
    tree = ast.parse((ROOT / file).read_text(encoding="utf-8"))
    return [node.name for node in tree.body
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith("test")]


LISTED = package_bound.entries()


@pytest.mark.parametrize("entry", LISTED)
def test_each_entry_names_one_test_or_file_that_exists(entry):
    file, _, name = entry.partition("::")
    assert re.fullmatch(r"tests/test_[a-z0-9_]+\.py", file), entry
    assert (ROOT / file).is_file(), f"{entry}: no such file; remove it from the list"
    if name:
        functions = _test_functions(file)
        assert name in functions, f"{entry}: no such test; remove it from the list"
        # --deselect drops every node id that starts with the entry, so a
        # longer name sharing it would be left out of the tooling lanes too.
        shadowed = sorted(other for other in functions if other != name and other.startswith(name))
        assert shadowed == [], f"--deselect {entry} would also leave out {shadowed}"


def test_the_list_names_each_entry_once_and_no_test_of_a_listed_file():
    assert len(LISTED) == len(set(LISTED))
    files = {entry for entry in LISTED if "::" not in entry}
    assert not [entry for entry in LISTED if "::" in entry and entry.partition("::")[0] in files]


def test_leave_out_ignores_a_file_and_deselects_a_test():
    assert package_bound.leave_out(["tests/test_a.py", "tests/test_b.py::test_c"]) == [
        "--ignore", "tests/test_a.py", "--deselect", "tests/test_b.py::test_c"]


def test_an_empty_list_is_refused():
    with pytest.raises(SystemExit, match="lists no test"):
        package_bound.entries("# only a comment\n\n")


def test_only_the_package_bound_step_installs_the_package_or_torch():
    installs = [(job_id, step.get("name")) for job_id, step in _steps()
                if PACKAGE_INSTALL.search(re.sub(r"[`\\]\s*\n\s*", " ", step.get("run", "")))]
    assert installs == [("test", PACKAGE_STEP)]


def test_the_test_job_leaves_them_out_then_runs_exactly_them():
    steps = _jobs()["test"]["steps"]
    names = [step.get("name") for step in steps]
    suite = names.index("Tests (offline + deterministic, 2 xdist workers)")
    assert names.index(PACKAGE_STEP) == suite + 1
    assert steps[suite]["run"] == "bash ops/ci_tests.sh"
    script = (ROOT / "ops" / "ci_tests.sh").read_text(encoding="utf-8")
    assert "python rust/ci/package_bound.py leave-out" in script
    assert '"${package_bound[@]}"' in script
    step = steps[names.index(PACKAGE_STEP)]
    # It runs after a red suite too, and fails (never skips) without the package.
    assert step["if"] == "${{ !cancelled() }}"
    assert "python rust/ci/package_bound.py run" in step["run"]
    assert '-e ".[dev]"' in step["run"] and '"torch==2.13.0"' in step["run"]
    run = step["run"].splitlines()
    # The venv comes first on PATH before anything runs, so a test that
    # starts `python` or `pip` by name gets the package's interpreter.
    path_line = 'export PATH="$RUNNER_TEMP/package-venv/bin:$PATH"'
    assert path_line in run
    assert run.index(path_line) < min(i for i, line in enumerate(run) if "pip install" in line or "pytest" in line)
    pytest_line =('"$venv" -m pytest -q -ra -o faulthandler_timeout=240 '
                   '--junitxml=ci-results/package-bound.xml "${tests[@]}"')
    # The skip check reads the report pytest just wrote, and only after a
    # pass: bash -e has already failed the step on a red pytest.
    assert run[run.index(pytest_line) + 1] == "python rust/ci/package_bound.py no-skips ci-results/package-bound.xml"
    assert step["env"]["PSEUDOLIFE_REQUIRE_TEST_POSTGRES"] == "1"
    assert int(step["timeout-minutes"]) > 0  # tests/test_hang_diagnostics.py sizes it


def _junit(tmp_path, cases: str) -> Path:
    report = tmp_path / "package-bound.xml"
    report.write_text(f'<testsuites><testsuite name="pytest">{cases}</testsuite></testsuites>', encoding="utf-8")
    return report


def test_a_skip_in_the_package_bound_step_fails_it(tmp_path, capsys, monkeypatch):
    monkeypatch.setattr(package_bound, "may_skip", lambda: {"tests/test_a.py::test_other[x]"})
    report = _junit(tmp_path, '<testcase classname="tests.test_a" name="test_ran"/>'
                              '<testcase classname="tests.test_a" name="test_skipped">'
                              '<skipped message="no torch"/></testcase>')
    assert package_bound.skipped(report) == ["tests/test_a.py::test_skipped"]
    assert package_bound.main(["no-skips", str(report)]) == 1
    assert "tests/test_a.py::test_skipped" in capsys.readouterr().err


def test_only_the_named_case_may_skip(tmp_path, monkeypatch):
    """The allowance is the exact node id, parameter included: the other
    parameter of the same test skipping still fails the step."""
    monkeypatch.setattr(package_bound, "may_skip", lambda: {"tests/test_a.py::test_data[one.json]"})
    allowed = _junit(tmp_path, '<testcase classname="tests.test_a" name="test_data[one.json]">'
                               '<skipped message="one.json not present"/></testcase>')
    assert package_bound.main(["no-skips", str(allowed)]) == 0
    other = _junit(tmp_path, '<testcase classname="tests.test_a" name="test_data[two.json]">'
                             '<skipped message="two.json not present"/></testcase>')
    assert package_bound.main(["no-skips", str(other)]) == 1


MAY_SKIP = sorted(package_bound.may_skip())


@pytest.mark.parametrize("node", MAY_SKIP or ["(none)"])
def test_a_case_that_may_skip_is_a_listed_test_that_skips_itself(node):
    if node == "(none)":
        return
    file, _, name = node.partition("::")
    function = name.partition("[")[0]
    assert any(entry in (file, f"{file}::{function}") for entry in LISTED), f"{node} is not package-bound"
    tree = ast.parse((ROOT / file).read_text(encoding="utf-8"))
    defs = [n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == function]
    assert defs, f"{node}: no such test"
    assert "pytest.skip(" in ast.get_source_segment((ROOT / file).read_text(encoding="utf-8"), defs[0]), (
        f"{node} never skips itself; remove it from package-bound-may-skip.txt")


def test_a_package_bound_step_that_ran_everything_passes(tmp_path):
    report = _junit(tmp_path, '<testcase classname="tests.test_a" name="test_ran"/>'
                              '<testcase classname="tests.test_a" name="test_failed"><failure/></testcase>')
    assert package_bound.main(["no-skips", str(report)]) == 0


def test_a_lane_that_names_a_listed_file_deselects_its_listed_tests():
    by_file: dict[str, list[str]] = {}
    for entry in LISTED:
        file, _, name = entry.partition("::")
        by_file.setdefault(file, []).append(name)
    checked = 0
    for job_id, step in _steps():
        if step.get("name") == PACKAGE_STEP or "pytest" not in step.get("run", ""):
            continue
        words = shlex.split(step["run"].replace("\n", " "), posix=True)
        for file, names in by_file.items():
            if file not in words:
                continue  # unnamed, or only some of its other tests by node id
            checked += 1
            assert "" not in names, f"{job_id} / {step.get('name')} runs {file}, which needs the package"
            missing = [f"{file}::{name}" for name in names
                       if not any(words[i] == "--deselect" and words[i + 1] == f"{file}::{name}"
                                  for i in range(len(words) - 1))]
            assert missing == [], f"{job_id} / {step.get('name')} must deselect {missing}"
    # guards' Rust-only step and the Windows lane name such files today.
    assert checked >= 2
