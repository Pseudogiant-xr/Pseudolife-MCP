"""ops/ci_batch_passed.py: the jobs a master push may skip because its batch passed them.

A batch merges with a merge commit whose tree is its head's
(``ops/integrate.py merge`` refuses otherwise), so a push of that merge
re-runs code that just passed. The script names the jobs that passed on the
batch pull request's latest completed run of the same workflow, and only
when every check holds; anything else names none, so everything runs. The
GitHub API is replaced by a fake built from the shapes GitHub returned for
batch #912 (head 9dab013d, merged as 2e86d4f3, 2026-10-23); no test touches
the network.
"""
from __future__ import annotations

import copy
import io
import json
import shlex
import urllib.error
from pathlib import Path

import pytest
import yaml

from ops import ci_batch_passed as batch
from rust.ci.workflow_pins import pinned_action, uses_action

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
REPO = "Pseudogiant-xr/Pseudolife-MCP"
MERGE = "2e86d4f35118cd37cd61d29a568a1875daf687a7"
HEAD = "9dab013d9440f6fb0af8e2c5412d47f79db8a198"
TREE = "cdabb73dfc5b5c205da576eb7eb7e19bf11f109b"
BRANCH = "integrate/2026-10-23-batch-5"
RUN = 39949988422
CI = ".github/workflows/ci.yml"
RUST = ".github/workflows/rust.yml"

# Batch #912 was Rust-only: ci.yml's scope skipped the Python suite lanes and
# ran guards instead (run 39949988422, attempt 1, as GitHub listed it).
CI_JOBS = [("frontend", "success"), ("scope", "success"), ("lock-resolve", "success"),
           ("test-windows-nightly", "skipped"), ("guards", "success"),
           ("test-lite-linux", "skipped"), ("test-lite-macos", "skipped"),
           ("test-lite-windows", "skipped"), ("test", "skipped")]
# A slice of its rust.yml run (39949988499): matrix jobs report their
# expanded names, and skipped matrix jobs their unexpanded templates.
RUST_JOBS = [("Scope", "success"), ("Rust / ubuntu-latest", "success"),
             ("Rust / windows-latest", "success"), ("Candidate / ubuntu-latest", "success"),
             ("Rust daemon / disposable image", "success"),
             ("Parity checks / ubuntu-latest / cli", "success"),
             ("Parity checks / windows-latest / cli", "success"),
             ("Parity checks / ubuntu-latest / cli-live", "failure"),
             ("Parity checks / windows-latest / h5-audit", "success"),
             ("Parity live (non-gating) / ${{ matrix.os }} / ${{ matrix.suite }}", "skipped"),
             ("Parity / ubuntu-latest", "success")]


def job(name, conclusion, *, attempt=1, sha=HEAD, status="completed", steps=None):
    value = {"name": name, "status": status, "conclusion": conclusion,
             "run_attempt": attempt, "head_sha": sha}
    if steps is not None:
        value["steps"] = [{"name": step, "status": "completed", "conclusion": result, "number": number}
                          for number, (step, result) in enumerate(steps, start=1)]
    return value


def jobs_path(run=RUN, attempt=1, page=1):
    return f"/repos/{REPO}/actions/runs/{run}/attempts/{attempt}/jobs?per_page={batch.PER_PAGE}&page={page}"


def runs_path(workflow=CI):
    return (f"/repos/{REPO}/actions/workflows/{Path(workflow).name}/runs"
            f"?event=pull_request&head_sha={HEAD}&per_page=100")


HEAD_REPOSITORY = object()  # the default: this repository


def run(run_id=RUN, *, workflow=CI, status="completed", attempt=1, branch=BRANCH, sha=HEAD,
        created="2026-10-23T11:59:26Z", head_repository=HEAD_REPOSITORY):
    value = {"id": run_id, "path": workflow, "event": "pull_request", "status": status,
             "conclusion": "success" if status == "completed" else None,
             "run_attempt": attempt, "head_branch": branch, "head_sha": sha,
             "head_repository": {"full_name": REPO} if head_repository is HEAD_REPOSITORY else head_repository,
             "created_at": created, "pull_requests": []}
    if head_repository is None:
        del value["head_repository"]
    return value


def pull(**changes):
    value = {"number": 912, "state": "closed", "merged_at": "2026-10-23T13:00:12Z",
             "merge_commit_sha": MERGE,
             "head": {"ref": BRANCH, "sha": HEAD, "repo": {"full_name": REPO}},
             "base": {"ref": "master", "repo": {"full_name": REPO}}}
    for key, item in changes.items():
        if isinstance(item, dict):
            value[key] = {**value[key], **item}
        else:
            value[key] = item
    return value


class FakeGitHub:
    """GET path -> parsed JSON; an Exception value is raised instead."""

    def __init__(self, routes):
        self.routes = routes
        self.calls = []

    def __call__(self, path):
        self.calls.append(path)
        if path not in self.routes:
            raise batch.ApiError(f"HTTP 404 for {path}")
        value = self.routes[path]
        if isinstance(value, Exception):
            raise value
        return copy.deepcopy(value)


def routes(jobs=CI_JOBS, *, workflow=CI, pulls=None, head_tree=TREE, runs=None, attempt=1):
    return {
        f"/repos/{REPO}/commits/{MERGE}/pulls": [pull()] if pulls is None else pulls,
        f"/repos/{REPO}/git/commits/{MERGE}": {"sha": MERGE, "tree": {"sha": TREE}},
        f"/repos/{REPO}/git/commits/{HEAD}": {"sha": HEAD, "tree": {"sha": head_tree}},
        runs_path(workflow): {"total_count": 1,
                              "workflow_runs": [run(workflow=workflow, attempt=attempt)]
                              if runs is None else runs},
        jobs_path(attempt=attempt): {"total_count": len(jobs),
                                     "jobs": [job(*entry[:2], attempt=attempt,
                                                  steps=entry[2] if len(entry) > 2 else None)
                                              for entry in jobs]},
    }


