"""Nightlies may reuse a successful push only for the exact workflow and SHA."""
from __future__ import annotations

import copy
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import pytest
import yaml

from ops import ci_push_passed as push

ROOT = Path(__file__).resolve().parents[1]
REPO = "Pseudogiant-xr/Pseudolife-MCP"
SHA = "a" * 40
WORKFLOW = ".github/workflows/rust.yml"
RUN = {"id": 123, "path": WORKFLOW, "event": "push", "head_sha": SHA,
       "head_branch": "master", "head_repository": {"full_name": REPO},
       "status": "completed", "conclusion": "success"}


def decide(runs, **overrides):
    calls = []

    def get(path):
        calls.append(path)
        return {"workflow_runs": runs}

    args = dict(repo=REPO, event="schedule", ref="refs/heads/master", sha=SHA, workflow=WORKFLOW)
    args.update(overrides)
    result = push.decide(get, **args)
    return result, calls


def test_exact_successful_master_push_can_be_reused():
    (passed, reason), calls = decide([RUN])
    assert passed is True and "123" in reason
    assert len(calls) == 1
    parsed = urlsplit(calls[0])
    assert parsed.path == f"/repos/{REPO}/actions/workflows/rust.yml/runs"
    assert parse_qs(parsed.query) == {"event": ["push"], "head_sha": [SHA],
                                    "branch": ["master"], "status": ["success"], "per_page": ["100"]}


@pytest.mark.parametrize("field,value", [
    ("path", ".github/workflows/ci.yml"), ("event", "schedule"),
    ("event", "pull_request"), ("head_sha", "b" * 40), ("head_branch", "other"),
    ("head_repository", {"full_name": "example/fork"}), ("head_repository", None),
    ("status", "in_progress"), ("conclusion", "failure"), ("conclusion", "cancelled"),
    ("conclusion", "skipped"), ("conclusion", None),
])
def test_near_misses_cannot_turn_off_nightly_coverage(field, value):
    run = copy.deepcopy(RUN)
    run[field] = value
    assert decide([run])[0][0] is False


@pytest.mark.parametrize("event,ref", [("push", "refs/heads/master"),
    ("pull_request", "refs/pull/1/merge"), ("merge_group", "refs/heads/master"),
    ("workflow_dispatch", "refs/heads/master"), ("schedule", "refs/heads/other")])
def test_only_a_master_schedule_may_reuse_a_push(event, ref):
    result, calls = decide([RUN], event=event, ref=ref)
    assert result[0] is False and not calls


@pytest.mark.parametrize("response", [None, [], {}, {"workflow_runs": None}, {"workflow_runs": []}])
def test_unreadable_or_empty_listing_runs_everything(response):
    assert push.decide(lambda _: response, repo=REPO, event="schedule", ref="refs/heads/master",
                       sha=SHA, workflow=WORKFLOW)[0] is False


@pytest.mark.parametrize("error", [OSError("offline"), push.ApiError("HTTP 403"), ValueError("bad JSON")])
def test_api_failure_runs_everything(error):
    def get(_):
        raise error
    assert push.decide(get, repo=REPO, event="schedule", ref="refs/heads/master",
                       sha=SHA, workflow=WORKFLOW)[0] is False


def test_missing_token_writes_an_explicit_false(tmp_path, monkeypatch):
    monkeypatch.delenv("GITHUB_TOKEN", raising=False)
    output = tmp_path / "output"
    assert push.main(["--workflow", WORKFLOW, "--github-output", str(output)]) == 0
    assert output.read_text() == "passed=false\n"


def jobs_decide(runs, jobs, names=("guards",)):
    calls = []

    def get(path):
        calls.append(path)
        if "/jobs" in path:
            return {"jobs": jobs}
        return {"workflow_runs": runs}

    return push.decide(get, repo=REPO, event="schedule", ref="refs/heads/master", sha=SHA,
                       workflow=".github/workflows/ci.yml", not_if_passed=names), calls


CI_RUN = {**RUN, "path": ".github/workflows/ci.yml"}


@pytest.mark.parametrize("guards, test, reused", [
    # A Rust-only batch's push: scope skipped the Python lanes, guards ran.
    ("success", "skipped", False),
    # An ordinary batch push: test skipped because the batch passed it.
    ("skipped", "skipped", True),
    ("skipped", "success", True),
    # guards failed: the run would not conclude success anyway; never reused.
    ("failure", "skipped", True),
])
def test_only_a_push_that_skipped_the_python_lanes_is_not_reused(guards, test, reused):
    (passed, reason), calls = jobs_decide([CI_RUN], [{"name": "guards", "conclusion": guards},
                                                     {"name": "test", "conclusion": test}])
    assert passed is reused, reason
    assert any(path.endswith("/actions/runs/123/jobs?per_page=100") for path in calls)


