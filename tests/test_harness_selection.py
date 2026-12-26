"""Batch-head workflow selection uses data, never candidate imports or commands."""
import json
from pathlib import Path
import subprocess

import pytest
import yaml

from ops import harness_selection as selection


@pytest.fixture
def tree():
    return {
        selection.WORKFLOW: yaml.safe_dump({"jobs": {
            "rust": {"steps": [{"run": "python -m pytest -q rust/test_base.py"}]},
            "parity-checks": {"steps": [{"run": "python -m pytest -q rust/test_extra.py rust/test_native.py"}]},
        }}),
        "ops/integrate.py": 'RUST_HARNESS = ("rust/test_base.py", "rust/ci")\n',
        selection.CLASSIFICATION: json.dumps({"schema": 1, "files": {
            "rust/test_extra.py": {"kind": "unit", "reason": "mocked calls"},
            "rust/test_native.py": {"kind": "native", "reason": "built candidate"},
        }}),
        "rust/test_base.py": "def test_base(): pass\n",
        "rust/test_extra.py": "def test_extra(): pass\n",
        "rust/test_native.py": "def test_native(): pass\n",
        "rust/ci/test_guard.py": "def test_guard(): pass\n",
    }


def recipe(tree):
    return selection.recipe(tree.__getitem__, tuple(tree))


def workflow(tree, job, command):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"].setdefault(job, {"steps": []})["steps"].append({"run": command})
    tree[selection.WORKFLOW] = yaml.safe_dump(value)


@pytest.mark.parametrize("job,profile", [("rust", "debug"), ("candidate", "release")])
def test_real_workflow_accepts_windows_import_guard_and_refuses_unclassified_sibling(job, profile):
    root = Path(__file__).resolve().parents[1]
    paths = subprocess.check_output(["git", "ls-files", "-z"], cwd=root, encoding="utf-8").rstrip("\0").split("\0")

    def read(path):
        return (root / path).read_text(encoding="utf-8")

    assert "rust/ci" in selection.recipe(read, paths).commands[0].paths

    candidate = yaml.safe_load(read(selection.WORKFLOW))
    guard, = (step for step in candidate["jobs"][job]["steps"]
              if "from rust.ci.windows_imports import" in step.get("run", ""))
    assert f"rust/target/{profile}/pseudolife-stdio.exe" in guard["run"]
    candidate["jobs"][job]["steps"].append({
        "name": "Unclassified import guard sibling",
        "working-directory": ".",
        "run": "python rust/ci/windows_imports_sibling.py",
    })

    def read_with_sibling(path):
        return yaml.safe_dump(candidate) if path == selection.WORKFLOW else read(path)

    with pytest.raises(selection.SelectionError, match=f"{job}.*unclassified.*windows_imports_sibling"):
        selection.recipe(read_with_sibling, paths)

    candidate["jobs"][job]["steps"].pop()
    guard["run"] += "check_windows_imports(Path('other.exe').read_bytes())\n"
    with pytest.raises(selection.SelectionError, match=f"{job}.*unclassified Windows DLL import guard"):
        selection.recipe(read_with_sibling, paths)


def test_the_reader_takes_the_rust_checks_in_one_job_and_in_two():
    """The batch that splits the job is built with master's reader, and a
    revert is read by the reader of the split: both layouts of the real
    workflow select the same tests."""
    root = Path(__file__).resolve().parents[1]
    paths = subprocess.check_output(["git", "ls-files", "-z"], cwd=root, encoding="utf-8").rstrip("\0").split("\0")

    def recipe_of(value):
        return selection.recipe(lambda path: yaml.safe_dump(value) if path == selection.WORKFLOW
                                else (root / path).read_text(encoding="utf-8"), paths).record()

    real, one, two = (yaml.safe_load((root / selection.WORKFLOW).read_text(encoding="utf-8")) for _ in range(3))
    jobs = one["jobs"]
    jobs["rust"]["steps"] += jobs.pop("rust-lint", {"steps": []})["steps"]
    # The lint half gets every step that runs the repository's Python.
    moved = [step for step in jobs["rust"]["steps"] if "python" in step.get("run", "")
             and "pr_precheck" not in step["run"] and "windows_imports" not in step["run"]]
    assert sum("-m pytest" in step["run"] for step in moved) >= 3
    two["jobs"]["rust-lint"] = {**jobs["rust"], "steps": moved}
    two["jobs"]["rust"]["steps"] = [step for step in jobs["rust"]["steps"] if step not in moved]
    assert recipe_of(one) == recipe_of(two) == recipe_of(real)

    two["jobs"]["rust-lint"]["steps"].append({"working-directory": ".", "run": "python rust/ci/unknown.py"})
    with pytest.raises(selection.SelectionError, match="rust-lint.*unclassified"):
        recipe_of(two)


def test_recipe_adds_candidate_free_parity_but_keeps_native_cases_in_their_lane(tree):
    result = recipe(tree)
    assert result.commands == (selection.Command("pytest", (
        "rust/ci", "rust/test_base.py", "rust/test_extra.py")),)
    assert result.record()[0]["paths"] == list(result.commands[0].paths)
    assert "--require-databases" in result.display()


def test_docs_scope_module_is_allowed_only_in_scope(tree):
    command = "python3 -m rust.ci.docs_scope rust"
    expected = recipe(tree).commands
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"]["scope"] = {"steps": [{"run": command}]}
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    assert recipe(tree).commands == expected

    workflow(tree, "parity-checks", command)
    with pytest.raises(selection.SelectionError, match="parity-checks.*rust\\.ci\\.docs_scope"):
        recipe(tree)