def decide(github, workflow=CI, **overrides):
    context = {"repo": REPO, "event": "push", "ref": "refs/heads/master", "sha": MERGE,
               "workflow": workflow, **overrides}
    return batch.decide(github, **context)


def test_a_merged_batch_names_exactly_the_jobs_that_passed_on_its_head():
    github = FakeGitHub(routes())
    passed, reason = decide(github)
    assert passed == ["frontend", "guards", "lock-resolve", "scope"]
    assert "#912" in reason and HEAD[:12] in reason


def test_a_rust_only_batch_leaves_the_python_lanes_it_skipped_to_run():
    # The batch skipped them (Rust-only scope), so the master push is their
    # backstop: skipped is not passed.
    passed, _ = decide(FakeGitHub(routes()))
    for lane in ("test", "test-lite-windows", "test-lite-macos"):
        assert lane not in passed, lane


@pytest.mark.parametrize("conclusion", ["skipped", "neutral", "failure", "cancelled", "timed_out",
                                        "action_required", None])
def test_only_success_counts(conclusion):
    passed, _ = decide(FakeGitHub(routes([("test", conclusion), ("frontend", "success")])))
    assert passed == ["frontend"]


def test_a_job_still_running_on_the_batch_does_not_count():
    # A unique name with conclusion success, so only the status check keeps
    # it out (a duplicate or a non-success conclusion would hide that).
    table = routes()
    table[jobs_path()]["jobs"].append(job("frontend-still-running", "success", status="in_progress"))
    table[jobs_path()]["total_count"] += 1
    passed, _ = decide(FakeGitHub(table))
    assert "frontend-still-running" not in passed
    assert passed == ["frontend", "guards", "lock-resolve", "scope"]


def test_matrix_jobs_match_by_their_expanded_name_only():
    passed, _ = decide(FakeGitHub(routes(RUST_JOBS, workflow=RUST)), RUST)
    assert "Parity checks / ubuntu-latest / cli" in passed
    assert "Parity checks / windows-latest / cli" in passed
    assert "Rust / windows-latest" in passed
    # The near miss: cli passed, cli-live beside it failed.
    assert "Parity checks / ubuntu-latest / cli-live" not in passed
    assert not any("${{" in name for name in passed)


def test_a_name_listed_twice_in_one_attempt_is_ambiguous_and_runs():
    table = routes([("test", "success"), ("test", "failure"), ("frontend", "success")])
    assert decide(FakeGitHub(table))[0] == ["frontend"]
    table = routes([("test", "success"), ("test", "success")])
    assert decide(FakeGitHub(table))[0] == []


def test_a_job_from_another_head_does_not_count():
    table = routes()
    table[jobs_path()]["jobs"] = [job("frontend", "success", sha="0" * 39 + "1")]
    assert decide(FakeGitHub(table))[0] == []


def test_a_rerun_uses_the_latest_attempts_jobs():
    # Attempt 1 passed test; attempt 2 (the run's current attempt) failed it.
    table = routes([("test", "failure"), ("frontend", "success")], attempt=2)
    table[jobs_path(attempt=1)] = {"total_count": 2, "jobs": [job("test", "success"),
                                                             job("frontend", "success")]}
    github = FakeGitHub(table)
    assert decide(github)[0] == ["frontend"]
    assert jobs_path(attempt=1) not in github.calls


def test_every_page_of_jobs_is_read(monkeypatch):
    monkeypatch.setattr(batch, "PER_PAGE", 2)
    table = routes()
    names = [("scope", "success"), ("frontend", "success"), ("lock-resolve", "success")]
    table[jobs_path(page=1)] = {"total_count": 3, "jobs": [job(n, c) for n, c in names[:2]]}
    table[jobs_path(page=2)] = {"total_count": 3, "jobs": [job(n, c) for n, c in names[2:]]}
    assert decide(FakeGitHub(table))[0] == ["frontend", "lock-resolve", "scope"]


def test_a_short_jobs_listing_is_an_error():
    table = routes()
    table[jobs_path()]["total_count"] = len(CI_JOBS) + 5
    table[jobs_path(page=2)] = {"total_count": len(CI_JOBS) + 5, "jobs": []}
    passed, reason = decide(FakeGitHub(table))
    assert passed == [] and "jobs" in reason


@pytest.mark.parametrize("event, ref", [("pull_request", "refs/pull/912/merge"),
                                        ("merge_group", "refs/heads/gh-readonly-queue/master/x"),
                                        ("schedule", "refs/heads/master"),
                                        ("workflow_dispatch", "refs/heads/master"),
                                        ("push", "refs/heads/integrate/2026-10-23-batch-5")])
def test_anything_but_a_push_to_master_skips_nothing_and_asks_nothing(event, ref):
    github = FakeGitHub(routes())
    passed, reason = decide(github, event=event, ref=ref)
    assert passed == [] and github.calls == []
    assert "master push" in reason


@pytest.mark.parametrize("pulls", [[], [pull(), pull(number=913)]])
def test_zero_or_two_associated_pull_requests_skip_nothing(pulls):
    passed, reason = decide(FakeGitHub(routes(pulls=pulls)))
    assert passed == [] and f"{len(pulls)} pull requests" in reason


@pytest.mark.parametrize("changes, words", [
    ({"merged_at": None}, "not merged"),
    ({"merge_commit_sha": "1" * 40}, "merge commit"),
    ({"head": {"ref": "claude/some-change"}}, "integrate/"),
    ({"head": {"ref": "integrate"}}, "integrate/"),
    ({"head": {"repo": {"full_name": "someone/Pseudolife-MCP"}}}, "fork"),
    ({"head": {"repo": None}}, "fork"),
    ({"base": {"ref": "release"}}, "master"),
])
def test_a_pull_request_that_is_not_this_batch_merge_skips_nothing(changes, words):
    passed, reason = decide(FakeGitHub(routes(pulls=[pull(**changes)])))
    assert passed == [] and words in reason


