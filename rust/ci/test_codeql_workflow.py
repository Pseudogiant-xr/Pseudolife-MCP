"""The CodeQL workflow (.github/workflows/codeql.yml): which events run its
analyses, and the settings that keep its results matched to the alerts
GitHub's default setup raised before it (2 December 2026)."""

import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from ci_budget import Evaluator, condition_text, load, truthy  # noqa: E402
from workflow_pins import uses_action  # noqa: E402

REPOSITORY = "Pseudogiant-xr/Pseudolife-MCP"


class Context(Evaluator):
    """ci_budget's evaluator with the github context of one concrete event."""

    def __init__(self, event: str, values: dict):
        super().__init__(event, [], set())
        self.values = values

    def lookup(self, path):
        key = ".".join(path)
        if key in self.values:
            return self.values[key]
        return super().lookup(path)


def runs(event: str, head_ref: str = "", head_repo: str = REPOSITORY) -> bool:
    values = {"github.head_ref": head_ref, "github.repository": REPOSITORY,
              "github.event.pull_request.head.repo.full_name": head_repo if event == "pull_request" else None}
    job = load("codeql.yml")["jobs"]["analyze"]
    return truthy(Context(event, values).run(condition_text(job["if"]))) is True


@pytest.mark.parametrize("event", ["push", "schedule", "workflow_dispatch"])
def test_master_pushes_the_weekly_run_and_manual_runs_analyse(event):
    assert runs(event)


def test_an_integration_batch_pull_request_is_analysed():
    assert runs("pull_request", "integrate/2026-12-02-batch-6")


@pytest.mark.parametrize("head_ref, head_repo", [
    ("ci/codeql-advanced-setup-w162", REPOSITORY),        # an ordinary pull request
    ("fix/integrate/thing", REPOSITORY),                  # integrate/ not at the start
    ("integrate/2026-12-02-batch-6", "someone/Pseudolife-MCP"),   # a fork's branch named like a batch
])
def test_other_pull_requests_are_not_analysed(head_ref, head_repo):
    assert not runs("pull_request", head_ref, head_repo)


def test_triggers():
    on = load("codeql.yml")[True]
    assert on["push"] == {"branches": ["master"], "paths-ignore": ["**.md"]}
    assert on["pull_request"] == {"branches": ["master"]}
    assert len(on["schedule"]) == 1 and "workflow_dispatch" in on


def test_the_analyses_keep_default_setups_languages_build_mode_and_categories():
    job = load("codeql.yml")["jobs"]["analyze"]
    assert job["strategy"]["matrix"]["language"] == ["actions", "javascript-typescript", "python", "rust"]
    init, analyze = (step for step in job["steps"] if "codeql-action" in step.get("uses", ""))
    assert uses_action(init, "github/codeql-action/init") and uses_action(analyze, "github/codeql-action/analyze")
    assert init["with"]["languages"] == "${{ matrix.language }}"
    assert init["with"]["build-mode"] == "none"
    # The config's paths-ignore drops test-only files (.github/codeql/test-only-paths.json;
    # tests/test_codeql_test_code.py keeps the two in step); no inline config beside it.
    assert init["with"]["config-file"] == "./.github/codeql/codeql-config.yml"
    assert "config" not in init["with"]
    assert analyze["with"] == {"category": "/language:${{ matrix.language }}"}


def test_the_token_can_only_read_code_and_write_the_analysis():
    workflow = load("codeql.yml")
    assert workflow["permissions"] == {"contents": "read"}
    assert workflow["jobs"]["analyze"]["permissions"] == {"contents": "read", "security-events": "write"}