DEPINFO = "python ops/codeql_depinfo.py --cwd rust --expect pseudolife-stdio -- cargo build --locked -p pseudolife-stdio"


def _rust_default_job(tree, job, step):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"].setdefault(job, {"steps": []})["defaults"] = {"run": {"working-directory": "rust"}}
    for existing in value["jobs"][job]["steps"]:
        existing["working-directory"] = "."
    value["jobs"][job]["steps"].append(step)
    tree[selection.WORKFLOW] = yaml.safe_dump(value)


@pytest.mark.parametrize("job", ["rust", "rust-lint", "candidate", "candidate-harness", "stress-candidate",
                                 "stress-candidate-harness"])
def test_the_depinfo_check_runs_from_a_root_step_in_the_compiling_jobs(tree, job):
    # It reruns the job's own compile, so it adds no test to the selection.
    expected = recipe(tree).commands
    _rust_default_job(tree, job, {"working-directory": ".", "run": DEPINFO})
    assert recipe(tree).commands == expected


@pytest.mark.parametrize("job", ["rust", "candidate"])
def test_the_depinfo_check_from_the_rust_directory_refuses(tree, job):
    _rust_default_job(tree, job, {"run": DEPINFO.replace("ops/", "../ops/")})
    with pytest.raises(selection.SelectionError, match="explicit repository root"):
        recipe(tree)


@pytest.mark.parametrize("job, command, match", [
    ("parity-pool", DEPINFO, "unclassified Rust script"),
    ("fixtures", DEPINFO, "unclassified Rust script"),
    ("rust", "python ops/codeql_depinfo.py --cwd rust --expect x -- cargo test", "rerun of a cargo check"),
    ("rust-lint", "python ops/codeql_depinfo.py --cwd rust --expect x -- cargo test", "rerun of a cargo check"),
    ("candidate", "python ops/codeql_depinfo.py --cwd rust --expect x -- cargo nextest run",
     "rerun of a cargo check"),
    ("candidate", "python ops/codeql_depinfo.py --cwd rust --expect x", "rerun of a cargo check"),
])
def test_the_depinfo_check_is_classified_only_as_a_compile_rerun_in_its_jobs(tree, job, command, match):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"].setdefault(job, {"steps": []})["steps"].append({"run": command})
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    with pytest.raises(selection.SelectionError, match=match):
        recipe(tree)


def test_a_batch_head_with_an_unlisted_rust_job_path_refuses(tree):
    workflow(tree, "rust", "python -m pytest -q rust/test_new.py")
    with pytest.raises(selection.SelectionError, match="RUST_HARNESS omits.*rust/test_new.py"):
        recipe(tree)


def test_reading_candidate_source_does_not_execute_it(tree):
    tree["ops/integrate.py"] += "raise AssertionError('candidate executed')\n"
    assert recipe(tree).commands[0].paths


@pytest.mark.parametrize("source", ["jobs: [", "{}", "jobs: {rust: {steps: null}}"])
def test_unreadable_workflow_refuses(tree, source):
    tree[selection.WORKFLOW] = source
    with pytest.raises(selection.SelectionError):
        recipe(tree)


@pytest.mark.parametrize("command", [
    "python -m pytest -q rust/test_unknown.py",
    "python rust/new_harness.py --unit",
    "python -m unknown_unit_runner rust/test_extra.py",
    "uv run python rust/test_extra.py",
    "& python rust/test_extra.py",
])
def test_unknown_parity_commands_or_classifications_refuse(tree, command):
    workflow(tree, "parity-checks", command)
    with pytest.raises(selection.SelectionError):
        recipe(tree)


@pytest.mark.parametrize("job,command", [
    ("parity-checks", "& $python rust/test_extra.py"),
    ("parity-checks", "& $python -m unittest rust/test_extra.py"),
    ("parity-checks", "py rust/test_extra.py"),
    ("parity-checks", "py -m unittest rust/test_extra.py"),
    ("rust", "python rust/test_extra.py"),
    ("rust", "python -m unittest rust/test_extra.py"),
    ("rust-lint", "python rust/test_extra.py"),
    ("rust-lint", "python -m unittest rust/test_extra.py"),
    ("new-job", "python -m pytest rust/test_extra.py"),
    ("new-job", "python rust/test_extra.py"),
    ("new-job", "& $python rust/test_extra.py"),
    ("new-job", "python -m unittest discover"),
])
def test_every_job_refuses_an_unclassified_test_line_with_its_location(tree, job, command):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"].setdefault(job, {"steps": []})["steps"].append(
        {"name": "Unclassified test command", "run": "# setup\n" + command})
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    with pytest.raises(selection.SelectionError) as error:
        recipe(tree)
    message = str(error.value)
    assert job in message and "Unclassified test command" in message and "line 2" in message


def test_an_action_cannot_hide_a_rust_test_command(tree):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"]["new-job"] = {"steps": [{"name": "Delegated test", "uses": "./.github/actions/tests",
        "with": {"script": "python -m pytest rust/test_extra.py"}}]}
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    with pytest.raises(selection.SelectionError) as error:
        recipe(tree)
    assert all(word in str(error.value) for word in ("new-job", "Delegated test", "line 1", "uses"))