def test_a_tree_mismatch_skips_nothing():
    passed, reason = decide(FakeGitHub(routes(head_tree="f" * 40)))
    assert passed == [] and "tree" in reason


@pytest.mark.parametrize("runs, words", [
    ([], "no completed"),
    ([run(status="in_progress")], "not completed"),
    # The newest run decides: an older green run never stands in for it.
    ([run(), run(RUN + 1, status="queued", created="2026-10-23T12:30:00Z")], "not completed"),
    ([run(workflow=RUST)], "no completed"),
    ([run(branch="integrate/2026-10-23-batch-4")], "no completed"),
    ([run(sha="2" * 40)], "no completed"),
    # The near miss: a fork can push the batch head to a branch of the same
    # name and open its own pull request; its run tested another merge.
    ([run(head_repository={"full_name": "someone/Pseudolife-MCP"})], "no completed"),
    ([run(head_repository=None)], "no completed"),
    ([run(head_repository={})], "no completed"),
    ([run(head_repository="Pseudogiant-xr/Pseudolife-MCP")], "no completed"),
])
def test_a_missing_or_unfinished_batch_run_skips_nothing(runs, words):
    passed, reason = decide(FakeGitHub(routes(runs=runs)))
    assert passed == [] and words in reason


def test_a_fork_run_never_stands_in_for_the_batch_run():
    # Same sha, same branch name, newer and green, but from a fork: the
    # batch's own run decides, and its failed job still runs.
    fork = run(RUN + 9, created="2026-10-23T12:45:00Z", head_repository={"full_name": "someone/Pseudolife-MCP"})
    table = routes([("test", "failure"), ("frontend", "success")], runs=[run(), fork])
    table[jobs_path(run=RUN + 9)] = {"total_count": 1, "jobs": [job("test", "success")]}
    github = FakeGitHub(table)
    assert decide(github)[0] == ["frontend"]
    assert jobs_path(run=RUN + 9) not in github.calls


def test_the_newest_completed_run_is_used():
    newer = run(RUN + 7, created="2026-10-23T12:30:00Z")
    table = routes(runs=[run(), newer])
    table[jobs_path(run=RUN + 7)] = {"total_count": 1, "jobs": [job("frontend", "success")]}
    assert decide(FakeGitHub(table))[0] == ["frontend"]


@pytest.mark.parametrize("error", [batch.ApiError("HTTP 403 Resource not accessible by integration"),
                                   urllib.error.URLError("timed out"), OSError("reset"),
                                   ValueError("Expecting value"), KeyError("tree")])
@pytest.mark.parametrize("step", ["pulls", "tree", "runs", "jobs"])
def test_any_api_failure_skips_nothing(error, step):
    table = routes()
    path = {"pulls": f"/repos/{REPO}/commits/{MERGE}/pulls",
            "tree": f"/repos/{REPO}/git/commits/{HEAD}",
            "runs": runs_path(), "jobs": jobs_path()}[step]
    table[path] = error
    passed, reason = decide(FakeGitHub(table))
    assert passed == [] and reason


@pytest.mark.parametrize("value", [{"unexpected": "shape"}, "text", [None], [{"number": 912}]])
def test_an_unexpected_response_shape_skips_nothing(value):
    table = routes(pulls=value)
    assert decide(FakeGitHub(table))[0] == []


def environment(tmp_path, **changes):
    output = tmp_path / "github_output"
    output.write_text("", encoding="utf-8")
    env = {"GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/master", "GITHUB_SHA": MERGE,
           "GITHUB_REPOSITORY": REPO, "GITHUB_TOKEN": "fixture-token",
           "GITHUB_API_URL": "https://api.github.invalid"}
    env.update(changes)
    return output, {k: v for k, v in env.items() if v is not None}


def outputs(output):
    lines = output.read_text(encoding="utf-8").splitlines()
    assert len(lines) == 1 and lines[0].startswith("passed=")
    return json.loads(lines[0].removeprefix("passed="))


def test_main_writes_the_passed_jobs_as_one_line_of_json(tmp_path, monkeypatch, capsys):
    output, env = environment(tmp_path)
    for key, value in env.items():
        monkeypatch.setenv(key, value)
    table = routes()
    monkeypatch.setattr(batch, "github_get", lambda token, api: FakeGitHub(table))
    assert batch.main(["--workflow", CI, "--github-output", str(output)]) == 0
    assert outputs(output) == ["frontend", "guards", "lock-resolve", "scope"]
    printed = capsys.readouterr().out
    assert "skipping 4 job(s) batch #912 passed" in printed


def test_main_without_a_token_skips_nothing(tmp_path, monkeypatch, capsys):
    output, env = environment(tmp_path, GITHUB_TOKEN=None)
    monkeypatch.delenv("GITHUB_TOKEN", raising=False)
    for key, value in env.items():
        monkeypatch.setenv(key, value)
    assert batch.main(["--workflow", CI, "--github-output", str(output)]) == 0
    assert outputs(output) == []
    assert "running every job: no GITHUB_TOKEN" in capsys.readouterr().out


def test_main_survives_an_http_error_and_skips_nothing(tmp_path, monkeypatch, capsys):
    output, env = environment(tmp_path)
    for key, value in env.items():
        monkeypatch.setenv(key, value)

    def refuse(request, timeout):
        raise urllib.error.HTTPError(request.full_url, 403, "Forbidden", {},
                                     io.BytesIO(b'{"message": "Resource not accessible"}'))

    monkeypatch.setattr(batch.urllib.request, "urlopen", refuse)
    assert batch.main(["--workflow", CI, "--github-output", str(output)]) == 0
    assert outputs(output) == []
    printed = capsys.readouterr().out
    assert printed.count("\n") == 1 and "running every job" in printed and "403" in printed


