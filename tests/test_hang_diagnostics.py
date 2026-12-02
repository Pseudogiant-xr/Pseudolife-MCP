"""A hung test should leave a traceback in a log that survives.

The 2026-09-22 master run of PR #330 (Actions run 35683291422) sat in the
``test`` job until the 50-minute timeout cancelled it, and GitHub stored no
log for the cancelled job: nothing said which test hung or where.
``faulthandler_timeout`` makes pytest dump every thread's stack when one
test item (setup + call + teardown) outlives it. The dump is diagnostic
only: the test keeps running and can still pass. It works from inside
xdist workers too (checked 2026-09-25 with ``-n 2 --dist loadfile``).
``ops/ci_tests.sh`` ends pytest at 50 minutes with SIGABRT inside the step,
so a hang fails the step (keeping its log) instead of being cancelled with
the job, and every pytest process dumps its stacks as it dies (checked
2026-09-25 on Linux: ``timeout`` exits 124 after the dump). Neither helps
if the runner itself stops responding.
"""

from __future__ import annotations

import re
import tomllib
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[1]


def _faulthandler_timeout() -> float:
    config = tomllib.loads((REPO / "pyproject.toml").read_text(encoding="utf-8"))
    value = config["tool"]["pytest"]["ini_options"].get("faulthandler_timeout")
    assert value is not None, (
        "pyproject.toml sets no faulthandler_timeout: a hung test leaves no "
        "traceback before the CI job timeout cancels the run")
    return float(value)


def _shortest_ci_job_timeout_seconds() -> int:
    jobs = yaml.safe_load((REPO / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8"))["jobs"]
    minutes = [int(job["timeout-minutes"]) for job in jobs.values() if "timeout-minutes" in job]
    assert minutes, "no timeout-minutes in ci.yml"
    return min(minutes) * 60


def test_a_hung_test_dumps_its_stack_before_ci_cancels_the_job():
    assert _faulthandler_timeout() < _shortest_ci_job_timeout_seconds()


# What runs before pytest in a CI job: the tooling install and the native
# client build. 3 min 25 s from job start to the suite in run 46849645584
# (2 December 2026), which still installed CPU torch and the package and
# warmed the embedders (0.4 min); about 40% over that.
_CI_SETUP_ALLOWANCE_S = 300
# What runs after the suite before the diagnostics upload: the test job's
# step for the tests that still need the frozen package, bounded on its own.
PACKAGE_STEP = "Package-bound tests until the package is deleted"


def _ci_bounds() -> tuple[int, int]:
    """(kill grace, pytest bound) in seconds, from the timeout that runs the
    suite's pytest in ops/ci_tests.sh."""
    script = (REPO / "ops" / "ci_tests.sh").read_text(encoding="utf-8")
    m = re.search(r"timeout --signal=ABRT --kill-after=(\d+)s (\d+)m\s*\\\s*\n\s*"
                  r"python -m pytest", script)
    assert m, "ops/ci_tests.sh does not bound the pytest run with timeout --signal=ABRT"
    return int(m.group(1)), int(m.group(2)) * 60


def test_ci_ends_a_hung_run_inside_the_step_after_the_dump():
    # The step must end before the job timeout (or the log is lost with the
    # cancelled job), counting setup and the kill grace, and after the
    # faulthandler dump. SIGABRT makes every process dump its stacks as it
    # dies, which TERM would not.
    grace, bound = _ci_bounds()
    workflow = (REPO / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    jobs = [int(t) * 60 for t, _ in re.findall(
        r"timeout-minutes:\s*(\d+)((?:(?!timeout-minutes)[\s\S])*?)run: bash ops/ci_tests\.sh",
        workflow)]
    assert jobs, "no ci.yml job runs ops/ci_tests.sh"
    assert _faulthandler_timeout() < bound
    steps = [step for job in yaml.safe_load(workflow)["jobs"].values()
             for step in job.get("steps", []) if step.get("name") == PACKAGE_STEP]
    assert len(steps) == 1 and "timeout-minutes" in steps[0], f"{PACKAGE_STEP!r} needs its own bound"
    after = int(steps[0]["timeout-minutes"]) * 60
    # Its tests dump their stacks inside its own, shorter bound.
    dump = re.search(r"-o faulthandler_timeout=(\d+)", steps[0]["run"])
    assert dump and int(dump.group(1)) < after
    assert _CI_SETUP_ALLOWANCE_S + bound + grace + after <= min(jobs)


# The slowest legitimate pytest run in the `test` job, 2 xdist workers on a
# 4-CPU ubuntu-latest runner: 30:35, the slowest of three batch runs on
# 2026-11-24/25 (jobs 138165166960, 139459508063, 139591914723).
_SLOWEST_RUN_S = 30 * 60 + 35


def test_the_bound_clears_the_slowest_run_with_headroom():
    # About 40% headroom, the rule ops/ci_tests.sh's comment states, so a
    # runner CPU somewhat slower than the slowest measured still finishes.
    _, bound = _ci_bounds()
    assert bound >= 1.4 * _SLOWEST_RUN_S


def test_the_timeout_clears_the_slowest_legitimate_test():
    # 71.6 s is the slowest test item across four green master runs
    # (2026-09-23/24). The 300 s floor keeps a false dump off a slow runner.
    assert _faulthandler_timeout() >= 300