@pytest.mark.parametrize("command", [
    "python -m pip install pytest;python -m pytest rust/test_hidden.py",
    "python -m pip install pytest&&python -m pytest rust/test_hidden.py",
    "python -m pip install pytest||python -m pytest rust/test_hidden.py",
    "python -m pip install pytest|python -m pytest rust/test_hidden.py",
    "python -m pip install pytest&python -m pytest rust/test_hidden.py",
    "python rust/daemon/harness/run.py golden;python rust/test_hidden.py",
    "python rust/ci/pr_precheck.py --github-output out;python rust/test_hidden.py",
    "cd rust;python daemon/harness/test_hidden.py",
    "cd rust;& $python daemon/harness/test_hidden.py",
])
def test_glued_shell_operators_cannot_hide_another_command(tree, command):
    job = "rust" if "pr_precheck" in command else "parity-checks"
    workflow(tree, job, command)
    with pytest.raises(selection.SelectionError, match="compound"):
        recipe(tree)


@pytest.mark.parametrize("continuation", ["\\", "`"])
def test_comment_continuation_does_not_swallow_the_next_command(tree, continuation):
    workflow(tree, "rust", "# ignored " + continuation + "\npython -m pytest rust/test_hidden.py")
    with pytest.raises(selection.SelectionError, match="omits.*rust/test_hidden.py"):
        recipe(tree)


@pytest.mark.parametrize("job", ["rust", "candidate", "candidate-harness"])
@pytest.mark.parametrize("command", ["python daemon/harness/test_new.py", "python -m pytest daemon/harness/test_new.py"])
def test_job_working_directory_cannot_hide_a_relative_script(tree, job, command):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"].setdefault(job, {"steps": []}).update({"defaults": {"run": {"working-directory": "rust"}}})
    value["jobs"][job]["steps"].append({"run": command})
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    with pytest.raises(selection.SelectionError):
        recipe(tree)


@pytest.mark.parametrize("prefix", ["cd rust\n", "Set-Location rust\n", ""])
def test_step_working_directory_cannot_change_a_claimed_root_selection(tree, prefix):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"]["rust"]["steps"].append({"working-directory": "rust" if not prefix else ".",
        "run": prefix + "python -m pytest rust/test_base.py"})
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    with pytest.raises(selection.SelectionError, match="working.directory"):
        recipe(tree)


@pytest.mark.parametrize("argument", ["$env:X", "${{ matrix.f }}", "$X", "${X}"])
def test_nonliteral_python_script_arguments_refuse(tree, argument):
    workflow(tree, "rust", "python " + argument)
    with pytest.raises(selection.SelectionError):
        recipe(tree)


@pytest.mark.parametrize("command", ["bash rust/run-new.sh", "pwsh -File rust/run-new.ps1", "./rust/run-new.sh",
    "& ./rust/run-new.ps1", "sh daemon/run-new.sh", "./rust/run-new.PS1"])
def test_unknown_shell_wrappers_refuse(tree, command):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"]["candidate"] = {"defaults": {"run": {"working-directory": "rust"}}, "steps": [{"run": command}]}
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    with pytest.raises(selection.SelectionError):
        recipe(tree)


@pytest.mark.parametrize("defaults", [None, {"run": []}])
def test_malformed_working_directory_defaults_are_a_reader_refusal(tree, defaults):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"]["rust"]["defaults"] = defaults
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    with pytest.raises(selection.SelectionError, match="working.directory"):
        recipe(tree)


def test_non_test_python_source_with_unbalanced_shell_quotes_is_skipped(tree):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"]["new-job"] = {"steps": [{"shell": "python", "run": "text = '''don't'''"}]}
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    assert recipe(tree).commands


def test_unparseable_test_command_still_refuses(tree):
    workflow(tree, "rust", 'python -m pytest "rust/test_hidden.py')
    with pytest.raises(selection.SelectionError, match="cannot parse"):
        recipe(tree)


def test_root_step_override_and_quoted_package_markers_remain_supported(tree):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"]["rust"]["defaults"] = {"run": {"working-directory": "rust"}}
    for step in value["jobs"]["rust"]["steps"]:
        step["working-directory"] = "."
    value["jobs"]["rust"]["steps"].append({"run": 'python -m pip install "pytest; python_version>=3.11"'})
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    assert recipe(tree).commands


def test_known_parity_report_redirection_is_not_a_compound_command(tree):
    workflow(tree, "parity-checks", "python -m pytest rust/test_native.py -k witness > $log 2>&1")
    assert recipe(tree).commands


@pytest.mark.parametrize("job", ["scope", "candidate", "stress", "daemon-image"])
def test_non_selection_jobs_cannot_gain_a_direct_rust_test_line(tree, job):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"][job] = {"steps": [{"name": "Unexpected tests", "run": "python -m pytest rust/test_extra.py"}]}
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    with pytest.raises(selection.SelectionError, match=job):
        recipe(tree)


@pytest.mark.parametrize("launcher", ["python", "python3", "pytest"])
def test_literal_pytest_launchers_are_supported(tree, launcher):
    command = launcher + (" -m pytest" if launcher != "pytest" else "")
    workflow(tree, "rust", command + " rust/test_base.py")
    assert "rust/test_base.py" in recipe(tree).commands[0].paths


@pytest.mark.parametrize("command", [
    "python -m pytest rust/test_base.py -k base",
    "python -m pytest rust/test_base.py --deselect=rust/test_base.py::test_base",
    "python -m pytest rust/test_base.py --ignore rust/test_other.py",
])
@pytest.mark.parametrize("job", ["rust", "rust-lint"])
def test_a_filtered_rust_job_cannot_claim_the_entire_file(tree, job, command):
    workflow(tree, job, command)
    with pytest.raises(selection.SelectionError, match="filtered"):
        recipe(tree)