def test_main_survives_a_bug_and_skips_nothing(tmp_path, monkeypatch, capsys):
    output, env = environment(tmp_path)
    for key, value in env.items():
        monkeypatch.setenv(key, value)

    def broken(*args, **kwargs):
        raise RuntimeError("unexpected")

    monkeypatch.setattr(batch, "decide", broken)
    assert batch.main(["--workflow", CI, "--github-output", str(output)]) == 0
    assert outputs(output) == []
    assert "running every job" in capsys.readouterr().out


def test_the_request_carries_the_token_and_the_api_version(monkeypatch):
    seen = {}

    class Response(io.BytesIO):
        def __enter__(self):
            return self

        def __exit__(self, *exc):
            return False

    def capture(request, timeout):
        seen["url"], seen["headers"], seen["timeout"] = request.full_url, dict(request.header_items()), timeout
        return Response(b'{"ok": true}')

    monkeypatch.setattr(batch.urllib.request, "urlopen", capture)
    get = batch.github_get("fixture-token", "https://api.github.invalid/")
    assert get(f"/repos/{REPO}/commits/{MERGE}/pulls") == {"ok": True}
    assert seen["url"] == f"https://api.github.invalid/repos/{REPO}/commits/{MERGE}/pulls"
    assert seen["headers"]["Authorization"] == "Bearer fixture-token"
    assert seen["headers"]["Accept"] == "application/vnd.github+json"
    assert seen["headers"]["X-github-api-version"] == "2022-11-28"
    assert 0 < seen["timeout"] <= 60


# The workflows: both scope jobs run the script on a master push only, with
# the least privilege it needs, and never fail because of it.

def load(name):
    return yaml.safe_load((WORKFLOWS / name).read_text(encoding="utf-8"))


SCOPE_PERMISSIONS = {"contents": "read", "actions": "read", "pull-requests": "read"}


@pytest.mark.parametrize("name, scope_id", [("ci.yml", "scope"), ("rust.yml", "scope")])
def test_both_scope_jobs_ask_on_a_master_push_only(name, scope_id):
    workflow = load(name)
    assert workflow["permissions"] == {"contents": "read"}
    scope = workflow["jobs"][scope_id]
    assert scope["permissions"] == SCOPE_PERMISSIONS
    for job_id, job in workflow["jobs"].items():
        if name == "rust.yml" and job_id == "stress-report":
            assert job["permissions"] == {"contents": "read", "actions": "read"}
        elif job_id != scope_id:
            assert "permissions" not in job, job_id
    assert scope["outputs"]["batch_passed"] == "${{ steps.batch.outputs.passed }}"
    step = next(s for s in scope["steps"] if s.get("id") == "batch")
    assert step["if"] == "github.event_name == 'push' && github.ref == 'refs/heads/master'"
    # A crash leaves the output empty, which runs everything; it must not
    # fail scope, which would fail rust.yml's parity matrix closed.
    assert step["continue-on-error"] is True
    assert step["env"] == {"GITHUB_TOKEN": "${{ github.token }}"}
    extra = (["--require-step", "guards=Tree-wide guards",
              "--require-step", "guards=Live tests that read rust/ files"] if name == "ci.yml" else [])
    assert shlex.split(step["run"]) == ["python3", "ops/ci_batch_passed.py", "--workflow",
                                        f".github/workflows/{name}", "--github-output", "$GITHUB_OUTPUT",
                                        *extra]
    checkout = next(s for s in scope["steps"] if uses_action(s, "actions/checkout"))
    assert scope["steps"].index(checkout) < scope["steps"].index(step)


PASSED = "fromJSON(needs.scope.outputs.batch_passed || '[]')"
# test-lite-linux left with the lite tier (the Python freeze, 14 November 2026),
# lock-resolve with the Python daemon image (30 November 2026).
# The halves of a suite ask for its gate, which passes only when both did.
CI_LANES = {"test-half": "test", "test-lite-windows-half": "test-lite-windows",
            "test-lite-macos": "test-lite-macos", "frontend": "frontend"}


@pytest.mark.parametrize("job, lane", CI_LANES.items())
def test_each_ci_lane_skips_only_on_its_own_batch_pass(job, lane):
    job = load("ci.yml")["jobs"][job]
    assert job["needs"] == "scope"
    condition = job["if"]
    # Exact element match on the lane's own job name, so test never matches
    # test-lite-windows; `|| '[]'` keeps a failed or empty scope running it.
    assert f"!contains({PASSED}, '{lane}')" in condition
    assert condition.startswith("${{ !cancelled() && ")
    assert "github.event_name" not in condition


def test_ci_jobs_outside_the_lanes_keep_their_conditions():
    jobs = load("ci.yml")["jobs"]
    assert jobs["guards"]["if"] == "needs.scope.outputs.python == 'false'"
    assert jobs["test-windows-nightly"]["if"] == ("github.event_name == 'schedule' || "
                                                  "(github.event_name == 'workflow_dispatch' && "
                                                  "inputs.lane != 'test-lite-macos')")
    assert "needs" not in jobs["test-windows-nightly"]


def test_rust_skips_only_the_image_check_and_parity_pairs():
    jobs = load("rust.yml")["jobs"]
    consulted = {job_id for job_id, job in jobs.items() if "batch_passed" in str(job.get("if", ""))}
    assert consulted == {"daemon-image"}
    assert f"!contains({PASSED}, 'Rust daemon / disposable image')" in jobs["daemon-image"]["if"]
    assert jobs["daemon-image"]["name"] == "Rust daemon / disposable image"
    # The Rust job, the builds and the gate never read it directly: the
    # Rust job always runs, parity-checks takes the passed pairs through
    # scope's parity matrix (parity_scope.pruned) and the three builds
    # through scope's `builds` output (parity_scope.builds_needed).
    for job_id in ("rust", "candidate", "candidate-harness", "fixtures", "parity", "parity-checks"):
        assert "batch_passed" not in json.dumps(jobs[job_id].get("if", "")), job_id