def test_an_unreadable_job_listing_runs_everything():
    (passed, _), _ = jobs_decide([CI_RUN], "not a list")
    assert passed is False


def test_ci_yml_names_the_guards_job():
    jobs = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())["jobs"]
    step = next(s for s in jobs["scope"]["steps"] if s.get("id") == "push")
    assert step["run"].split()[-2:] == ["--not-if-job-passed", "guards"]
    # guards runs exactly when scope skipped the Python lanes.
    assert jobs["guards"]["if"] == "needs.scope.outputs.python == 'false'"


@pytest.mark.parametrize("workflow,skips,keeps", [
    ("rust.yml", ["rust", "parity-checks", "daemon-image"],
     ["candidate", "candidate-harness", "fixtures", "parity-selfhosted"]),
    ("ci.yml", ["test", "test-lite-windows", "test-lite-macos", "frontend"],
     ["test-windows-nightly"]),
])
def test_workflows_preserve_nightly_only_evidence_and_its_builds(workflow, skips, keeps):
    jobs = yaml.safe_load((ROOT / ".github/workflows" / workflow).read_text())["jobs"]
    scope = jobs["scope"]
    step = next(s for s in scope["steps"] if s.get("id") == "push")
    assert scope["permissions"]["actions"] == "read"
    expected = "github.event_name == 'schedule' && github.ref == 'refs/heads/master'"
    assert step["if"] == expected
    assert step["continue-on-error"] is True
    assert step["run"].split()[:7] == ["python3", "-m", "ops.ci_push_passed", "--workflow",
                                      f".github/workflows/{workflow}", "--github-output", '"$GITHUB_OUTPUT"']
    assert scope["outputs"]["push_passed"] == "${{ steps.push.outputs.passed }}"
    for name in skips:
        assert "needs.scope.outputs.push_passed != 'true'" in jobs[name]["if"]
    for name in keeps:
        assert "push_passed" not in jobs[name].get("if", "")


# rust.yml's Sunday weekly run never reuses a push (maintainer decision,
# 5 December 2026): it replays every Rust and parity job on master's tip, so a
# parity_scope.py miss surfaces within a week. Only a schedule on the
# workflow's allowlist reuses, matched exactly; anything else runs everything.
NIGHTLY_CRON = "23 3 * * 1-6"
WEEKLY_CRON = "23 3 * * 0"


@pytest.mark.parametrize("schedule, reused", [
    (NIGHTLY_CRON, True),
    (WEEKLY_CRON, False),
    ("", False),
    (None, False),
    ("23 3 * * *", False),
    ("23 3 * * 1-6 ", False),
    ("23 3  * * 1-6", False),
    ("23 3 * * 0-6", False),
])
def test_only_an_allowlisted_schedule_reuses_a_push(schedule, reused):
    (passed, reason), calls = decide([RUN], schedule=schedule, reuse_schedules=(NIGHTLY_CRON,))
    assert passed is reused, reason
    if not reused:
        # Refused before any API call, and the log names the cron it saw.
        assert not calls
        assert repr(schedule) in reason


def test_an_allowlist_without_the_event_schedule_runs_everything():
    (passed, _), calls = decide([RUN], reuse_schedules=(NIGHTLY_CRON,))
    assert passed is False and not calls


def test_no_allowlist_keeps_reusing_whatever_schedule_fired():
    # ci.yml's single daily cron passes no allowlist and still reuses.
    for schedule in (None, "", "17 15 * * *", WEEKLY_CRON):
        assert decide([RUN], schedule=schedule)[0][0] is True


@pytest.mark.parametrize("schedule, written", [(NIGHTLY_CRON, "passed=true\n"),
                                                (WEEKLY_CRON, "passed=false\n"),
                                                ("", "passed=false\n")])
def test_main_passes_the_schedule_and_allowlist_through(schedule, written, tmp_path, monkeypatch, capsys):
    monkeypatch.setenv("GITHUB_TOKEN", "token")
    monkeypatch.setenv("GITHUB_REPOSITORY", REPO)
    monkeypatch.setenv("GITHUB_EVENT_NAME", "schedule")
    monkeypatch.setenv("GITHUB_REF", "refs/heads/master")
    monkeypatch.setenv("GITHUB_SHA", SHA)
    monkeypatch.setattr(push, "github_get", lambda token, api: lambda path: {"workflow_runs": [RUN]})
    output = tmp_path / "output"
    assert push.main(["--workflow", WORKFLOW, "--github-output", str(output),
                      "--event-schedule", schedule, "--reuse-schedule", NIGHTLY_CRON]) == 0
    assert output.read_text() == written
    if written == "passed=false\n":
        assert repr(schedule) in capsys.readouterr().out