@pytest.mark.parametrize("job", ["rust", "parity-checks"])
def test_unknown_pytest_launchers_refuse_but_installing_pytest_is_allowed(tree, job):
    workflow(tree, job, "python -m pip install pytest pyyaml")
    assert recipe(tree).commands
    workflow(tree, job, "uv run python -m pytest rust/test_base.py")
    with pytest.raises(selection.SelectionError, match="unsupported pytest launcher"):
        recipe(tree)


@pytest.mark.parametrize("option", ["--lf", "--deselect=rust/test_extra.py::test_extra", "--ignore-glob=*.py"])
def test_unclassified_pytest_filters_cannot_narrow_parity_units(tree, option):
    workflow(tree, "parity-checks", "python -m pytest rust/test_extra.py " + option)
    with pytest.raises(selection.SelectionError):
        recipe(tree)


@pytest.mark.parametrize("arguments", ["$env:EXTRA_TESTS", "${EXTRA_TESTS}",
    "tests/test_outside_rust.py", "&& python rust/new_harness.py", "--junitxml", "-p"])
def test_unreadable_or_unclassified_pytest_arguments_refuse(tree, arguments):
    workflow(tree, "rust", "python -m pytest rust/test_base.py " + arguments)
    with pytest.raises(selection.SelectionError):
        recipe(tree)


def test_controller_reads_the_requested_immutable_head_instead_of_its_own_list(tree, monkeypatch):
    from ops import integrate

    head = "a" * 40
    reads = []
    def source(rev, path):
        reads.append((rev, path))
        return tree.get(path)
    monkeypatch.setattr(integrate, "_budget_text", source)
    monkeypatch.setattr(integrate, "_out", lambda *args: "\n".join(tree))
    monkeypatch.setattr(integrate, "RUST_HARNESS", ("rust/test_wrong_checkout.py",))
    integrate._harness_recipe.cache_clear()
    try:
        result = integrate._harness_recipe(head)
        assert "rust/test_extra.py" in result.commands[0].paths
        assert "rust/test_wrong_checkout.py" not in result.commands[0].paths
        assert reads and all(rev == head for rev, _ in reads)
        assert (head, selection.WORKFLOW) in reads
    finally:
        integrate._harness_recipe.cache_clear()


def test_known_native_only_filtered_mutation_command_stays_in_its_lane(tree):
    workflow(tree, "parity-checks", "python -m pytest rust/test_native.py -k witness")
    assert recipe(tree).commands[0].paths
    workflow(tree, "parity-checks", "python -m pytest rust/test_extra.py -k witness")
    with pytest.raises(selection.SelectionError, match="filtered"):
        recipe(tree)


@pytest.mark.parametrize("kind", ["unit_tests", "native_tests"])
def test_mixed_file_selects_only_its_candidate_free_nodes(tree, kind):
    value = json.loads(tree[selection.CLASSIFICATION])
    value["files"]["rust/test_extra.py"] = {"kind": "mixed", "reason": "separate native proof",
        kind: ["test_extra"] if kind == "unit_tests" else ["test_native"]}
    tree[selection.CLASSIFICATION] = json.dumps(value)
    tree["rust/test_extra.py"] += "def test_native(): pass\n"
    assert "rust/test_extra.py::test_extra" in recipe(tree).commands[0].paths
    assert "rust/test_extra.py::test_native" not in recipe(tree).commands[0].paths


def test_stale_mixed_selector_refuses_instead_of_losing_coverage(tree):
    value = json.loads(tree[selection.CLASSIFICATION])
    value["files"]["rust/test_extra.py"] = {"kind": "mixed", "reason": "fixture",
        "unit_tests": ["test_missing"]}
    tree[selection.CLASSIFICATION] = json.dumps(value)
    with pytest.raises(selection.SelectionError, match="missing tests"):
        recipe(tree)


def test_unittest_discovery_is_read_from_the_delegating_wrapper_at_the_head(tree):
    wrapper = "rust/daemon/harness/startup_ci.py"
    tree[wrapper] = '''
checks = [[sys.executable, "-m", "unittest", "discover", "-s", str(HERE), "-p", "test_startup_*.py"]]
'''
    workflow(tree, "parity-checks", "python " + wrapper + " --no-build")
    file = "rust/daemon/harness/test_startup_fidelity.py"
    tree[file] = "class Fixture: pass\n"
    value = json.loads(tree[selection.CLASSIFICATION])
    value["files"][file] = {"kind": "unit", "reason": "mocked startup"}
    tree[selection.CLASSIFICATION] = json.dumps(value)
    command, = recipe(tree).commands[1:]
    assert command.runner == "unittest-discover"
    assert command.paths == (file,)
    assert command.start == "rust/daemon/harness"
    assert command.pattern == "test_startup_*.py"
    assert "python -m unittest discover" in recipe(tree).display()
    tree[wrapper] = "checks = unknown_commands()\n"
    with pytest.raises(selection.SelectionError, match="no readable unittest"):
        recipe(tree)


def test_direct_unittest_files_keep_their_original_runner(tree):
    workflow(tree, "parity-checks", "python rust/test_extra.py")
    assert selection.Command("unittest-file", ("rust/test_extra.py",)) in recipe(tree).commands


@pytest.mark.parametrize("arguments", ["--unknown-option", "SomeOtherTest", "--help"])
def test_direct_unittest_arguments_cannot_be_silently_discarded(tree, arguments):
    workflow(tree, "parity-checks", "python rust/test_extra.py " + arguments)
    with pytest.raises(selection.SelectionError, match="unittest arguments"):
        recipe(tree)