# A master push skips the same-tree builds and guards only in the exact case:
# a merged integrate/* batch whose head has the pushed tree and whose own run
# passed those jobs (and, for guards, the steps the push would run). These
# tests chain the decision above into what each workflow does with it
# (parity_scope's `builds` output, the guards steps' conditions), so dropping
# a check in decide() turns them red, not only the unit cases.

GUARDS_MARKER = "The merged batch passed guards on this tree"
GUARDS_WORK = ["actions/checkout", "actions/setup-python",
               "Install the test tooling", "Tree-wide guards",
               "Live tests that read rust/ files"]
# guards on a Rust-only batch: both steps a batch merge's push runs passed.
RUST_ONLY_GUARDS = [("Set up job", "success"), ("Tree-wide guards", "success"),
                    ("Documentation guards and readers", "skipped"),
                    ("Live tests that read rust/ files", "success")]
# guards on a docs-only batch (say rust/CUTOVER.md alone): only the
# documentation step ran, while its master push runs the other two.
DOCS_ONLY_GUARDS = [("Set up job", "success"), ("Tree-wide guards", "skipped"),
                    ("Documentation guards and readers", "success"),
                    ("Live tests that read rust/ files", "skipped")]


def ci_jobs(guards_steps=RUST_ONLY_GUARDS, guards="success"):
    return [(name, guards, guards_steps) if name == "guards" else (name, result) for name, result in CI_JOBS]


def ci_required_steps():
    """--require-step as ci.yml's scope passes it."""
    step = next(s for s in load("ci.yml")["jobs"]["scope"]["steps"] if s.get("id") == "batch")
    words = shlex.split(step["run"])
    required = {}
    for index, word in enumerate(words):
        if word == "--require-step":
            job_name, _, step_name = words[index + 1].partition("=")
            required[job_name] = (*required.get(job_name, ()), step_name)
    return required


def decide_ci(github):
    return decide(github, required_steps=ci_required_steps())


def rust_batch_jobs(failed=()):
    from rust.ci import parity_scope
    static = {(pair["os"], pair["suite"]) for pair in parity_scope.STATIC_EXCLUDE}
    names = (["Scope", "Rust / ubuntu-latest", "Rust / windows-latest", "Rust daemon / disposable image",
              "Parity / ubuntu-latest", "Parity / windows-latest"] + parity_scope.build_names()
             + [parity_scope.check_name(os_name, suite) for suite in parity_scope.SUITES
                for os_name in parity_scope.SYSTEMS if (os_name, suite) not in static])
    return [(name, "failure" if name in failed else "success") for name in names]


def builds_output(tmp_path, passed):
    from rust.ci import parity_scope
    output = tmp_path / "github_output"
    assert parity_scope.main(["--event", "push", "--batch-passed", json.dumps(passed),
                              "--github-output", str(output)]) == 0
    lines = output.read_text(encoding="utf-8").splitlines()
    return dict(line.split("=", 1) for line in lines[2:])


def guards_steps_that_run(passed, outputs=None):
    """The guards steps GitHub runs for these scope outputs, each `if`
    evaluated by ci_budget's GitHub expression evaluator."""
    from rust.ci.ci_budget import Evaluator, condition_text

    values = {"batch_passed": json.dumps(passed), "python": "false", "docs": "", "rust_only": "true",
              **(outputs or {})}

    class ScopeOutputs(Evaluator):
        def lookup(self, path):
            if path[:3] == ["needs", "scope", "outputs"]:
                return values.get(path[3], "")
            return super().lookup(path)

        def call(self, name):
            if name == "fromJSON":
                self.take()
                data = self.disjunction()
                assert self.peek(")")
                self.take()
                return json.loads(data)
            return super().call(name)

    ran = []
    for step in load("ci.yml")["jobs"]["guards"]["steps"]:
        result = ScopeOutputs("push", ["scope"], set()).run(condition_text(step.get("if", "true")))
        assert result in (True, False), (step, result)
        if result:
            ran.append(step.get("name") or pinned_action(step.get("uses")) or step.get("uses"))
    return ran


def test_the_exact_case_skips_the_builds_and_the_guards_steps(tmp_path):
    ci, reason = decide_ci(FakeGitHub(routes(ci_jobs())))
    assert "guards" in ci, reason
    assert guards_steps_that_run(ci) == [GUARDS_MARKER]
    rust, reason = decide(FakeGitHub(routes(rust_batch_jobs(), workflow=RUST)), workflow=RUST)
    # The batch passed the Linux cli shard too, so nothing replays migrate_flat.
    assert builds_output(tmp_path, rust) == {"parity_any": "false", "builds": "false",
                                             "migrate_flat": "false"}, reason


NEAR_MISSES = {
    "tree mismatch": dict(head_tree="f" * 40),
    "not an integrate/ merge": dict(pulls=[pull(head={"ref": "ci/some-feature"})]),
    "direct push": dict(pulls=[]),
    "another commit's merge": dict(pulls=[pull(merge_commit_sha="3" * 40)]),
    "batch run unfinished": dict(runs=[run(status="in_progress")]),
}


@pytest.mark.parametrize("case", sorted(NEAR_MISSES))
def test_a_near_miss_runs_the_builds_and_guards(tmp_path, case):
    ci, reason = decide_ci(FakeGitHub(routes(ci_jobs(), **NEAR_MISSES[case])))
    assert ci == [], reason
    assert guards_steps_that_run(ci) == GUARDS_WORK
    rust_routes = routes(rust_batch_jobs(), workflow=RUST, **NEAR_MISSES[case])
    if case == "batch run unfinished":
        rust_routes[runs_path(RUST)]["workflow_runs"] = [run(workflow=RUST, status="in_progress")]
    rust, reason = decide(FakeGitHub(rust_routes), workflow=RUST)
    assert rust == [], reason
    assert builds_output(tmp_path, rust) == {"parity_any": "true", "builds": "true", "migrate_flat": "true"}


