"""The database tests (#2504) run in a step of their own, whatever older checks do (#2557).

An ordinary pull request does not run the parity shards, so the step first
runs on an integration batch. These tests pin what that run needs: the step
sits in the Linux cli-startup shard, a failed or timed-out startup part does
not stop it, it reads the two executables the Fixtures job uploads, and the
batch's harness reader admits its command.
"""
from pathlib import Path
import json
import posixpath
import re
import shlex
import subprocess
import sys

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / "rust/ci"), str(ROOT / "rust/daemon/harness"), str(ROOT / "ops")]

import database_tests  # noqa: E402
import harness_selection  # noqa: E402
import parity_case_sets as proof  # noqa: E402
import parity_scope  # noqa: E402

JOBS = yaml.safe_load((ROOT / ".github/workflows/rust.yml").read_text(encoding="utf-8"))["jobs"]
STEPS = JOBS["parity-checks"]["steps"]
NAMES = [step.get("name") for step in STEPS]
STEP = STEPS[NAMES.index("Daemon and client database tests")]
WRAPPER = "rust/daemon/harness/test_database_tests_ci.py"
PARTS = ("Daemon resident startup parity", "Daemon resident startup parity part 2")


@pytest.mark.parametrize(("os_name", "suite", "setup", "cancelled", "runs"), [
    ("ubuntu-latest", "cli-startup", "success", False, True),
    ("ubuntu-latest", "cli-startup", "skipped", False, False),
    ("ubuntu-latest", "cli-startup", "success", True, False),
    ("ubuntu-latest", "cli-store", "success", False, False),
    ("windows-latest", "cli-startup", "success", False, False),
])
def test_the_step_runs_after_a_failed_or_timed_out_startup_part(os_name, suite, setup, cancelled, runs):
    class AfterAFailure(proof.Context):
        def lookup(self, path):
            if path[0] == "steps":
                # A startup part's outcome is not asked for: a red one, timed
                # out or not, leaves the job neither cancelled nor successful.
                assert path == ["steps", "startup_setup", "outcome"]
                return setup
            return super().lookup(path)

        def call(self, name):
            super().call(name)
            return {"cancelled": cancelled, "success": False, "failure": True, "always": True}[name]

    context = AfterAFailure({"os": os_name, "suite": suite}, "github-hosted")
    assert proof.truthy(context.run(proof.condition_text(STEP["if"]))) is runs


def test_no_older_step_can_use_up_its_time():
    limits = [STEPS[NAMES.index(name)]["timeout-minutes"] for name in ("Daemon schema startup parity", *PARTS)]
    shard = next(shard for shard in parity_scope.SHARDS if shard["suite"] == "cli-startup")
    # Setup takes about 3 minutes and the tests one to two.
    assert shard["job_timeout"] - sum(limits) >= 10
    # One group that hangs leaves the others their time.
    slowest = max(database_tests.GROUP_TIMEOUT_S, database_tests.WRITER_TIMEOUT_S)
    assert slowest / 60 + 2 < STEP["timeout-minutes"]
    assert max(NAMES.index(name) for name in PARTS) < STEPS.index(STEP) < NAMES.index(
        "Retain daemon resident startup parity")


def test_the_step_reads_what_the_fixtures_job_uploads_and_keeps_its_own_result():
    upload = next(step for step in JOBS["fixtures"]["steps"]
                  if step.get("name") == "Retain daemon storage test executable")
    download = STEPS[NAMES.index("Download daemon storage test executable")]
    assert download["with"]["name"] == upload["with"]["name"]
    for name in ("PL_DATABASE_TESTS_DAEMON", "PL_DATABASE_TESTS_CLIENT"):
        assert STEP["env"][name] in upload["with"]["path"].split()
        assert posixpath.dirname(STEP["env"][name]) == download["with"]["path"]
    kept = STEPS[NAMES.index("Retain daemon resident startup parity")]["with"]["path"].strip()
    folder, _, pattern = kept.rpartition("/")
    result = STEP["env"]["PL_DATABASE_TESTS_OUT"]
    assert result.startswith(folder + "/") and Path(result).match(pattern)
    assert result.rpartition("/")[2] not in STEPS[NAMES.index(PARTS[1])]["run"]


def test_the_batch_harness_reader_admits_the_step():
    assert "working-directory" not in STEP and not STEP.get("continue-on-error")
    assert re.search(rf"^python -m pytest -q -p no:cacheprovider {re.escape(WRAPPER)} ", STEP["run"], re.M)
    entry = json.loads((ROOT / "rust/ci/harness-test-selections.json").read_text(encoding="utf-8"))["files"][WRAPPER]
    assert entry["kind"] == "native" and entry["reason"].strip()
    paths = tuple(subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT,
                                          encoding="utf-8").rstrip("\0").split("\0"))
    recipe = harness_selection.recipe(lambda path: (ROOT / path).read_text(encoding="utf-8"), paths)
    assert all(WRAPPER not in path for command in recipe.commands for path in command.paths)


def test_each_half_of_the_rust_checks_lists_the_ignored_tests_of_the_build_it_tests():
    import test_quiet_tests as quiet
    halves = {"rust": "default", "rust-lint": "no-default-features"}
    assert sorted(halves.values()) == sorted(quiet.BUILDS)
    for job, build in halves.items():
        steps = JOBS[job]["steps"]
        tested = [(index, shlex.split(line)) for index, step in enumerate(steps)
                  for line in str(step.get("run", "")).splitlines() if line.strip().startswith("cargo nextest run ")]
        assert [words[3:words.index("--profile")] for _, words in tested] == [
            ["--locked", *quiet.BUILDS[build]]], job
        checks = [index for index, step in enumerate(steps) if step.get("name") == "Check no database test can go quiet"]
        assert len(checks) == 1 and checks[0] > tested[0][0], job
        assert steps[checks[0]]["env"] == {"PL_LIST_IGNORED_TESTS": build}, job


def test_the_entry_never_passes_by_skipping_in_actions(monkeypatch):
    import test_database_tests_ci as entry

    class Disabled:
        def disabled(self):
            import contextlib
            return contextlib.nullcontext()

    monkeypatch.setenv("GITHUB_ACTIONS", "true")
    for name in ("DAEMON", "CLIENT", "OUT"):
        monkeypatch.delenv(f"PL_DATABASE_TESTS_{name}", raising=False)
    with pytest.raises(KeyError, match="PL_DATABASE_TESTS_DAEMON"):
        entry.test_every_database_test_passes_on_the_jobs_own_server(Disabled())
    for name in ("DAEMON", "CLIENT", "OUT"):
        monkeypatch.setenv(f"PL_DATABASE_TESTS_{name}", name.lower())
    monkeypatch.setattr(database_tests, "main", lambda argv: 1)
    with pytest.raises(AssertionError, match="refused a group"):
        entry.test_every_database_test_passes_on_the_jobs_own_server(Disabled())