def test_unit_fixture_dependencies_use_the_batch_workflows_exact_pins(tree):
    value = json.loads(tree[selection.CLASSIFICATION])
    value["files"]["rust/test_extra.py"]["requirements"] = ["onnx"]
    tree[selection.CLASSIFICATION] = json.dumps(value)
    workflow(tree, "parity-checks", 'python -m pip install "onnx==1.22.0" "onnxruntime==1.27.0"')
    result = recipe(tree)
    assert result.requirements == ("onnx==1.22.0",)
    assert result.record()[0]["requirements"] == ["onnx==1.22.0"]
    tree[selection.WORKFLOW] = tree[selection.WORKFLOW].replace("onnx==1.22.0", "onnx==1.23.0")
    assert recipe(tree).requirements == ("onnx==1.23.0",)


@pytest.mark.parametrize("command", ["", "python -m pip install onnx>=1.22",
    "python -m pip install onnx==1.22.0 onnx==1.23.0"])
def test_a_fixture_dependency_without_one_exact_workflow_pin_refuses(tree, command):
    value = json.loads(tree[selection.CLASSIFICATION])
    value["files"]["rust/test_extra.py"]["requirements"] = ["onnx"]
    tree[selection.CLASSIFICATION] = json.dumps(value)
    workflow(tree, "parity-checks", command)
    with pytest.raises(selection.SelectionError, match="exact workflow pin"):
        recipe(tree)


ONNX_FIXTURE = "rust/ci/requirements-onnx-fixture.txt"
HASH = "--hash=sha256:" + "0" * 64


def onnx_unit(tree):
    value = json.loads(tree[selection.CLASSIFICATION])
    value["files"]["rust/test_extra.py"]["requirements"] = ["onnx"]
    tree[selection.CLASSIFICATION] = json.dumps(value)


def test_unit_fixture_dependencies_read_the_pins_of_a_hashed_requirement_file(tree):
    onnx_unit(tree)
    tree[ONNX_FIXTURE] = (f"# fixture pins\nonnx==1.22.0 \\\n    {HASH}\n"
                          f'onnxruntime==1.27.0 ; python_version >= "3.10" \\\n    {HASH}\n')
    workflow(tree, "parity-checks", f"python -m pip install --require-hashes -r {ONNX_FIXTURE}")
    result = recipe(tree)
    assert result.requirements == ("onnx==1.22.0",)
    tree[ONNX_FIXTURE] = tree[ONNX_FIXTURE].replace("onnx==1.22.0", "onnx==1.23.0")
    assert recipe(tree).requirements == ("onnx==1.23.0",)


@pytest.mark.parametrize("spelling", [f"-r {ONNX_FIXTURE}", f"-r{ONNX_FIXTURE}", f"--requirement {ONNX_FIXTURE}",
                                      f"--requirement={ONNX_FIXTURE}"])
def test_every_requirement_file_spelling_is_read(tree, spelling):
    onnx_unit(tree)
    tree[ONNX_FIXTURE] = f"onnx==1.22.0 \\\n    {HASH}\n"
    workflow(tree, "parity-checks", f"python -m pip install --require-hashes {spelling}")
    assert recipe(tree).requirements == ("onnx==1.22.0",)


def test_a_requirement_file_the_head_lacks_refuses_and_names_it(tree):
    onnx_unit(tree)
    workflow(tree, "parity-checks", f"python -m pip install --require-hashes -r {ONNX_FIXTURE}")
    with pytest.raises(selection.SelectionError, match="installs rust/ci/requirements-onnx-fixture.txt, which the batch head lacks"):
        recipe(tree)


def test_parity_jobs_that_install_two_versions_refuse(tree):
    onnx_unit(tree)
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"]["parity-selfhosted"] = {"steps": [{"run": 'python -m pip install "onnx==1.23.0"'}]}
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    workflow(tree, "parity-checks", 'python -m pip install "onnx==1.22.0"')
    with pytest.raises(selection.SelectionError, match=r"found 2: onnx==1.22.0, onnx==1.23.0"):
        recipe(tree)


def test_one_install_that_pins_a_fixture_dependency_twice_refuses(tree):
    onnx_unit(tree)
    tree[ONNX_FIXTURE] = f"onnx==1.22.0 \\\n    {HASH}\n"
    workflow(tree, "parity-checks", f'python -m pip install --require-hashes -r {ONNX_FIXTURE} "onnx==1.23.0"')
    with pytest.raises(selection.SelectionError, match="one exact workflow pin per install"):
        recipe(tree)


@pytest.mark.parametrize("line", ["onnx==1.22.*", "onnx>=1.22", 'onnx==1.22.0 ; python_version >= "3.10"',
                                  "onnx===1.22.0", "onnx @ onnx-source", "onnx"])
def test_a_fixture_dependency_pinned_inexactly_or_conditionally_refuses(tree, line):
    onnx_unit(tree)
    tree[ONNX_FIXTURE] = f"{line} \\\n    {HASH}\n"
    workflow(tree, "parity-checks", f"python -m pip install --require-hashes -r {ONNX_FIXTURE}")
    with pytest.raises(selection.SelectionError, match="exact workflow pin"):
        recipe(tree)
    tree.pop(ONNX_FIXTURE)
    tree[selection.WORKFLOW] = tree[selection.WORKFLOW].replace(f"--require-hashes -r {ONNX_FIXTURE}", "'" + line.replace("'", "") + "'")
    with pytest.raises(selection.SelectionError, match="exact workflow pin"):
        recipe(tree)