@pytest.mark.parametrize("conclusion", ["failure", "cancelled", "skipped"])
def test_a_guards_job_the_batch_did_not_pass_runs_on_the_push(conclusion):
    ci, _ = decide_ci(FakeGitHub(routes(ci_jobs(guards=conclusion))))
    assert "guards" not in ci and "lock-resolve" in ci
    assert guards_steps_that_run(ci) == GUARDS_WORK


@pytest.mark.parametrize("steps", [
    DOCS_ONLY_GUARDS,
    # Either step a batch merge's push runs, skipped or failed on the batch.
    [("Tree-wide guards", "success"), ("Live tests that read rust/ files", "skipped")],
    [("Tree-wide guards", "failure"), ("Live tests that read rust/ files", "success")],
    [("Live tests that read rust/ files", "success")],
    # A step listed twice is ambiguous; a job without a steps list proves nothing.
    [("Tree-wide guards", "success"), ("Tree-wide guards", "success"),
     ("Live tests that read rust/ files", "success")],
    None,
])
def test_guards_counts_only_when_the_batch_ran_the_steps_the_push_runs(steps):
    ci, _ = decide_ci(FakeGitHub(routes(ci_jobs(guards_steps=steps))))
    assert "guards" not in ci and "lock-resolve" in ci
    assert guards_steps_that_run(ci) == GUARDS_WORK


def test_a_listing_without_steps_counts_every_job_but_guards():
    # The batch #912 listing carries no steps; only guards asks for any.
    passed, _ = decide_ci(FakeGitHub(routes()))
    assert passed == ["frontend", "lock-resolve", "scope"]


def test_the_required_steps_are_the_guards_steps_a_batch_merges_push_runs():
    steps = {step.get("name") for step in load("ci.yml")["jobs"]["guards"]["steps"]}
    required = ci_required_steps()
    assert required == {"guards": ("Tree-wide guards", "Live tests that read rust/ files")}
    assert set(required["guards"]) <= steps


@pytest.mark.parametrize("failed", ["Candidate / windows-latest", "Fixtures / ubuntu-latest",
                                    "Candidate harness / ubuntu-latest",
                                    "Parity checks / windows-latest / cli"])
def test_a_build_or_pair_the_batch_did_not_pass_builds_all_six(tmp_path, failed):
    rust, _ = decide(FakeGitHub(routes(rust_batch_jobs(failed=(failed,)), workflow=RUST)), workflow=RUST)
    assert failed not in rust and "Rust / ubuntu-latest" in rust
    assert builds_output(tmp_path, rust)["builds"] == "true"


def test_the_guards_job_still_runs_and_succeeds_when_its_steps_skip():
    # The nightly reads guards' success on a push as "scope skipped the
    # Python lanes" (ops/ci_push_passed.py --not-if-job-passed guards), so
    # the batch check sits on the steps, never on the job.
    workflow = load("ci.yml")
    guards = workflow["jobs"]["guards"]
    assert guards["if"] == "needs.scope.outputs.python == 'false'"
    steps = guards["steps"]
    assert steps[0]["name"] == GUARDS_MARKER
    assert steps[0]["if"] == f"${{{{ contains({PASSED}, 'guards') }}}}"
    for step in steps[1:]:
        assert step["if"].endswith(f"!contains({PASSED}, 'guards') }}}}"), step
    nightly = next(s for s in workflow["jobs"]["scope"]["steps"] if s.get("id") == "push")
    assert nightly["run"].split()[-2:] == ["--not-if-job-passed", "guards"]


@pytest.mark.parametrize("outputs", [{"batch_passed": ""}, {"batch_passed": "[]"}])
def test_a_failed_or_empty_scope_runs_every_guards_step(outputs):
    assert guards_steps_that_run([], outputs) == GUARDS_WORK


SETUP = ["actions/checkout", "actions/setup-python", "Install the test tooling"]


@pytest.mark.parametrize("outputs, expected", [
    ({"docs": "docs", "rust_only": ""}, [*SETUP, "Documentation guards and readers"]),
    ({"rust_only": ""}, [*SETUP, "Tree-wide guards"]),
])
def test_without_batch_proof_the_steps_keep_their_own_conditions(outputs, expected):
    assert guards_steps_that_run([], outputs) == expected


def set_push_env(monkeypatch, github):
    monkeypatch.setenv("GITHUB_TOKEN", "token")
    monkeypatch.setattr(batch, "github_get", lambda token, api: github)
    for name, value in {"GITHUB_REPOSITORY": REPO, "GITHUB_EVENT_NAME": "push",
                        "GITHUB_REF": "refs/heads/master", "GITHUB_SHA": MERGE}.items():
        monkeypatch.setenv(name, value)


@pytest.mark.parametrize("argument", ["guards", "=Tree-wide guards", "guards=", ""])
def test_a_malformed_required_step_skips_nothing(tmp_path, monkeypatch, capsys, argument):
    set_push_env(monkeypatch, FakeGitHub(routes(ci_jobs())))
    output = tmp_path / "out"
    assert batch.main(["--workflow", CI, "--github-output", str(output), "--require-step", argument]) == 0
    assert output.read_text(encoding="utf-8") == "passed=[]\n"
    assert "running every job" in capsys.readouterr().out


def test_main_passes_the_required_steps_through(tmp_path, monkeypatch):
    set_push_env(monkeypatch, FakeGitHub(routes(ci_jobs(guards_steps=DOCS_ONLY_GUARDS))))
    output = tmp_path / "out"
    arguments = ["--workflow", CI, "--github-output", str(output)]
    assert batch.main(arguments) == 0
    assert "guards" in json.loads(output.read_text(encoding="utf-8").removeprefix("passed="))
    output.unlink()
    assert batch.main([*arguments, "--require-step", "guards=Tree-wide guards"]) == 0
    assert "guards" not in json.loads(output.read_text(encoding="utf-8").removeprefix("passed="))


