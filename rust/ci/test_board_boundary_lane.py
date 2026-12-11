"""The board's database regressions run where a batch would show them (#2251).

An ordinary pull request runs only the fast lanes, so the step that runs
``board.boundary --ci`` in the Linux cli-store parity shard first runs on an
integration batch. These tests pin, without a dispatch, what that run needs:
the step sits in that shard after its server and test executable, it reads
the executable the Fixtures job uploads where the shard downloads it, and the
scope selects the shard for a change under ``rust/daemon/src/board/``.
"""

from pathlib import Path, PurePosixPath
import json
import posixpath
import re
import subprocess
import sys

import yaml

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "rust" / "ci"))

import parity_scope  # noqa: E402

WORKFLOW = ROOT / ".github/workflows/rust.yml"
STEP = "Board database regressions"
EXECUTABLE = "rust/target/storage-test/pseudolife-daemon-storage-test"
ARTIFACT = "daemon-storage-test-${{ runner.os }}"
WRAPPER = "rust/daemon/harness/board/test_boundary_ci.py"
TEST_BIN_ENV = "PL_BOARD_BOUNDARY_TEST_BIN"


def jobs() -> dict:
    return yaml.safe_load(WORKFLOW.read_text(encoding="utf-8"))["jobs"]


def parity_steps() -> list[dict]:
    return jobs()["parity-checks"]["steps"]


def board_step() -> dict:
    steps = [step for step in parity_steps() if step.get("name") == STEP]
    assert len(steps) == 1, f"one {STEP!r} step in parity-checks, found {len(steps)}"
    return steps[0]


def step_with_id(step_id: str) -> tuple[int, dict]:
    found = [(index, step) for index, step in enumerate(parity_steps()) if step.get("id") == step_id]
    assert len(found) == 1, f"one parity-checks step with id {step_id}"
    return found[0]


def test_the_step_runs_in_the_linux_cli_store_shard_after_its_inputs():
    step = board_step()
    condition = step["if"]
    assert "matrix.suite == 'cli-store'" in condition and "runner.os == 'Linux'" in condition
    position = parity_steps().index(step)
    for step_id in ("shard_setup", "cli_postgres", "storage_test"):
        index, _ = step_with_id(step_id)
        assert index < position, f"{step_id} runs before {STEP}"
        assert f"steps.{step_id}.outcome == 'success'" in condition
    # The server step and the download both run in the Linux cli-store shard.
    _, server = step_with_id("cli_postgres")
    assert server["if"] == "startsWith(matrix.suite, 'cli')"
    assert "lease_ci.py" in server["run"]
    _, download = step_with_id("storage_test")
    assert "(matrix.suite == 'cli-store' && runner.os == 'Linux')" in download["if"]


def test_the_step_reads_the_executable_the_fixtures_job_uploads():
    upload = next(step for step in jobs()["fixtures"]["steps"]
                  if step.get("uses", "").startswith("actions/upload-artifact@")
                  and step["with"]["name"] == ARTIFACT)
    assert EXECUTABLE in upload["with"]["path"].split()
    _, download = step_with_id("storage_test")
    assert download["uses"].startswith("actions/download-artifact@")
    assert download["with"] == {"name": ARTIFACT, "path": posixpath.dirname(EXECUTABLE)}
    step = board_step()
    # From the repository root: ops/harness_selection.py refuses a parity
    # command run from another directory.
    assert "working-directory" not in step
    assert posixpath.normpath(step["env"][TEST_BIN_ENV]) == EXECUTABLE
    assert f"chmod +x $env:{TEST_BIN_ENV}" in step["run"]
    assert re.search(rf"^python -m pytest -q -p no:cacheprovider {re.escape(WRAPPER)} -ra "
                     r"--durations=30 --junitxml \(Join-Path \$env:RUNNER_TEMP "
                     r"'junit/board-database-regressions\.xml'\)$", step["run"], re.M)
    assert (ROOT / WRAPPER).is_file()
    # The wrapper reads the variable the step sets and runs board.boundary's CI set.
    source = (ROOT / WRAPPER).read_text(encoding="utf-8")
    assert f'TEST_BIN_ENV = "{TEST_BIN_ENV}"' in source
    assert 'boundary.main(["--ci", "--ci-fixture", "--test-bin", str(binary)])' in source


def test_the_batch_harness_reader_admits_the_step_as_a_native_file():
    """What decides the batch: ops/harness_selection.py reads the step as a
    parity pytest file classified native, so the controller's checkout admits
    it and the local harness run leaves it to this lane."""
    entry = json.loads((ROOT / "rust/ci/harness-test-selections.json").read_text(
        encoding="utf-8"))["files"][WRAPPER]
    assert entry["kind"] == "native" and entry["reason"].strip()
    sys.path.insert(0, str(ROOT / "ops"))
    import harness_selection
    # The reader takes the commit's whole path list, as the controller passes
    # it, so the requirement files a parity install names are present.
    paths = tuple(subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT,
                                          encoding="utf-8").rstrip("\0").split("\0"))
    recipe = harness_selection.recipe(lambda path: (ROOT / path).read_text(encoding="utf-8"), paths)
    assert all(WRAPPER not in path for command in recipe.commands for path in command.paths)


def test_a_board_change_selects_the_shard_on_hosted_linux():
    for event, files in (("pull_request", ["rust/daemon/src/board/host.rs"]),
                         ("pull_request", ["rust/daemon/src/board/mod.rs",
                                           "rust/daemon/harness/board/boundary.py"]),
                         ("push", None)):
        suites, _ = parity_scope.select(event, files)
        assert "cli-store" in suites, (event, files)
        values = parity_scope.matrix(suites)
        excluded = {(pair["os"], pair["suite"]) for pair in values["exclude"]}
        assert ("ubuntu-latest", "cli-store") not in excluded
    # Only cli-startup and a Windows suite move to the self-hosted pools; the
    # Linux cli-store shard stays on the hosted runner in a batch.
    runs_on = jobs()["parity-checks"]["runs-on"]
    assert "matrix.suite == 'cli-store'" not in runs_on
    assert PurePosixPath(EXECUTABLE).name == "pseudolife-daemon-storage-test"