def test_a_conditional_pin_of_another_package_is_not_read(tree):
    onnx_unit(tree)
    tree[ONNX_FIXTURE] = (f"onnx==1.22.0 \\\n    {HASH}\n"
                          f'onnxruntime==1.27.0 ; python_version >= "3.10" \\\n    {HASH}\n')
    workflow(tree, "parity-checks", f"python -m pip install --require-hashes -r {ONNX_FIXTURE}")
    assert recipe(tree).requirements == ("onnx==1.22.0",)


def test_project_names_are_compared_as_pip_normalises_them(tree):
    value = json.loads(tree[selection.CLASSIFICATION])
    value["files"]["rust/test_extra.py"]["requirements"] = ["typing_extensions"]
    tree[selection.CLASSIFICATION] = json.dumps(value)
    tree[ONNX_FIXTURE] = f"Typing.Extensions==4.16.0 \\\n    {HASH}\n"
    workflow(tree, "parity-checks", f"python -m pip install --require-hashes -r {ONNX_FIXTURE}")
    assert recipe(tree).requirements == ("typing_extensions==4.16.0",)


def test_a_nested_requirement_file_is_followed_relative_to_its_parent(tree):
    onnx_unit(tree)
    tree["rust/ci/requirements-outer.txt"] = "-r fixture/inner.txt\n"
    tree["rust/ci/fixture/inner.txt"] = f"onnx==1.22.0 \\\n    {HASH}\n"
    workflow(tree, "parity-checks", "python -m pip install --require-hashes -r rust/ci/requirements-outer.txt")
    assert recipe(tree).requirements == ("onnx==1.22.0",)
    tree.pop("rust/ci/fixture/inner.txt")
    with pytest.raises(selection.SelectionError, match="installs rust/ci/fixture/inner.txt, which the batch head lacks"):
        recipe(tree)


@pytest.mark.parametrize("line,error", [("-c constraints.txt", "unclassified option line"),
                                        ("-e .", "unclassified option line"),
                                        ("-r requirements-onnx-fixture.txt", "includes itself")])
def test_a_requirement_file_option_line_not_classified_refuses(tree, line, error):
    onnx_unit(tree)
    tree[ONNX_FIXTURE] = f"{line}\nonnx==1.22.0 \\\n    {HASH}\n"
    workflow(tree, "parity-checks", f"python -m pip install --require-hashes -r {ONNX_FIXTURE}")
    with pytest.raises(selection.SelectionError, match=error):
        recipe(tree)


@pytest.mark.parametrize("arguments,error", [
    ("-r", "names no requirement file"),
    ("--requirement=", "names no file"),
    ("-r rust/ci", "lacks as a file"),
    ("-r /etc/requirements.txt", "not a literal relative path"),
    ("-r ../outside.txt", "outside the repository"),
    ("-r rust/ci/$NAME.txt", "not a literal relative path"),
    ("-c rust/ci/constraints.txt", "unclassified pip option '-c'"),
    ("--log '-run.log' onnx==1.22.0", "unclassified pip option '--log'"),
    (f"-qr {ONNX_FIXTURE}", "unclassified pip option '-qr'"),
])
def test_a_requirement_option_pip_would_read_differently_refuses(tree, arguments, error):
    onnx_unit(tree)
    tree[ONNX_FIXTURE] = f"onnx==1.22.0 \\\n    {HASH}\n"
    workflow(tree, "parity-checks", f"python -m pip install {arguments}")
    with pytest.raises(selection.SelectionError, match=error):
        recipe(tree)


def test_a_requirement_named_only_in_a_trailing_comment_is_not_read(tree):
    onnx_unit(tree)
    tree[ONNX_FIXTURE] = f"onnx==1.22.0 \\\n    {HASH}\n"
    workflow(tree, "parity-checks", f"python -m pip install -r {ONNX_FIXTURE} # -r rust/ci/old.txt onnx==1.0")
    assert recipe(tree).requirements == ("onnx==1.22.0",)


def test_a_requirement_file_is_resolved_from_the_steps_working_directory(tree):
    onnx_unit(tree)
    tree[ONNX_FIXTURE] = f"onnx==1.22.0 \\\n    {HASH}\n"
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"]["parity-checks"]["steps"].append({
        "working-directory": "rust", "run": "python -m pip install -r ci/requirements-onnx-fixture.txt"})
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    assert recipe(tree).requirements == ("onnx==1.22.0",)
    value["jobs"]["parity-checks"]["steps"][-1] = {
        "run": "cd rust\npython -m pip install -r ci/requirements-onnx-fixture.txt"}
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    with pytest.raises(selection.SelectionError, match="after cd or Set-Location"):
        recipe(tree)


@pytest.mark.parametrize("command", ["pip install onnx==1.30.0", "pip3 install onnx==1.30.0",
                                     "python -m pip uninstall -y onnx", "py -m pip install onnx==1.30.0"])
def test_a_pip_call_the_reader_cannot_order_refuses(tree, command):
    onnx_unit(tree)
    workflow(tree, "parity-checks", 'python -m pip install "onnx==1.22.0"')
    workflow(tree, "parity-checks", command)
    with pytest.raises(selection.SelectionError, match="unsupported pip call|unsupported Python launcher|unclassified Rust script"):
        recipe(tree)