# The macOS job asked for early (`python ops/integrate.py mac`): a manual run of
# ci.yml on the batch's head stands in for the job the batch's own run skips.
# `merge` lets a batch through on it, so only the exact case counts.

MAC = "test-lite-macos"
EARLY_RUN = 52200156391
MAC_STEPS = [("Set up job", "success"), *((step, "success") for step in batch.EARLY_JOBS[CI][MAC])]
FORK = {"full_name": "someone/Pseudolife-MCP"}


def early_runs_path():
    return (f"/repos/{REPO}/actions/workflows/ci.yml/runs"
            f"?event=workflow_dispatch&head_sha={HEAD}&per_page=100")


def early_run(run_id=EARLY_RUN, **changes):
    created = changes.pop("created", "2026-10-23T11:30:00Z")
    return {**run(run_id, created=created), "event": "workflow_dispatch", **changes}


def mac_job(conclusion="success", **changes):
    return {**job(MAC, conclusion, steps=MAC_STEPS), **changes}


def early_routes(runs=None, jobs=None):
    """GitHub's answers: the manual runs of the head, and each run's jobs. A
    lane run lists the jobs it skipped beside the macOS job."""
    runs = [early_run()] if runs is None else runs
    jobs = {EARLY_RUN: [mac_job()]} if jobs is None else jobs
    table = {early_runs_path(): {"total_count": len(runs), "workflow_runs": runs}}
    for entry in runs:
        listed = [job("scope", "skipped"), job("test", "skipped"), *jobs.get(entry["id"], [])]
        table[jobs_path(entry["id"], entry["run_attempt"])] = {"total_count": len(listed), "jobs": listed}
    return table


def early(table):
    return batch.early_job(FakeGitHub(table), repo=REPO, workflow=CI, branch=BRANCH, head_sha=HEAD, job=MAC)


def test_a_macos_job_asked_for_early_and_passed_counts():
    found = early(early_routes())
    assert (found.state, found.run) == ("passed", EARLY_RUN)


@pytest.mark.parametrize("change", [
    {"head_sha": "0" * 40}, {"head_branch": "integrate/2026-10-23-batch-4"}, {"head_branch": "master"},
    {"path": ".github/workflows/other.yml"}, {"path": "ci.yml"}, {"event": "pull_request"}, {"event": "push"},
    {"head_repository": FORK}, {"head_repository": None},
], ids=str)
def test_a_run_of_another_commit_branch_workflow_event_or_repository_is_not_the_batchs(change):
    # GitHub filters by commit and event; the answer is not taken on trust.
    assert early(early_routes([early_run(**change)])).state == "none"


@pytest.mark.parametrize("found, state", [
    ([mac_job(conclusion)], "ended") for conclusion in
    ("failure", "cancelled", "timed_out", "neutral", "action_required", "startup_failure", "stale", None)
] + [
    ([mac_job("skipped")], "none"), ([], "none"),
    ([mac_job(None, status="queued")], "waiting"), ([mac_job(None, status="in_progress")], "waiting"),
    # A conclusion on a job GitHub does not call completed is not its result.
    ([mac_job(status="in_progress")], "waiting"),
    ([mac_job(steps=[])], "ended"), ([{k: v for k, v in mac_job().items() if k != "steps"}], "ended"),
    ([job(MAC, "success", steps=MAC_STEPS[:-1])], "ended"),
    ([job(MAC, "success", steps=[*MAC_STEPS[:-1], (MAC_STEPS[-1][0], "skipped")])], "ended"),
    ([job(MAC, "success", steps=[*MAC_STEPS, MAC_STEPS[-1]])], "ended"),
], ids=str)
def test_an_early_job_without_a_full_pass_never_counts(found, state):
    assert early(early_routes(jobs={EARLY_RUN: found})).state == state


@pytest.mark.parametrize("found", [[mac_job(), mac_job()], [mac_job(), mac_job("failure")],
                                   [mac_job(head_sha="0" * 40)]], ids=["twice", "twice-one-red", "another-commit"])
def test_an_early_run_that_cannot_be_read_is_no_result(found):
    with pytest.raises(batch.NotABatchPass):
        early(early_routes(jobs={EARLY_RUN: found}))


@pytest.mark.parametrize("answer", [{"total_count": 2, "workflow_runs": [early_run()]}, {"workflow_runs": []},
                                    {"total_count": 1}, [], "text", batch.ApiError("HTTP 502")], ids=str)
def test_a_listing_that_cannot_be_read_is_no_result(answer):
    with pytest.raises((batch.NotABatchPass, batch.ApiError)):
        early({**early_routes(), early_runs_path(): answer})


@pytest.mark.parametrize("newer, state", [
    ([mac_job("failure")], "ended"), ([mac_job("cancelled")], "ended"), ([mac_job(None, status="queued")], "waiting"),
    ([mac_job("skipped")], "passed"),       # a manual run that was not asked for the job
])
def test_the_newest_run_asked_for_the_job_decides_alone(newer, state):
    runs = [early_run(), early_run(EARLY_RUN + 1, created="2026-10-23T11:50:00Z")]
    assert early(early_routes(runs, {EARLY_RUN: [mac_job()], EARLY_RUN + 1: newer})).state == state


def test_only_the_latest_attempt_of_a_run_counts():
    table = early_routes([early_run(run_attempt=2)], {EARLY_RUN: [mac_job("cancelled")]})
    table[jobs_path(EARLY_RUN, 1)] = {"total_count": 1, "jobs": [mac_job()]}
    assert early(table).state == "ended"


def test_a_run_that_lists_no_job_yet_is_waited_for():
    assert early(early_routes([early_run(status="queued")], {})).state == "waiting"


def test_the_named_test_steps_are_the_macos_jobs_own():
    # A step that installs or prepares is not named; every step that runs the
    # job's tests is, so a pass says that they ran.
    steps = load("ci.yml")["jobs"][MAC]["steps"]
    running = [step["name"] for step in steps
               if "python -m pytest " in step.get("run", "") or "cargo test " in step.get("run", "")]
    assert tuple(running) == batch.EARLY_JOBS[CI][MAC]


ALL_LANES = [("frontend", "success"), ("scope", "success"), ("test", "success"), (MAC, "skipped")]


def test_the_master_push_does_not_repeat_a_macos_job_that_passed_early():
    table = {**routes(ALL_LANES), **early_routes()}
    assert decide(FakeGitHub(table))[0] == ["frontend", "scope", "test", MAC]


@pytest.mark.parametrize("own", ["failure", "cancelled", "neutral", None])
def test_an_early_pass_stands_in_only_for_a_job_the_batch_skipped(own):
    table = {**routes([*ALL_LANES[:-1], (MAC, own)]), **early_routes()}
    assert decide(FakeGitHub(table))[0] == ["frontend", "scope", "test"]


@pytest.mark.parametrize("answers", [
    early_routes(jobs={EARLY_RUN: [mac_job("failure")]}), early_routes([]), {},
    {early_runs_path(): batch.ApiError("HTTP 502")},
], ids=["failed", "none", "unreadable", "error"])
def test_without_an_early_pass_the_master_push_runs_the_macos_job(answers):
    assert decide(FakeGitHub({**routes(ALL_LANES), **answers}))[0] == ["frontend", "scope", "test"]


def test_no_job_of_another_workflow_is_taken_from_a_manual_run():
    assert set(batch.EARLY_JOBS) == {CI} and set(batch.EARLY_JOBS[CI]) == {MAC}
    github = FakeGitHub(routes([(MAC, "skipped"), ("Scope", "success")], workflow=RUST))
    assert decide(github, RUST)[0] == ["Scope"]
    assert not any("workflow_dispatch" in call for call in github.calls)


def early_flag(tmp_path, monkeypatch, table, **changes):
    output, env = environment(tmp_path, **{"GITHUB_EVENT_NAME": "pull_request", "HEAD_REF": BRANCH,
                                           "HEAD_SHA": HEAD, **changes})
    for name, value in env.items():
        monkeypatch.setenv(name, value)
    monkeypatch.setattr(batch, "github_get", lambda token, api: FakeGitHub(table))
    assert batch.main(["--workflow", CI, "--github-output", str(output), "--early-job", MAC]) == 0
    return output.read_text(encoding="utf-8")


@pytest.mark.parametrize("found, flag", [
    ([mac_job()], "true"), ([mac_job(None, status="queued")], "true"),
    ([mac_job("failure")], "false"), ([mac_job("cancelled")], "false"), ([mac_job("skipped")], "false"),
], ids=["passed", "waiting", "failed", "cancelled", "not-asked"])
def test_scope_starts_no_second_mac_while_the_early_one_may_pass(tmp_path, monkeypatch, found, flag):
    assert early_flag(tmp_path, monkeypatch, early_routes(jobs={EARLY_RUN: found})) == f"early={flag}\n"


@pytest.mark.parametrize("changes, table", [
    ({"HEAD_REF": "feature"}, None), ({"GITHUB_EVENT_NAME": "push"}, None), ({"GITHUB_TOKEN": ""}, None),
    ({"HEAD_SHA": "0" * 40}, None), ({}, {}),
], ids=["ordinary-branch", "push", "no-token", "another-head", "unreadable"])
def test_scope_starts_the_macos_job_whenever_the_early_one_is_in_doubt(tmp_path, monkeypatch, changes, table):
    assert early_flag(tmp_path, monkeypatch, early_routes() if table is None else table, **changes) == "early=false\n"


def test_only_the_macos_job_runs_when_it_is_asked_for_alone():
    workflow = load("ci.yml")
    events = workflow.get("on", workflow.get(True))
    lane = events["workflow_dispatch"]["inputs"]["lane"]
    assert lane["type"] == "choice" and lane["options"] == ["all", MAC] and lane["default"] == "all"
    jobs = workflow["jobs"]
    for name, entry in jobs.items():
        if name == MAC:
            # It must not know why it runs: early or not, the tests are the same.
            assert "inputs." not in json.dumps(entry)
        elif name == "guards":
            # Skipped with scope: an empty output is not 'false'.
            assert entry["if"] == "needs.scope.outputs.python == 'false'" and entry["needs"] == "scope"
        else:
            assert f"inputs.lane != '{MAC}'" in entry["if"], name
    assert "inputs." not in json.dumps({k: v for k, v in workflow.items() if k not in ("jobs", "on", True)})


def test_scope_asks_about_the_early_job_on_a_batchs_pull_request_only():
    workflow = load("ci.yml")
    scope, mac = workflow["jobs"]["scope"], workflow["jobs"][MAC]
    step = next(s for s in scope["steps"] if s.get("id") == "mac_early")
    assert step["if"] == "github.event_name == 'pull_request' && startsWith(github.head_ref, 'integrate/')"
    assert step["continue-on-error"] is True
    assert step["env"] == {"GITHUB_TOKEN": "${{ github.token }}", "HEAD_REF": "${{ github.head_ref }}",
                           "HEAD_SHA": "${{ github.event.pull_request.head.sha }}"}
    assert shlex.split(step["run"]) == ["python3", "ops/ci_batch_passed.py", "--workflow", CI, "--github-output",
                                        "$GITHUB_OUTPUT", "--early-job", MAC]
    assert scope["outputs"]["mac_early"] == "${{ steps.mac_early.outputs.early }}"
    # Only an exact 'true' skips the job: a failed scope or step starts it.
    assert "needs.scope.outputs.mac_early != 'true'" in mac["if"]