def test_two_requirement_files_that_pin_a_fixture_package_differently_refuse(tree):
    """requirements-harness.txt pins onnxruntime 1.32.0 and the fixture file
    1.27.0. If a fixture ever needed onnxruntime the reader would refuse,
    because it cannot tell which install the fixture runs after."""
    value = json.loads(tree[selection.CLASSIFICATION])
    value["files"]["rust/test_extra.py"]["requirements"] = ["onnxruntime"]
    tree[selection.CLASSIFICATION] = json.dumps(value)
    tree["rust/ci/requirements-harness.txt"] = "onnxruntime==1.32.0\n"
    tree[ONNX_FIXTURE] = f"onnxruntime==1.27.0 \\\n    {HASH}\n"
    workflow(tree, "parity-checks", "python -m pip install -r rust/ci/requirements-harness.txt")
    workflow(tree, "parity-checks", f"python -m pip install --require-hashes -r {ONNX_FIXTURE}")
    with pytest.raises(selection.SelectionError, match=r"found 2: onnxruntime==1.27.0, onnxruntime==1.32.0"):
        recipe(tree)


def test_an_unhashed_install_after_the_hashed_one_at_another_version_refuses(tree):
    onnx_unit(tree)
    tree[ONNX_FIXTURE] = f"onnx==1.22.0 \\\n    {HASH}\n"
    tree["rust/ci/requirements-harness.txt"] = "onnx==1.23.0\n"
    workflow(tree, "parity-checks", f"python -m pip install --require-hashes -r {ONNX_FIXTURE}")
    workflow(tree, "parity-checks", "python -m pip install -r rust/ci/requirements-harness.txt")
    with pytest.raises(selection.SelectionError, match=r"found 2: onnx==1.22.0, onnx==1.23.0"):
        recipe(tree)


def test_an_inline_pin_and_a_requirement_file_pin_at_two_versions_refuse(tree):
    onnx_unit(tree)
    tree[ONNX_FIXTURE] = f"onnx==1.22.0 \\\n    {HASH}\n"
    workflow(tree, "parity-checks", f"python -m pip install --require-hashes -r {ONNX_FIXTURE}")
    workflow(tree, "parity-checks", 'python -m pip install "onnx==1.23.0"')
    with pytest.raises(selection.SelectionError, match=r"found 2: onnx==1.22.0, onnx==1.23.0"):
        recipe(tree)


def gated(tree, *versions):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    for suite, version in zip(("eval", "cli-startup", "cli-store"), versions):
        value["jobs"]["parity-checks"]["steps"].append({
            "if": f"matrix.suite == '{suite}'", "run": f'python -m pip install "onnx=={version}"'})
    tree[selection.WORKFLOW] = yaml.safe_dump(value)


def test_if_gated_installs_at_one_version_are_the_pin(tree):
    onnx_unit(tree)
    gated(tree, "1.22.0", "1.22.0", "1.22.0")
    assert recipe(tree).requirements == ("onnx==1.22.0",)


def test_an_if_gated_install_at_another_version_refuses_whatever_its_place(tree):
    """Step order is not run order: each install runs only for its suite."""
    onnx_unit(tree)
    gated(tree, "1.22.0", "1.22.0", "1.23.0")
    with pytest.raises(selection.SelectionError, match=r"found 2: onnx==1.22.0, onnx==1.23.0"):
        recipe(tree)


@pytest.mark.parametrize("run", ["python -m pip install onnx==1.23.0 # don't cache",
                                 "python -m pip install 'onnx==1.23.0",
                                 "python -m pip install \\"])
def test_a_pip_line_the_lexer_cannot_split_in_a_parity_job_refuses(tree, run):
    onnx_unit(tree)
    workflow(tree, "parity-checks", 'python -m pip install "onnx==1.22.0"')
    workflow(tree, "parity-checks", run)
    with pytest.raises(selection.SelectionError, match="cannot parse workflow command|unfinished workflow command"):
        recipe(tree)


def test_a_line_without_pip_the_lexer_cannot_split_stays_a_skip(tree):
    onnx_unit(tree)
    workflow(tree, "parity-checks", 'python -m pip install "onnx==1.22.0"')
    workflow(tree, "parity-checks", "echo don't panic")
    assert recipe(tree).requirements == ("onnx==1.22.0",)


@pytest.mark.parametrize("requirement", [
    "https://example.com/onnx-1.23.0-py3-none-any.whl",
    "onnx-1.23.0-py3-none-any.whl",
    "wheels/onnx-1.23.0-py3-none-any.whl",
    "onnx-1.23.0.tar.gz",
    "git+https://example.com/onnx/onnx@v1.23.0",
    "onnx @ https://example.com/onnx-1.23.0-py3-none-any.whl",
    "./wheels/onnx.whl",
    "file:onnx",
])
def test_a_requirement_that_is_not_a_name_and_version_refuses(tree, requirement):
    onnx_unit(tree)
    workflow(tree, "parity-checks", 'python -m pip install "onnx==1.22.0"')
    workflow(tree, "parity-checks", f"python -m pip install '{requirement}'")
    with pytest.raises(selection.SelectionError, match="not a project name|unreadable requirement"):
        recipe(tree)
    tree[selection.WORKFLOW] = tree[selection.WORKFLOW].replace(f"'{requirement}'", f"-r {ONNX_FIXTURE}")
    tree[ONNX_FIXTURE] = f"{requirement}\n"
    with pytest.raises(selection.SelectionError, match="not a project name|unreadable requirement"):
        recipe(tree)


@pytest.mark.parametrize("requirement", ["psycopg[binary]==3.3.9", "pg0-embedded>=0.15.2,<0.16",
                                         'tzdata==2026.6 ; sys_platform == "win32"', "pip"])
def test_a_name_and_specifier_of_another_package_is_read_without_refusal(tree, requirement):
    onnx_unit(tree)
    workflow(tree, "parity-checks", f"python -m pip install 'onnx==1.22.0' '{requirement}'")
    assert recipe(tree).requirements == ("onnx==1.22.0",)


@pytest.mark.parametrize("command", [
    "uv pip install onnx==1.23.0",
    "pipx install onnx==1.23.0",
    "pipenv install onnx==1.23.0",
    "python -m pip install onnx==1.22.0 && uv pip install onnx==1.23.0",
    "python -m pip install onnx==1.22.0; pip install onnx==1.23.0",
    "python -m pip install onnx==1.22.0 | tee pip.log",
])
def test_a_pip_word_outside_a_plain_install_refuses(tree, command):
    onnx_unit(tree)
    workflow(tree, "parity-checks", 'python -m pip install "onnx==1.22.0"')
    workflow(tree, "parity-checks", command)
    with pytest.raises(selection.SelectionError, match="unsupported pip call|compound test-bearing commands"):
        recipe(tree)


@pytest.mark.parametrize("command", [
    "set -o pipefail",
    "cat rust/ci/pipeline-inputs.txt",
    "some-tool --pipe rust/ci/output.txt",
    "echo piping the report",
    "set -o pipefail # don't let a failed stage hide",
])
def test_a_word_that_only_starts_with_pip_is_not_a_pip_call(tree, command):
    """Only pip's program names count: pipefail, a pipeline* path, --pipe
    and piping are not pip, also on a line the lexer cannot split."""
    onnx_unit(tree)
    workflow(tree, "parity-checks", 'python -m pip install "onnx==1.22.0"')
    workflow(tree, "parity-checks", command)
    assert recipe(tree).requirements == ("onnx==1.22.0",)


@pytest.mark.parametrize("command", ["pip3.12 install onnx==1.23.0", "/usr/bin/pip3 install onnx==1.23.0",
                                     "& 'C:\\tools\\pip.exe' install onnx==1.23.0", "pip.exe install onnx==1.23.0"])
def test_a_pip_program_by_version_path_or_extension_refuses(tree, command):
    onnx_unit(tree)
    workflow(tree, "parity-checks", 'python -m pip install "onnx==1.22.0"')
    workflow(tree, "parity-checks", command)
    with pytest.raises(selection.SelectionError, match="unsupported pip call"):
        recipe(tree)


def test_requirement_files_nested_too_deep_refuse(tree):
    onnx_unit(tree)
    for depth in range(10):
        tree[f"rust/ci/r{depth}.txt"] = f"-r r{depth + 1}.txt\n"
    tree["rust/ci/r10.txt"] = "onnx==1.22.0\n"
    workflow(tree, "parity-checks", "python -m pip install -r rust/ci/r0.txt")
    with pytest.raises(selection.SelectionError, match="nested more than 8 files deep"):
        recipe(tree)


def test_a_working_directory_that_is_not_text_refuses_by_name(tree):
    onnx_unit(tree)
    tree[ONNX_FIXTURE] = f"onnx==1.22.0 \\\n    {HASH}\n"
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"]["parity-checks"]["steps"].append({"working-directory": 5, "run": f"python -m pip install -r {ONNX_FIXTURE}"})
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    with pytest.raises(selection.SelectionError, match="working-directory that is not text"):
        recipe(tree)


SHA = "11d5960a326750d5838078e36cf38b85af677262"


@pytest.mark.parametrize("uses", [f"actions/checkout@{SHA}", f"Swatinem/rust-cache@{SHA}",
                                  f"dtolnay/rust-toolchain@{SHA}"])
def test_a_setup_action_pinned_by_full_sha_is_classified(tree, uses):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"]["parity-checks"]["steps"].insert(0, {"uses": uses})
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    assert recipe(tree).commands


# The tags these actions used before the pins are refused too: every head
# built on master pins them, and the tree-wide guard refuses a tag.
@pytest.mark.parametrize("uses", ["actions/checkout@v4", "Swatinem/rust-cache@v2", "dtolnay/rust-toolchain@stable",
                                  "actions/checkout@v5", "actions/checkout@main", "actions/checkout@11d5960",
                                  f"actions/checkout@{SHA.upper()}", "actions/checkout@" + "g" * 40,
                                  f"actions/checkout-extra@{SHA}", f"someone/checkout@{SHA}", "actions/checkout"])
def test_a_setup_action_by_tag_short_sha_or_another_name_stays_unclassified(tree, uses):
    value = yaml.safe_load(tree[selection.WORKFLOW])
    value["jobs"]["parity-checks"]["steps"].insert(0, {"uses": uses})
    tree[selection.WORKFLOW] = yaml.safe_dump(value)
    with pytest.raises(selection.SelectionError, match="unclassified uses step"):
        recipe(tree)


def test_missing_selected_file_refuses_before_remote_work(tree):
    tree.pop("rust/test_extra.py")
    with pytest.raises(selection.SelectionError, match="absent from the batch head"):
        recipe(tree)


def test_the_repository_recipe_includes_mocked_startup_and_all_rust_job_paths():
    root = Path(__file__).resolve().parents[1]
    paths = subprocess.check_output(["git", "ls-files", "-z"], cwd=root, encoding="utf-8").rstrip("\0").split("\0")
    # Read-only parsing: no import or test collection from the harness tree.
    result = selection.recipe(lambda path: (root / path).read_text(encoding="utf-8"), paths)
    assert any("rust/daemon/harness/test_startup_fidelity.py" in command.paths
               for command in result.commands)
    assert any("rust/daemon/harness/test_schema_executor.py" in command.paths
               for command in result.commands)
    assert all("test_sent_yaml.py" not in path for command in result.commands for path in command.paths)

