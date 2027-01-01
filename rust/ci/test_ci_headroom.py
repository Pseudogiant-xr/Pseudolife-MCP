"""The headroom check reads recorded runs and names every job near a bound.

Every run here is a recorded GitHub Actions response (trimmed), kept in
ci_headroom_fixtures.json: no test calls GitHub."""
import copy
import io
import json
import zipfile
from datetime import datetime, timezone
from pathlib import Path

import pytest

import ci_budget
import ci_headroom
from ci_headroom import Bounds, Finding, Reading

FIXTURES = json.loads((Path(__file__).with_name("ci_headroom_fixtures.json")).read_text(encoding="utf-8"))
NOW = datetime(2026, 11, 26, 9, 0, tzinfo=timezone.utc)

# The shapes of ops/ci_tests.sh's bound: one 50-minute bound for every
# selection (master before #2012), one per selection (#2012), and one bound
# with no frozen selection (the frozen test files deleted, 29 November 2026).
ONE_BOUND = """\
frozen=()
if [[ "${PSEUDOLIFE_CI_INCLUDE_FROZEN:-}" == true ]]; then
    frozen=(--include-frozen)
fi
/usr/bin/time -v -o ci-results/process.txt \\
    timeout --signal=ABRT --kill-after=60s 50m \\
    python -m pytest -p ops.pytest_failure_lines ${frozen[@]+"${frozen[@]}"} -q -n 2
"""
TWO_BOUNDS = """\
frozen=()
bound=50m
if [[ "${PSEUDOLIFE_CI_INCLUDE_FROZEN:-}" == true ]]; then
    frozen=(--include-frozen)
    bound=72m
fi
/usr/bin/time -v -o ci-results/process.txt \\
    timeout --signal=ABRT --kill-after=60s "$bound" \\
    python -m pytest -p ops.pytest_failure_lines ${frozen[@]+"${frozen[@]}"} -q -n 2
"""

LIVE_ONLY = """\
/usr/bin/time -v -o ci-results/process.txt \\
    timeout --signal=ABRT --kill-after=60s 50m \\
    python -m pytest -p ops.pytest_failure_lines ${profile[@]+"${profile[@]}"} -q -n 2
"""

HALVES = """\
bound=50m
if [[ "${1:-}" == --half ]]; then
    bound=24m
fi
/usr/bin/time -v -o ci-results/process.txt \\
    timeout --signal=ABRT --kill-after=60s "$bound" \\
    python -m pytest -p ops.pytest_failure_lines ${profile[@]+"${profile[@]}"} -q -n 2
"""

# The jobs of the recorded runs, with the bounds #2012 leaves on master.
CI = {"jobs": {
    "scope": {"runs-on": "ubuntu-latest", "timeout-minutes": 15, "steps": [{"run": "true"}]},
    "test": {"runs-on": "ubuntu-latest", "timeout-minutes": 87,
             "steps": [{"name": "Tests", "run": "bash ops/ci_tests.sh"}]},
    "test-lite-windows": {"runs-on": "windows-latest", "timeout-minutes": 40, "steps": [{"run": "true"}]},
}}
RUST = {"jobs": {
    "scope": {"name": "Scope", "timeout-minutes": 5, "steps": [{"run": "true"}]},
    "rust": {"name": "Rust / ${{ matrix.os }}",
             "strategy": {"matrix": {"os": ["ubuntu-latest", "windows-latest"]}},
             "timeout-minutes": "${{ github.event_name == 'pull_request' && needs.scope.outputs.full == 'false' && 100 || 75 }}",
             "steps": [{"run": "true"}]},
    "candidate": {"name": "Candidate / ${{ matrix.os }}",
                  "strategy": {"matrix": {"os": ["ubuntu-latest", "windows-latest"]}},
                  "timeout-minutes": 25, "steps": [{"run": "true"}]},
    "parity-checks": {"name": "Parity checks / ${{ matrix.os }} / ${{ matrix.suite }}",
                      "strategy": {"matrix": {"os": ["ubuntu-latest", "windows-latest"], "suite": ["cli"],
                                              "include": [{"suite": "cli", "job_timeout": 35}]}},
                      "timeout-minutes": "${{ matrix.job_timeout || 210 }}", "steps": [{"run": "true"}]},
}}


def bounds(script=TWO_BOUNDS, ci=CI, rust=RUST):
    return Bounds({"ci.yml": copy.deepcopy(ci), "rust.yml": copy.deepcopy(rust)}, script)


def runs(workflow=None):
    return [run for run in FIXTURES["runs"] if workflow in (None, run["workflow"])]


def recorded_diagnostics(run):
    """The diagnostics the recorded artifacts hold, as read_runs reads them."""
    artifacts = FIXTURES["artifacts"].get(str(run["id"]), [])

    def diagnostics(job):
        artifact = ci_headroom.artifact_for(job, artifacts)
        if artifact is None:
            return None
        members = FIXTURES["members"][str(artifact["id"])]
        return members["cpu.txt"], members["process.txt"]
    return diagnostics


def read(checked: Bounds) -> Reading:
    reading = Reading()
    for run in runs():
        ci_headroom.examine(checked, run["workflow"], run, run["jobs"], recorded_diagnostics(run), reading)
    return reading


def table(reading):
    return sorted((f.workflow, f.job, f.kind, f.selection, f.run_id, f.attempt, f.bound,
                   round(f.share * 100)) for f in reading.findings)


# --- the recorded runs, against both shapes of the bound ----------------------

def test_the_25_november_frozen_run_was_near_the_old_bound():
    # 49:18 of pytest against the 50 minutes it ran under: the near miss
    # nothing noticed before the 0.26.0 cut lost three attempts.
    pytest_rows = [row for row in table(read(bounds(ONE_BOUND))) if row[2] == "pytest"]
    assert pytest_rows == [
        ("ci.yml", "test", "pytest", "frozen-inclusive", 45512966117, 1, 50.0, 100),
        ("ci.yml", "test", "pytest", "frozen-inclusive", 45512966117, 2, 50.0, 99),
        ("ci.yml", "test", "pytest", "frozen-inclusive", 45747873168, 2, 50.0, 101),
        ("ci.yml", "test", "pytest", "frozen-inclusive", 45747873168, 3, 50.0, 100),
    ]


def test_the_frozen_runs_clear_the_72_minute_bound():
    found = read(bounds(TWO_BOUNDS))
    assert [row for row in table(found) if row[2] == "pytest" or row[1] == "test"] == []


def test_a_frozen_inclusive_run_is_not_near_a_bound_that_no_longer_exists():
    # The recorded frozen-inclusive runs were near the old 50-minute bound;
    # once the script has no frozen selection they are not findings, and
    # their retained findings lapse, rather than counting against the live
    # files' bound or failing the check.
    # Nor is its job near the job timeout cut back for the live files alone.
    ci = copy.deepcopy(CI)
    ci["jobs"]["test"]["timeout-minutes"] = 65
    found = read(bounds(LIVE_ONLY, ci=ci))
    assert [row for row in table(found) if row[2] == "pytest" or row[1] == "test"] == []
    # The same runs at that timeout are findings while the selection exists.
    assert [row for row in table(read(bounds(ONE_BOUND, ci=ci))) if row[2] == "job" and row[1] == "test"]
    retained = [f for f in read(bounds(ONE_BOUND)).findings if f.kind == "pytest"]
    assert retained and all(f.selection == "frozen-inclusive" for f in retained)
    assert [ci_headroom.still_holds(bounds(LIVE_ONLY), f) for f in retained] == [None] * len(retained)


def test_the_recorded_windows_near_misses_are_named():
    # Today's numbers with #2012 on master: the four Windows bounds the
    # 2026-11-12..26 survey found above 80% (test-lite-windows is listed
    # once although filter=all repeats it under each attempt).
    assert table(read(bounds(TWO_BOUNDS))) == [
        ("ci.yml", "test-lite-windows", "job", "", 45512966117, 1, 40.0, 87),
        ("ci.yml", "test-lite-windows", "job", "", 45747873168, 1, 40.0, 91),
        ("rust.yml", "Parity checks / windows-latest / cli", "job", "", 45533353153, 1, 35.0, 84),
        ("rust.yml", "Rust / windows-latest", "job", "", 45052267402, 1, 75.0, 96),
        ("rust.yml", "Rust / windows-latest", "job", "", 45106587399, 1, 100.0, 90),
    ]


def test_a_finding_names_its_run_cpu_and_share():
    found = [f for f in read(bounds(ONE_BOUND)).findings if f.kind == "pytest" and f.run_id == 45512966117
             and f.attempt == 2]
    assert len(found) == 1
    finding = found[0]
    assert finding.cpu == "AMD EPYC 7763 64-Core Processor"
    assert finding.job_id == 138890627461 and finding.minutes == pytest.approx(49.30, abs=0.01)
    assert not finding.killed and finding.note == ""
    body = ci_headroom.render([finding], NOW)
    assert "AMD EPYC 7763 64-Core Processor" in body and "**99%**" in body
    assert "actions/runs/45512966117/job/138890627461" in body


def test_a_killed_run_is_reported_as_a_lower_bound():
    killed = [f for f in read(bounds(ONE_BOUND)).findings if f.kind == "pytest" and f.killed]
    assert sorted((f.run_id, f.attempt) for f in killed) == [(45512966117, 1), (45747873168, 2), (45747873168, 3)]
    assert all(f.note.startswith("killed by the bound it ran under") for f in killed)


def test_a_job_that_never_reached_a_runner_is_not_measured():
    # Candidate / windows-latest of run 43507789403 sat 29 minutes in the
    # queue and was cancelled with no step run: its times are the queue's.
    candidate = [job for run in runs("rust.yml") for job in run["jobs"]
                 if job["name"] == "Candidate / windows-latest"]
    assert len(candidate) == 1 and candidate[0]["steps"] == []
    assert ci_headroom.minutes_between(candidate[0]["started_at"], candidate[0]["completed_at"]) > 25
    assert not any(f.job.startswith("Candidate") for f in read(bounds()).findings)


def test_each_attempt_reads_its_own_artifact():
    run = next(run for run in runs("ci.yml") if run["id"] == 45747873168)
    artifacts = FIXTURES["artifacts"]["45747873168"]
    tests = sorted((job for job in run["jobs"] if job["name"] == "test"), key=lambda job: job["run_attempt"])
    picked = [ci_headroom.artifact_for(job, artifacts)["id"] for job in tests]
    assert len(set(picked)) == 3
    cpus = [ci_headroom.parse_cpu(FIXTURES["members"][str(artifact)]["cpu.txt"]) for artifact in picked]
    assert cpus == ["INTEL(R) XEON(R) PLATINUM 8573C", "AMD EPYC 7763 64-Core Processor",
                    "AMD EPYC 7763 64-Core Processor"]


def test_two_artifacts_in_one_job_window_are_not_guessed_between():
    job = {"started_at": "2026-11-26T03:00:00Z", "completed_at": "2026-11-26T04:00:00Z"}
    one = {"name": "test-diagnostics", "created_at": "2026-11-26T03:59:00Z", "id": 1}
    assert ci_headroom.artifact_for(job, [one])["id"] == 1
    assert ci_headroom.artifact_for(job, [one, dict(one, id=2)]) is None
    assert ci_headroom.artifact_for(job, [dict(one, expired=True)]) is None
    assert ci_headroom.artifact_for(job, [dict(one, name="test-lite-windows-results")]) is None


def test_each_half_of_the_suite_reads_its_own_artifact():
    # Both halves run and upload at the same time, so only the name tells
    # their diagnostics apart.
    window = {"started_at": "2026-12-28T03:00:00Z", "completed_at": "2026-12-28T03:20:00Z"}
    both = [{"name": f"test-diagnostics-{half}", "created_at": "2026-12-28T03:19:00Z", "id": half} for half in (1, 2)]
    for half in (1, 2):
        assert ci_headroom.artifact_for({**window, "name": f"test half {half}"}, both)["id"] == half
    assert ci_headroom.artifact_for({**window, "name": "test"}, both) is None


def test_a_run_from_before_the_halves_is_not_measured_against_the_gate():
    # `test` was the whole suite and is now a gate of a few seconds: its old
    # half-hour runs, read the day after the change or kept in the issue,
    # are no near miss of the gate's five minutes.
    ci = copy.deepcopy(CI)
    ci["jobs"]["test"] = {"runs-on": "ubuntu-latest", "timeout-minutes": 5, "steps": [{"run": "true"}]}
    today = bounds(ONE_BOUND, ci=ci)
    assert [f for f in read(today).findings if f.job == "test" and f.kind == "job"] == []
    before = copy.deepcopy(CI)
    before["jobs"]["test"]["timeout-minutes"] = 65
    kept = [f for f in read(bounds(ONE_BOUND, ci=before)).findings if f.job == "test" and f.kind == "job"]
    assert kept and [ci_headroom.still_holds(today, f) for f in kept] == [None] * len(kept)
    # A run close to today's bound still counts, also one stopped just past it.
    assert not ci_headroom.outlived(5.2, 5)


# --- bounds -------------------------------------------------------------------

def test_the_rust_job_bound_follows_the_run():
    checked = bounds()
    ordinary = {"event": "pull_request", "head_branch": "t3/some-fix"}
    batch = {"event": "pull_request", "head_branch": "integrate/2026-11-26-batch-1"}
    for run, minutes in ((ordinary, 100.0), (batch, 75.0), ({"event": "push", "head_branch": "master"}, 75.0),
                         ({"event": "schedule", "head_branch": "master"}, 75.0)):
        assert checked.job("rust.yml", "Rust / windows-latest", run)[1:] == (minutes, ""), run


def test_a_matrix_timeout_takes_its_combination():
    assert bounds().job("rust.yml", "Parity checks / windows-latest / cli", {"event": "push"})[1:] == (35.0, "")


def test_an_unresolved_timeout_takes_its_smallest_number_and_says_so():
    rust = copy.deepcopy(RUST)
    rust["jobs"]["rust"]["timeout-minutes"] = "${{ needs.plan.outputs.slow == 'true' && 120 || 60 }}"
    assert bounds(rust=rust).job("rust.yml", "Rust / windows-latest", {"event": "push"})[1:] == (
        60.0, "smallest of 60/120 (unresolved)")


def test_a_name_from_an_unexpanded_matrix_is_placed_by_its_template():
    rust = copy.deepcopy(RUST)
    rust["jobs"]["stress"] = {"name": "Stress / ${{ inputs.os }} / ${{ matrix.iteration }}",
                              "strategy": {"matrix": {"iteration": "${{ fromJSON(needs.plan.outputs.loop) }}"}},
                              "timeout-minutes": 45, "steps": [{"run": "true"}]}
    assert bounds(rust=rust).job("rust.yml", "Stress / windows-latest / 7", {"event": "workflow_dispatch"})[1] == 45.0
    assert bounds(rust=rust).job("rust.yml", "Frozen judge probes / windows-latest", {"event": "push"}) is None


def test_a_job_without_a_timeout_has_githubs_default():
    ci = copy.deepcopy(CI)
    del ci["jobs"]["scope"]["timeout-minutes"]
    assert bounds(ci=ci).job("ci.yml", "scope", {"event": "push"})[1:] == (360.0, "GitHub's default")


def test_both_shapes_of_the_pytest_bound_are_read():
    assert ci_headroom.pytest_bounds(ONE_BOUND) == {"live": 50, "frozen-inclusive": 50}
    assert ci_headroom.pytest_bounds(TWO_BOUNDS) == {"live": 50, "frozen-inclusive": 72}
    assert ci_headroom.pytest_bounds(LIVE_ONLY) == {"live": 50}
    # CI runs only halves, so a half's bound is the one its runs can near.
    assert ci_headroom.pytest_bounds(HALVES) == {"live": 24}
    assert Bounds.from_checkout().pytest == {"live": 24}
    with pytest.raises(ValueError):
        ci_headroom.pytest_bounds(HALVES.replace("    bound=24m\n", ""))
    with pytest.raises(ValueError):
        ci_headroom.pytest_bounds(TWO_BOUNDS.replace('"$bound"', "$BOUND"))


def test_the_checkout_bounds_are_readable():
    # ops/ci_tests.sh and every workflow job this checkout defines.
    checked = Bounds.from_checkout()
    assert set(checked.pytest) == {"live"}
    assert any(shape.runs_ci_tests for shape in checked.shapes["ci.yml"])
    for workflow in ("ci.yml", "rust.yml"):
        for shape in checked.shapes[workflow]:
            for name, combo in shape.combos.items():
                for run in ({"event": "push"}, {"event": "pull_request", "head_branch": "t3/x"}):
                    bound, note = ci_headroom.job_bound(workflow, shape, combo, run)
                    assert bound is not None and bound > 0, (workflow, name, note)


# --- what an artifact holds ---------------------------------------------------

def test_process_records_give_selection_time_and_kill():
    killed = FIXTURES["members"]["15088089826"]["process.txt"]
    parsed = ci_headroom.parse_process(killed)
    assert parsed.selection == "frozen-inclusive" and parsed.killed and parsed.minutes == pytest.approx(50.47, abs=0.01)
    live = killed.replace(" --include-frozen", "").replace("Exit status: 124", "Exit status: 1")
    assert ci_headroom.parse_process(live).selection == "live" and not ci_headroom.parse_process(live).killed
    assert ci_headroom.parse_process("Command being timed: \"make\"\n") is None
    assert ci_headroom.parse_process("") is None


def test_the_cpu_name_is_reduced_to_plain_text():
    assert ci_headroom.parse_cpu("Model name:   AMD EPYC 7763 64-Core Processor\n") == "AMD EPYC 7763 64-Core Processor"
    assert ci_headroom.parse_cpu("Model name: Evil | [x](http://e) <b>\n") == "Evil  x(httpe) b"
    assert ci_headroom.parse_cpu("Model name: " + "A" * 300) == "A" * 80
    assert ci_headroom.parse_cpu("no model here") == "not recorded"


def test_only_the_two_members_are_read_each_under_its_cap():
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as bundle:
        bundle.writestr("cpu.txt", "Model name: X\n")
        bundle.writestr("process.txt", "x" * (ci_headroom.MEMBER_BYTES + 1))
        bundle.writestr("junit.xml", "<testsuite/>")
    assert ci_headroom.read_members(buffer.getvalue()) == {"cpu.txt": "Model name: X\n"}


# --- reading runs through the API ---------------------------------------------

class Recorded:
    """Serves the recorded responses; counts what it was asked for."""

    def __init__(self, fork=False, issues=()):
        self.fork, self.issues, self.calls, self.writes = fork, [dict(issue) for issue in issues], [], []

    def pages(self, path, key):
        self.calls.append(path)
        if "/workflows/" in path:
            workflow = path.split("/workflows/")[1].split("/")[0]
            listed = copy.deepcopy(runs(workflow))
            if self.fork:
                for run in listed:
                    run["head_repository"] = {"full_name": "someone/fork"}
            return listed
        if path.endswith("&per_page=30") and "/jobs?" in path:
            run_id = int(path.split("/runs/")[1].split("/")[0])
            return next(run["jobs"] for run in runs() if run["id"] == run_id)
        if "/artifacts?" in path:
            return FIXTURES["artifacts"][path.split("/runs/")[1].split("/")[0]]
        if "/issues?" in path:
            return [issue for issue in self.issues if issue["state"] == "open"]
        raise AssertionError(path)

    def bytes(self, path):
        self.calls.append(path)
        members = FIXTURES["members"][path.split("/artifacts/")[1].split("/")[0]]
        buffer = io.BytesIO()
        with zipfile.ZipFile(buffer, "w") as bundle:
            for name, text in members.items():
                bundle.writestr(name, text)
        return buffer.getvalue()

    def json(self, path, *, method="GET", fields=None):
        self.writes.append((method, path, fields))
        if method == "POST" and path.endswith("/issues"):
            issue = {"number": 900 + len(self.issues), "title": fields["title"], "body": fields["body"],
                     "state": "open", "user": {"login": ci_headroom.AUTHOR}}
            self.issues.append(issue)
            return issue
        number = int(path.split("/issues/")[1].split("/")[0])
        issue = next(issue for issue in self.issues if issue["number"] == number)
        if method == "PATCH":
            issue.update(fields)
        return {}


def test_read_runs_reads_the_recorded_runs_and_their_artifacts():
    github = Recorded()
    reading = ci_headroom.read_runs(github, bounds(ONE_BOUND), NOW)
    assert table(reading) == table(read(bounds(ONE_BOUND)))
    downloads = [call for call in github.calls if call.endswith("/zip")]
    assert len(downloads) == 5   # one per `test` attempt in the two ci.yml runs


def test_an_oversized_artifact_is_not_downloaded(monkeypatch):
    large = copy.deepcopy(FIXTURES)
    for listed in large["artifacts"].values():
        for artifact in listed:
            artifact["size_in_bytes"] = ci_headroom.ARTIFACT_BYTES + 1
    monkeypatch.setitem(globals(), "FIXTURES", large)
    github = Recorded()
    reading = ci_headroom.read_runs(github, bounds(ONE_BOUND), NOW)
    assert not any(call.endswith("/zip") for call in github.calls)
    assert [f for f in reading.findings if f.kind == "pytest"] == []


def test_a_first_attempt_too_short_to_near_a_bound_is_not_listed():
    # Run 45533353153 took about an hour; the smallest rust.yml bound in
    # these fixtures is Scope's 5 minutes, so 3 minutes is under 80% of it.
    checked = bounds()
    run = dict(next(run for run in runs("rust.yml") if run["id"] == 45533353153),
               run_started_at="2026-11-25T02:29:52Z")
    assert ci_headroom.shortest_bound(checked, "rust.yml", run) == 5.0
    assert ci_headroom.too_short(checked, "rust.yml", dict(run, updated_at="2026-11-25T02:32:51Z"))
    assert not ci_headroom.too_short(checked, "rust.yml", dict(run, updated_at="2026-11-25T02:33:53Z"))
    # A later attempt's times leave out the earlier attempts' jobs.
    assert not ci_headroom.too_short(checked, "rust.yml", dict(run, updated_at="2026-11-25T02:30:00Z", run_attempt=2))
    assert not ci_headroom.too_short(checked, "rust.yml", {"run_attempt": 1, "event": "push"})


def test_a_short_run_costs_no_jobs_call(monkeypatch):
    short = copy.deepcopy(FIXTURES)
    for run in short["runs"]:
        run.update(run_started_at=run["created_at"], updated_at=run["created_at"], run_attempt=1)
    monkeypatch.setitem(globals(), "FIXTURES", short)
    github = Recorded()
    reading = ci_headroom.read_runs(github, bounds(), datetime(2026, 11, 1, tzinfo=timezone.utc), NOW)
    assert reading.findings == [] and reading.short == len(runs())
    assert not any("/jobs?" in call for call in github.calls)


def test_an_unreadable_artifact_costs_its_reading_not_the_pass(monkeypatch):
    class Broken(Recorded):
        def bytes(self, path):
            raise ci_headroom.GitHubError("gh api repos/x failed: HTTP 410: artifact expired")
    reading = ci_headroom.read_runs(Broken(), bounds(ONE_BOUND), NOW)
    assert [f for f in reading.findings if f.kind == "pytest"] == []
    assert len(reading.unreadable) == 5
    assert "HTTP 410: artifact expired" in ci_headroom.summary(reading)
    assert table(reading) == [row for row in table(read(bounds(ONE_BOUND))) if row[2] == "job"]


def test_a_workflow_github_does_not_know_yet_is_skipped_and_named():
    # ci-headroom.yml itself, run from its own branch before it merges:
    # GitHub answers 404 for its runs (found by the first live run, 26 Nov).
    class Unregistered(Recorded):
        def pages(self, path, key):
            if "/workflows/ci.yml/" in path:
                raise ci_headroom.GitHubError("gh api --paginate repos/x failed: gh: Not Found (HTTP 404)")
            return super().pages(path, key)
    reading = ci_headroom.read_runs(Unregistered(), bounds(), NOW)
    assert reading.unlisted == ["ci.yml"]
    assert {f.workflow for f in reading.findings} == {"rust.yml"}
    assert "not on the default branch yet): ci.yml" in ci_headroom.summary(reading)

    class Limited(Recorded):
        def pages(self, path, key):
            raise ci_headroom.GitHubError("gh api failed: HTTP 403: API rate limit exceeded")
    with pytest.raises(ci_headroom.GitHubError, match="rate limit"):
        ci_headroom.read_runs(Limited(), bounds(), NOW)


def test_a_failed_gh_call_names_gh_s_own_reason(monkeypatch):
    class Done:
        returncode, stdout, stderr = 1, b"", b"HTTP 403: API rate limit exceeded for installation\n"
    monkeypatch.setattr(ci_headroom.subprocess, "run", lambda *args, **kwargs: Done())
    with pytest.raises(ci_headroom.GitHubError, match="API rate limit exceeded"):
        ci_headroom.GitHub().pages("repos/x/actions/runs", "workflow_runs")


def fake_gh(monkeypatch, recorded: Recorded, *, fault=None):
    """Stand in for the `gh` CLI through subprocess.run, with no network."""
    commands: list[list[str]] = []
    attempts: dict[str, int] = {}

    class Done:
        def __init__(self, returncode: int, stdout: bytes, stderr: bytes = b""):
            self.returncode, self.stdout, self.stderr = returncode, stdout, stderr

    def run(command, *, input=None, capture_output=False):  # noqa: A002
        assert command[:2] == ["gh", "api"] and capture_output, command
        commands.append(list(command))
        if "--paginate" in command:
            assert "--slurp" in command and "--jq" not in command, command
            path = command[-1]
            attempts[path] = attempts.get(path, 0) + 1
            if fault is not None:
                failed = fault("GET", path, attempts[path])
                if failed is not None:
                    return Done(*failed)
            key = ("workflow_runs" if "/workflows/" in path else
                   "jobs" if "/jobs?" in path else
                   "artifacts" if "/artifacts?" in path else "")
            items = recorded.pages(path, key)
            chunks = [items[:1], items[1:]] if len(items) > 1 else [items]
            slurped = chunks if not key else [{key: chunk} for chunk in chunks]
            return Done(0, json.dumps(slurped).encode("utf-8"))
        if "-X" in command:
            method = command[command.index("-X") + 1]
            path = command[command.index("-X") + 2]
            attempts[f"{method} {path}"] = attempts.get(f"{method} {path}", 0) + 1
            if fault is not None:
                failed = fault(method, path, attempts[f"{method} {path}"])
                if failed is not None:
                    return Done(*failed)
            fields = json.loads(input.decode("utf-8")) if input is not None else None
            out = recorded.json(path, method=method, fields=fields)
            return Done(0, json.dumps(out).encode("utf-8") if out is not None else b"")
        path = command[2]
        attempts[path] = attempts.get(path, 0) + 1
        if fault is not None:
            failed = fault("GET", path, attempts[path])
            if failed is not None:
                return Done(*failed)
        return Done(0, recorded.bytes(path))

    monkeypatch.setattr(ci_headroom.subprocess, "run", run)
    return commands


def test_jobs_ask_for_30_per_page_while_other_listings_keep_100(monkeypatch):
    recorded = Recorded()
    fake_gh(monkeypatch, recorded)
    waits: list[float] = []
    github = ci_headroom.GitHub(sleep=waits.append)
    reading = ci_headroom.read_runs(github, bounds(ONE_BOUND), NOW, NOW)
    ci_headroom.sync(github, bounds(ONE_BOUND), reading.findings, NOW, missed=len(reading.unreadable_runs))

    jobs_calls = [call for call in recorded.calls if "/jobs?" in call]
    run_calls = [call for call in recorded.calls if "/workflows/" in call]
    artifact_calls = [call for call in recorded.calls if "/artifacts?" in call]
    issue_calls = [call for call in recorded.calls if "/issues?" in call]
    assert jobs_calls and all(call.endswith("filter=all&per_page=30") for call in jobs_calls)
    assert run_calls and all(call.endswith("&per_page=100") for call in run_calls)
    assert artifact_calls and all(call.endswith("?per_page=100") for call in artifact_calls)
    assert issue_calls and all(call.endswith("&per_page=100") for call in issue_calls)
    assert waits == []


@pytest.mark.parametrize("stderr", [
    b"gh: Server Error (HTTP 502)\n",
    b"gh: Service Unavailable (HTTP 503)\n",
    b"gh: Gateway Timeout (HTTP 504)\n",
    b"gh: Internal Server Error (HTTP 500)\n",
    b"gh: HTTP 502\n",
])
def test_a_server_error_is_retried_and_recovers_without_partial_duplicates(monkeypatch, stderr):
    # First two attempts fail with HTTP 5xx (the first after printing page 1
    # of jobs to stdout); the third succeeds and yields clean, unduplicated data.
    recorded = Recorded()
    target_run = runs("rust.yml")[0]
    partial = json.dumps([{"jobs": [target_run["jobs"][0]]}]).encode("utf-8")

    def fault(method, path, attempt):
        if f"/runs/{target_run['id']}/jobs?" in path and attempt < 3:
            return (1, partial if attempt == 1 else b"", stderr)
        return None

    fake_gh(monkeypatch, recorded, fault=fault)
    waits: list[float] = []
    github = ci_headroom.GitHub(sleep=waits.append)
    reading = ci_headroom.read_runs(github, bounds(TWO_BOUNDS), NOW, NOW)
    assert reading.unreadable_runs == {}
    assert table(reading) == table(read(bounds(TWO_BOUNDS)))
    assert len(waits) == 2 and all(wait > 0 for wait in waits)


def test_a_run_whose_jobs_keep_returning_5xx_is_skipped_named_and_never_written_in_part(monkeypatch):
    # Run 45533353153 has a near-miss job ("Parity checks / windows-latest / cli").
    # The stand-in `gh` writes that job (page 1) to stdout and then fails on
    # page 2 with HTTP 502 on every attempt. Nothing from that run may be
    # recorded as a finding; the other runs still proceed, the summary names
    # the run and marks the figures incomplete, and sync never closes an open
    # issue on an incomplete pass.
    recorded = Recorded()
    failing = next(run for run in runs("rust.yml") if run["id"] == 45533353153)
    partial_with_finding = json.dumps([{"jobs": failing["jobs"]}]).encode("utf-8")
    seen_attempts = 0

    def fault(method, path, attempt):
        nonlocal seen_attempts
        if f"/runs/{failing['id']}/jobs?" in path:
            seen_attempts = attempt
            return (1, partial_with_finding, b"gh: Server Error (HTTP 502)\n")
        return None

    fake_gh(monkeypatch, recorded, fault=fault)
    waits: list[float] = []
    github = ci_headroom.GitHub(sleep=waits.append)
    reading = ci_headroom.read_runs(github, bounds(TWO_BOUNDS), NOW, NOW)

    assert seen_attempts == ci_headroom.SERVER_ERROR_ATTEMPTS
    assert len(waits) == ci_headroom.SERVER_ERROR_ATTEMPTS - 1
    assert all(f.run_id != failing["id"] for f in reading.findings)
    expected_other = [row for row in table(read(bounds(TWO_BOUNDS))) if row[4] != failing["id"]]
    assert table(reading) == expected_other and expected_other
    assert f"rust.yml run {failing['id']}" in reading.unreadable_runs

    text = ci_headroom.summary(reading)
    first_line = text.splitlines()[0]
    assert "1 run unreadable" in first_line and "incomplete" in first_line
    assert f"rust.yml run {failing['id']}" in text and "HTTP 502" in text

    # Sync opens the issue with the other runs' findings and marks it incomplete.
    action = ci_headroom.sync(github, bounds(TWO_BOUNDS), reading.findings, NOW,
                              missed=len(reading.unreadable_runs))
    assert action.startswith("opened #900") and "1 run unreadable" in action
    issue = recorded.issues[0]
    assert str(failing["id"]) not in issue["body"]
    assert "1 run could not be read" in issue["body"]
    assert ci_headroom.parse_missed(issue["body"]) == 1

    # A subsequent complete pass clears the incomplete notice.
    action = ci_headroom.sync(github, bounds(TWO_BOUNDS), reading.findings, NOW, missed=0)
    assert action.startswith("updated #900")
    assert "could not be read" not in issue["body"]
    assert ci_headroom.parse_missed(issue["body"]) == 0

    # An open issue is never closed when a run was missed (all older findings aged out);
    # instead it is updated to clear stale findings and show the incomplete notice,
    # stays unchanged on a repeated incomplete pass, and closes on the next complete pass.
    later = datetime(2026, 12, 11, 9, 0, tzinfo=timezone.utc)
    action = ci_headroom.sync(github, bounds(TWO_BOUNDS), [], later, missed=1)
    assert action == "updated #900 with 0 findings; 1 run unreadable"
    assert issue["state"] == "open"
    assert ci_headroom.parse_state(issue["body"]) == []
    assert ci_headroom.parse_missed(issue["body"]) == 1
    assert "1 run could not be read" in issue["body"]
    assert "stays open until a complete check" in issue["body"]
    assert "test-lite-windows" not in issue["body"]

    writes_before = len(recorded.writes)
    action = ci_headroom.sync(github, bounds(TWO_BOUNDS), [], later, missed=1)
    assert action == "#900 unchanged (0 findings; 1 run unreadable)"
    assert len(recorded.writes) == writes_before

    action = ci_headroom.sync(github, bounds(TWO_BOUNDS), [], later, missed=0)
    assert action == "closed #900" and issue["state"] == "closed"


@pytest.mark.parametrize("stderr, match", [
    (b"HTTP 403: API rate limit exceeded for installation\n", "rate limit"),
    (b"gh: Forbidden (HTTP 403)\n", "403"),
    (b"gh: HTTP 403\n", "403"),
    (b"gh: Not Found (HTTP 404)\n", "404"),
    (b"gh: Too Many Requests (HTTP 429)\n", "429"),
    (b"gh: Bad credentials (HTTP 401)\n", "401"),
    (b"To get started with GitHub CLI, please run:  gh auth login\n", "gh auth login"),
])
def test_non_server_errors_stop_the_job_without_retry(monkeypatch, stderr, match):
    recorded = Recorded()
    target_run = runs("rust.yml")[0]
    seen_attempts = 0

    def fault(method, path, attempt):
        nonlocal seen_attempts
        if f"/runs/{target_run['id']}/jobs?" in path:
            seen_attempts = attempt
            return (1, b"", stderr)
        return None

    fake_gh(monkeypatch, recorded, fault=fault)
    waits: list[float] = []
    github = ci_headroom.GitHub(sleep=waits.append)
    with pytest.raises(ci_headroom.GitHubError, match=match):
        ci_headroom.read_runs(github, bounds(TWO_BOUNDS), NOW, NOW)
    assert seen_attempts == 1 and waits == []


def test_write_requests_never_retry_on_server_error(monkeypatch):
    recorded = Recorded()
    seen_attempts = 0

    def fault(method, path, attempt):
        nonlocal seen_attempts
        if method == "POST":
            seen_attempts = attempt
            return (1, b"", b"gh: Server Error (HTTP 502)\n")
        return None

    fake_gh(monkeypatch, recorded, fault=fault)
    waits: list[float] = []
    github = ci_headroom.GitHub(sleep=waits.append)
    with pytest.raises(ci_headroom.GitHubError, match="HTTP 502"):
        github.json(f"repos/{ci_headroom.REPOSITORY}/issues", method="POST",
                    fields={"title": "x", "body": "y"})
    assert seen_attempts == 1 and waits == []


def test_every_run_failing_with_server_error_fails_the_job(monkeypatch):
    recorded = Recorded()

    def fault(method, path, attempt):
        if "/jobs?" in path:
            return (1, b"", b"gh: Server Error (HTTP 502)\n")
        return None

    fake_gh(monkeypatch, recorded, fault=fault)
    waits: list[float] = []
    github = ci_headroom.GitHub(sleep=waits.append)
    with pytest.raises(ci_headroom.GitHubError, match="no run could be read"):
        ci_headroom.read_runs(github, bounds(TWO_BOUNDS), NOW, NOW)
    assert len(waits) == len(runs()) * (ci_headroom.SERVER_ERROR_ATTEMPTS - 1)


def test_no_eligible_runs_does_not_fail_as_all_failed(monkeypatch):
    recorded = Recorded(fork=True)
    fake_gh(monkeypatch, recorded)
    github = ci_headroom.GitHub(sleep=lambda _: None)
    reading = ci_headroom.read_runs(github, bounds(TWO_BOUNDS), NOW, NOW)
    assert reading.runs == 0 and reading.forks == len(runs()) and reading.unreadable_runs == {}


def test_the_issue_lists_at_most_its_worst_bounds():
    finding = current()[0]
    many = [Finding(**{**finding.__dict__, "job": f"job {n:02d}", "minutes": finding.bound * (0.8 + n / 200)})
            for n in range(ci_headroom.MAX_BOUNDS + 3)]
    rust = copy.deepcopy(RUST)
    for n in range(ci_headroom.MAX_BOUNDS + 3):
        rust["jobs"][f"j{n}"] = {"name": f"job {n:02d}", "timeout-minutes": finding.bound, "steps": [{"run": "true"}]}
    ci = copy.deepcopy(CI)
    ci["jobs"].update(rust["jobs"])
    kept = ci_headroom.merge(bounds(ci=ci), [], many, NOW)
    assert [f.job for f in kept] == [f"job {n:02d}" for n in range(ci_headroom.MAX_BOUNDS + 2, 2, -1)]
    assert len(ci_headroom.render(kept, NOW)) < 65_536


def test_a_rerun_of_an_older_run_is_read():
    # A rerun keeps its run's creation time: the listing covers the whole
    # retention window, one day per query, and keeps what was active since.
    class Listing:
        def __init__(self):
            self.paths = []

        def pages(self, path, key):
            self.paths.append(path)
            return [{"id": 1, "updated_at": "2026-11-26T08:00:00Z"},     # rerun today, created long ago
                    {"id": 2, "updated_at": "2026-11-20T08:00:00Z"},     # nothing since
                    {"id": 3}]
    listing = Listing()
    since = datetime(2026, 11, 24, 9, 0, tzinfo=timezone.utc)
    found = ci_headroom.recent_runs(listing, "ci.yml", since, NOW)
    assert sorted(run["id"] for run in found) == [1, 3]
    days = [path.split("created=")[1].split("&")[0] for path in listing.paths]
    assert days[0] == "2026-11-12" and days[-1] == "2026-11-26" and len(days) == ci_headroom.RETENTION_DAYS + 1


def test_a_bound_keeps_its_newest_near_miss():
    # Five older, worse runs must not push out the newest one: it decides
    # how long the bound stays listed.
    finding = current()[0]
    older = [Finding(**{**finding.__dict__, "run_id": n, "minutes": finding.bound * 0.95,
                        "completed_at": f"2026-11-2{n}T00:00:00Z"}) for n in range(5)]
    newest = Finding(**{**finding.__dict__, "run_id": 99, "minutes": finding.bound * 0.85,
                        "completed_at": "2026-11-26T00:00:00Z"})
    kept = ci_headroom.merge(bounds(), [], [*older, newest], NOW)
    assert newest in kept and len(kept) == ci_headroom.PER_BOUND + 1
    # Once the older ones age out the newest still holds the bound listed.
    later = datetime(2026, 12, 8, 12, 0, tzinfo=timezone.utc)
    assert ci_headroom.merge(bounds(), kept, [], later) == [newest]


def many_bounds(extra=3):
    """MAX_BOUNDS + extra bounds, each with one near miss, and checked bounds
    that define them all."""
    finding = current()[0]
    count = ci_headroom.MAX_BOUNDS + extra
    found = [Finding(**{**finding.__dict__, "job": f"job {n:02d}", "minutes": finding.bound * (0.8 + n / 200)})
             for n in range(count)]
    ci = copy.deepcopy(CI)
    for n in range(count):
        ci["jobs"][f"j{n}"] = {"name": f"job {n:02d}", "timeout-minutes": finding.bound, "steps": [{"run": "true"}]}
    return found, bounds(ci=ci)


def test_bounds_past_the_cap_are_counted_not_silently_dropped():
    found, checked = many_bounds()
    github = Recorded()
    assert ci_headroom.sync(github, checked, found, NOW) == (
        f"opened #900 with {ci_headroom.MAX_BOUNDS} findings; 3 more bounds not listed")
    body = github.issues[0]["body"]
    assert "3 more bounds had a run at 80% or more and are not listed" in body
    assert ci_headroom.parse_unlisted(body) == 3
    assert ci_headroom.sync(github, checked, found, NOW).endswith("unchanged (12 findings; 3 more bounds not listed)")
    # One fewer bound left out is a change the issue shows.
    assert ci_headroom.sync(github, checked, found[1:], NOW).startswith("updated #900")
    assert ci_headroom.parse_unlisted(github.issues[0]["body"]) == 2
    reading = Reading(findings=found)
    assert "15 bounds have a finding; the issue lists the worst 12 and says 3 more" in ci_headroom.summary(reading)


def test_the_unlisted_count_is_read_as_data():
    for body, count in (("", 0), ("<!-- ci-headroom-state {\"findings\": []} -->", 0),
                        ("<!-- ci-headroom-state {\"findings\": [], \"unlisted\": 4} -->", 4),
                        ("<!-- ci-headroom-state {\"findings\": [], \"unlisted\": -1} -->", 0),
                        ("<!-- ci-headroom-state {\"findings\": [], \"unlisted\": \"4\"} -->", 0)):
        assert ci_headroom.parse_unlisted(body) == count, body


def test_the_missed_count_is_read_as_data():
    for body, count in (("", 0), ("<!-- ci-headroom-state {\"findings\": []} -->", 0),
                        ("<!-- ci-headroom-state {\"findings\": [], \"missed\": 3} -->", 3),
                        ("<!-- ci-headroom-state {\"findings\": [], \"missed\": -1} -->", 0),
                        ("<!-- ci-headroom-state {\"findings\": [], \"missed\": true} -->", 0),
                        ("<!-- ci-headroom-state {\"findings\": [], \"missed\": \"3\"} -->", 0)):
        assert ci_headroom.parse_missed(body) == count, body


def test_sync_reads_at_most_its_days(monkeypatch):
    class Offline:
        def __init__(self):
            raise AssertionError("a refused sync reached GitHub")
    monkeypatch.setattr(ci_headroom, "GitHub", Offline)
    with pytest.raises(SystemExit) as refused:
        ci_headroom.main(["sync", "--days", str(ci_headroom.SYNC_DAYS + 1)])
    assert refused.value.code == 2


def test_a_forks_runs_are_never_read():
    # A fork's run carries its own workflow's job names and its branch's
    # artifacts: none of it reaches the issue.
    github = Recorded(fork=True)
    reading = ci_headroom.read_runs(github, bounds(ONE_BOUND), NOW)
    assert not any("/jobs?" in call or "/artifacts" in call for call in github.calls)
    assert reading.findings == [] and reading.forks == len(runs())


def test_a_rendered_cell_carries_no_markup():
    finding = Finding(**{**current()[0].__dict__, "job": "Rust / [x](https://e.example) @someone `y` <b>|",
                         "cpu": "AMD EPYC 7763 64-Core Processor"})
    row = next(line for line in ci_headroom.render([finding], NOW).splitlines() if "Rust / " in line)
    assert "Rust / ?x?(https://e.example) ?someone ?y? ?b??" in row
    for character in "[]@`<>":
        assert character not in row.split("|")[2], character


# --- the one issue ------------------------------------------------------------

def current(script=TWO_BOUNDS):
    return read(bounds(script)).findings


def test_findings_open_one_issue_and_a_rerun_changes_nothing():
    github = Recorded()
    assert ci_headroom.sync(github, bounds(), current(), NOW) == "opened #900 with 5 findings"
    (issue,) = github.issues
    assert issue["title"] == ci_headroom.TITLE
    assert ci_headroom.parse_state(issue["body"]) == ci_headroom.merge(bounds(), [], current(), NOW)
    assert ci_headroom.sync(github, bounds(), current(), NOW) == "#900 unchanged (5 findings)"
    assert len(github.writes) == 1


def test_an_earlier_finding_stays_until_its_bound_is_raised():
    github = Recorded()
    ci_headroom.sync(github, bounds(), current(), NOW)
    # The next day reads no new near miss: the issue keeps what it had.
    assert ci_headroom.sync(github, bounds(), [], NOW) == "#900 unchanged (5 findings)"
    raised = copy.deepcopy(CI)
    raised["jobs"]["test-lite-windows"]["timeout-minutes"] = 51
    assert ci_headroom.sync(github, bounds(ci=raised), [], NOW) == "updated #900 with 3 findings"
    assert not any(f.job == "test-lite-windows" for f in ci_headroom.parse_state(github.issues[0]["body"]))


def test_the_issue_closes_when_every_finding_aged_out():
    github = Recorded()
    ci_headroom.sync(github, bounds(), current(), NOW)
    later = datetime(2026, 12, 11, 9, 0, tzinfo=timezone.utc)
    assert ci_headroom.sync(github, bounds(), [], later) == "closed #900"
    assert github.issues[0]["state"] == "closed"
    assert ci_headroom.sync(github, bounds(), [], later) == "no finding; no issue open"


def test_an_issue_someone_else_opened_under_the_title_is_left_alone():
    other = {"number": 5, "title": ci_headroom.TITLE, "body": "", "state": "open", "user": {"login": "someone"}}
    github = Recorded(issues=[other])
    assert ci_headroom.sync(github, bounds(), current(), NOW) == "opened #901 with 5 findings"
    assert github.issues[0]["body"] == ""


def test_each_bound_keeps_its_worst_runs():
    finding = current()[0]
    many = [Finding(**{**finding.__dict__, "run_id": finding.run_id + n, "minutes": finding.bound * (0.81 + n / 100)})
            for n in range(9)]
    kept = ci_headroom.merge(bounds(), [], many, NOW)
    assert len(kept) == ci_headroom.PER_BOUND
    assert [round(f.share, 2) for f in kept] == [0.89, 0.88, 0.87, 0.86, 0.85]


@pytest.mark.parametrize("body", [
    "", "no state", "<!-- ci-headroom-state {not json} -->",
    '<!-- ci-headroom-state {"findings": [{"workflow": "ci.yml"}]} -->',
    '<!-- ci-headroom-state {"findings": "x"} -->',
    '<!-- ci-headroom-state {"findings": 5} -->',
    '<!-- ci-headroom-state {"findings": null} -->',
    '<!-- ci-headroom-state {"findings": [1, "x", null]} -->',
])
def test_a_malformed_state_is_ignored(body):
    assert ci_headroom.parse_state(body) == []


def test_a_state_field_of_the_wrong_type_drops_that_finding():
    good = ci_headroom.merge(bounds(), [], current(), NOW)
    state = json.loads(ci_headroom.STATE.search(ci_headroom.render(good, NOW)).group(1))
    state["findings"][0]["killed"] = "false"
    state["findings"][1]["minutes"] = -1
    # A time without a zone would fail merge()'s comparison every day.
    state["findings"][2]["completed_at"] = "2026-11-26"
    body = f"<!-- ci-headroom-state {json.dumps(state)} -->"
    assert ci_headroom.parse_state(body) == good[3:]
    ci_headroom.merge(bounds(), ci_headroom.parse_state(body), [], NOW)


def test_a_job_name_cannot_end_the_state_comment():
    finding = Finding(**{**current()[0].__dict__, "job": "x --> y | z"})
    body = ci_headroom.render([finding], NOW)
    assert ci_headroom.parse_state(body) == [finding]
    assert body.split("<!-- ci-headroom-state", 1)[1].count("-->") == 1


def test_the_report_names_what_no_workflow_defines_now():
    reading = Reading()
    run = dict(runs("rust.yml")[0], workflow="rust.yml")
    job = dict(run["jobs"][0], name="Frozen judge probes (report only) / windows-latest")
    ci_headroom.examine(bounds(), "rust.yml", run, [job], lambda job: None, reading)
    assert reading.unplaced == {"rust.yml: Frozen judge probes (report only) / windows-latest": 1}
    assert "renamed or removed" in ci_headroom.summary(reading)


def test_days_is_bounded_by_the_retention(monkeypatch):
    class Offline:
        def __init__(self):
            raise AssertionError("an out-of-range --days reached GitHub")
    monkeypatch.setattr(ci_headroom, "GitHub", Offline)
    for days in ("15", "0"):
        with pytest.raises(SystemExit) as refused:
            ci_headroom.main(["report", "--days", days])
        assert refused.value.code == 2


def test_two_templates_matching_one_name_place_it_nowhere():
    rust = copy.deepcopy(RUST)
    for job_id in ("one", "two"):
        rust["jobs"][job_id] = {"name": "Probe / ${{ inputs.os }}", "timeout-minutes": 5, "steps": [{"run": "true"}]}
    assert bounds(rust=rust).job("rust.yml", "Probe / windows-latest", {"event": "push"}) is None


def test_the_scheduled_workflow_alone_holds_issue_write():
    import yaml
    workflows = ci_headroom.WORKFLOWS
    headroom = yaml.safe_load((workflows / "ci-headroom.yml").read_text(encoding="utf-8"))
    # PyYAML reads the bare `on:` key as True.
    assert set(headroom[True]) == {"schedule", "workflow_dispatch"}
    assert headroom["permissions"] == {"contents": "read"}
    (job,) = headroom["jobs"].values()
    assert job["permissions"] == {"contents": "read", "actions": "read", "issues": "write"}
    assert any("rust/ci/ci_headroom.py sync" in str(step.get("run", "")) for step in job["steps"])
    assert "ci-headroom.yml" not in ci_budget.pull_request_workflows()
    for path in sorted(workflows.glob("*.y*ml")):
        if path.name != "ci-headroom.yml":
            assert "issues: write" not in path.read_text(encoding="utf-8"), path.name


def test_the_threshold_is_about_80_percent():
    assert ci_headroom.THRESHOLD == 0.8 and ci_budget.REPOSITORY == ci_headroom.REPOSITORY


# --- The real-Codex hook nightly (codex_hooks_watch.py) -------------------------

import codex_hooks_watch as watch  # noqa: E402
import real_codex_hooks  # noqa: E402

REPO = ci_headroom.REPOSITORY


@pytest.fixture(autouse=True)
def no_registry(monkeypatch):
    """No test reaches the npm registry: the release check reads it through
    real_codex_hooks.http_get."""
    def refuse(url, **_):
        raise AssertionError(f"a test reached the network: {url}")
    monkeypatch.setattr(real_codex_hooks, "http_get", refuse)


def release_at(version):
    """The registry check, answered with this latest version (or raising it)."""
    def newest(platforms, **_):
        if isinstance(version, Exception):
            raise version
        return version
    return lambda: watch.read_release(newest)
NIGHT = "2026-11-26T05:53:00Z"   # three hours before NOW


def nightly_run(run_id=7001, created=NIGHT, **changes):
    run = {"id": run_id, "created_at": created, "event": "schedule", "head_branch": "master",
           "head_repository": {"full_name": REPO}, "html_url": f"https://github.com/{REPO}/actions/runs/{run_id}"}
    run.update(changes)
    return run


def leg_job(leg, system, conclusion="success", failed=None):
    steps = [{"name": "Fetch Codex", "conclusion": "failure" if failed == "Fetch Codex" else "success"}]
    if failed and failed != "Fetch Codex":
        steps.append({"name": failed, "conclusion": "failure"})
    return {"id": hash((leg, system)) % 10**6, "name": watch.job_name(leg, system), "conclusion": conclusion,
            "html_url": f"https://github.com/{REPO}/actions/runs/7001/job/1", "steps": steps}


def result_zip(record):
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as bundle:
        bundle.writestr("result.json", json.dumps(record))
        bundle.writestr("logs/07-turn-approved.log", "hook: SessionStart\n")
    return buffer.getvalue()


class Nightly(Recorded):
    """The codex-hooks.yml runs, jobs and artifacts of one test."""

    def __init__(self, runs=(), jobs=(), results=None, issues=(), registered=True):
        super().__init__(issues=issues)
        self.runs_listed, self.jobs_listed = list(runs), list(jobs)
        self.results, self.registered = results or {}, registered

    def json(self, path, *, method="GET", fields=None):
        if method == "GET" and f"/workflows/{watch.WORKFLOW}/" in path:
            self.calls.append(path)
            if not self.registered:
                raise ci_headroom.GitHubError("gh api failed: Not Found (HTTP 404)")
            assert "event=schedule" in path and "branch=master" in path and "status=completed" in path
            return {"total_count": len(self.runs_listed), "workflow_runs": copy.deepcopy(self.runs_listed)}
        return super().json(path, method=method, fields=fields)

    def pages(self, path, key):
        # The runs are read from one page (json above), never paginated.
        assert f"/workflows/{watch.WORKFLOW}/" not in path, path
        if "/jobs?" in path:
            self.calls.append(path)
            return copy.deepcopy(self.jobs_listed)
        if "/artifacts?" in path:
            self.calls.append(path)
            return [{"id": 50 + i, "name": name, "size_in_bytes": 1000, "expired": False}
                    for i, name in enumerate(self.results)]
        return super().pages(path, key)

    def bytes(self, path):
        self.calls.append(path)
        number = int(path.split("/artifacts/")[1].split("/")[0])
        return result_zip(list(self.results.values())[number - 50])


def nightly_sync(github, now=NOW, latest=real_codex_hooks.PINNED):
    legs, note = watch.read_legs(github, REPO, now, ci_headroom.GitHubError, release=release_at(latest))
    return legs, note, watch.sync(github, REPO, ci_headroom.AUTHOR, legs, now)


def all_pass():
    return [leg_job(leg, system) for leg, system in watch.LEGS]


def test_the_headroom_check_places_the_nightlys_jobs():
    bounds_now = Bounds.from_checkout()
    run = {"event": "schedule", "head_branch": "master"}
    for name in (watch.job_name("pinned", "windows-latest"), watch.PLAN_JOB):
        shape, bound, _ = bounds_now.job(watch.WORKFLOW, name, run)
        assert bound and shape.job_id in ("hooks", "plan"), name
    # The job and artifact names the watch looks for are the workflow's.
    import yaml
    hooks = yaml.safe_load((ci_headroom.WORKFLOWS / watch.WORKFLOW).read_text(encoding="utf-8"))["jobs"]["hooks"]
    assert hooks["name"].replace("${{ matrix.leg }}", "pinned").replace("${{ matrix.os }}", "windows-latest") \
        .replace("${{ matrix.iteration }}", "1") == watch.job_name("pinned", "windows-latest")
    upload = next(step for step in hooks["steps"] if str(step.get("uses", "")).startswith("actions/upload-artifact@"))
    assert upload["with"]["name"].replace("${{ matrix.leg }}", "pinned").replace("${{ matrix.os }}", "windows-latest") \
        .replace("${{ matrix.iteration }}", "1") == watch.artifact_name("pinned", "windows-latest")
    assert "result.json" in upload["with"]["path"]


def test_an_unregistered_or_never_run_nightly_reports_nothing():
    for github in (Nightly(registered=False), Nightly(runs=[])):
        legs, note, done = nightly_sync(github)
        assert legs == [] and done == [] and github.writes == []
        assert "nothing to report" in note


def test_a_passing_nightly_opens_nothing():
    github = Nightly(runs=[nightly_run()], jobs=all_pass())
    legs, _, done = nightly_sync(github)
    assert [leg.state for leg in legs] == ["passed"] * 3
    assert github.writes == [] and not any(call.endswith("/zip") for call in github.calls)
    assert done == [f"{leg}/{system}: passed" for leg, system in watch.LEGS] + ["newest-release: passed"]


def test_the_nightly_reports_only_the_pinned_legs():
    # The nightly runs on master, where unpinned Codex never runs.
    assert watch.LEGS == (("pinned", "ubuntu-latest"), ("pinned", "windows-latest"))


def test_a_hook_failure_and_a_could_not_run_get_their_own_titles():
    jobs = all_pass()
    jobs[0] = leg_job("pinned", "ubuntu-latest", "failure", failed="Run the hook scenario")
    jobs[1] = leg_job("pinned", "windows-latest", "failure", failed="Fetch Codex")
    line = ("Real Codex hooks failed: pinned Codex 0.177.1 on ubuntu-latest: step 8 turn after the update: "
            "expected hook lines {'hook: SessionStart Failed': 3}; got none")
    results = {watch.artifact_name("pinned", "ubuntu-latest"): {"outcome": "failed", "message": line}}
    github = Nightly(runs=[nightly_run()], jobs=jobs, results=results)
    legs, _, _ = nightly_sync(github)
    titles = {issue["title"] for issue in github.issues}
    assert titles == {
        "Real Codex hooks nightly: pinned Codex on ubuntu-latest: hook test failed",
        "Real Codex hooks nightly: pinned Codex on windows-latest: could not run",
    }
    bodies = {issue["title"]: issue["body"] for issue in github.issues}
    assert line in bodies["Real Codex hooks nightly: pinned Codex on ubuntu-latest: hook test failed"]
    # No result.json: the failed step, from the jobs API.
    assert "step Fetch Codex ended failure; no result.json" in \
        bodies["Real Codex hooks nightly: pinned Codex on windows-latest: could not run"]
    assert legs[2].kind == "release" and legs[2].state == "passed"


def test_a_missing_job_or_a_stale_nightly_is_did_not_run():
    github = Nightly(runs=[nightly_run()], jobs=all_pass()[:1])
    legs, _, _ = nightly_sync(github)
    assert [leg.state for leg in legs] == ["passed", "did-not-run", "passed"]
    assert [issue["title"] for issue in github.issues] == [
        "Real Codex hooks nightly: pinned Codex on windows-latest: did not run"]
    stale = Nightly(runs=[nightly_run(created="2026-11-24T18:53:00Z")], jobs=all_pass())
    legs, note, _ = nightly_sync(stale)
    assert [leg.state for leg in legs[:2]] == ["did-not-run"] * 2 and "36 hours" in note
    assert not any("/jobs?" in call for call in stale.calls)
    assert len(stale.issues) == 2


def test_a_failed_plan_is_named_in_every_leg_it_stopped():
    plan = {"id": 9, "name": watch.PLAN_JOB, "conclusion": "failure", "html_url": "",
            "steps": [{"name": "Plan the legs", "conclusion": "failure"}]}
    legs, _, _ = nightly_sync(Nightly(runs=[nightly_run()], jobs=[plan]))
    assert [leg.state for leg in legs[:2]] == ["did-not-run"] * 2
    for leg in legs[:2]:
        assert "the plan job did not succeed (step Plan the legs ended failure)" in leg.detail, leg.detail
    # A plan that succeeded leaves the plain "no job" line.
    plan.update(conclusion="success", steps=[])
    legs, _, _ = nightly_sync(Nightly(runs=[nightly_run()], jobs=[plan]))
    assert all("plan" not in leg.detail for leg in legs[:2])


def test_only_scheduled_runs_of_this_repository_on_master_count():
    runs = [nightly_run(7001, created="2026-11-24T18:53:00Z"),
            nightly_run(7002, event="workflow_dispatch"),
            nightly_run(7003, head_branch="t3/some-branch"),
            nightly_run(7004, head_repository={"full_name": "someone/fork"})]
    legs, note, _ = nightly_sync(Nightly(runs=runs, jobs=all_pass()))
    # Only 7001 counts, and it is stale.
    assert "run 7001" in note and {leg.state for leg in legs[:2]} == {"did-not-run"}


def test_each_legs_issue_is_updated_left_alone_then_closed():
    failing = all_pass()
    failing[1] = leg_job("pinned", "windows-latest", "failure", failed="Build the native client the hook test runs")
    github = Nightly(runs=[nightly_run(7001)], jobs=failing)
    nightly_sync(github)
    (issue,) = github.issues
    assert issue["title"].endswith(": could not run")
    # The same run again: nothing written.
    writes = len(github.writes)
    _, _, done = nightly_sync(github)
    assert len(github.writes) == writes and "unchanged" in done[1]
    # A later run with a hook failure: the title follows the state.
    github.runs_listed = [nightly_run(7002, created="2026-11-26T06:00:00Z")]
    github.results = {watch.artifact_name("pinned", "windows-latest"): {"outcome": "failed", "message": "x"}}
    failing[1] = leg_job("pinned", "windows-latest", "failure", failed="Run the hook scenario")
    github.jobs_listed = failing
    _, _, done = nightly_sync(github)
    assert issue["title"].endswith(": hook test failed") and "updated" in done[1]
    assert '"run_id": 7002' in issue["body"]
    # Passing closes it with a comment.
    github.jobs_listed = all_pass()
    _, _, done = nightly_sync(github)
    assert issue["state"] == "closed" and "closed" in done[1]
    comments = [w for w in github.writes if w[1].endswith("/comments")]
    assert len(comments) == 1 and "passed" in comments[0][2]["body"]


def test_someone_elses_issue_or_pull_request_is_never_touched():
    title = "Real Codex hooks nightly: pinned Codex on ubuntu-latest: hook test failed"
    issues = [{"number": 5, "title": title, "body": "", "state": "open", "user": {"login": "someone"}},
              {"number": 6, "title": title, "body": "", "state": "open", "pull_request": {},
               "user": {"login": ci_headroom.AUTHOR}}]
    github = Nightly(runs=[nightly_run()], jobs=all_pass(), issues=issues)
    nightly_sync(github)
    assert github.writes == []


def test_the_result_text_reaches_the_issue_only_as_plain_characters():
    hostile = "ok ```\n@maintainer <script>x</script> [link](https://evil.example) `tick` \u202e done"
    text = watch.plain(hostile)
    for bad in ("`", "@", "<", ">", "[", "]", "\n", "\u202e", "\\"):
        assert bad not in text, bad
    assert len(watch.plain("x" * 5000)) == 600
    jobs = all_pass()
    jobs[0] = leg_job("pinned", "ubuntu-latest", "failure", failed="Run the hook scenario")
    github = Nightly(runs=[nightly_run()], jobs=jobs,
                     results={watch.artifact_name("pinned", "ubuntu-latest"): {"outcome": "failed", "message": hostile}})
    nightly_sync(github)
    body = github.issues[0]["body"]
    assert body.count("```") == 2 and "@maintainer" not in body and "<script>" not in body


def test_an_oversized_or_unreadable_result_is_could_not_run():
    big = io.BytesIO()
    with zipfile.ZipFile(big, "w") as bundle:
        bundle.writestr("result.json", "{" + " " * watch.RESULT_BYTES + "}")
    assert watch.read_result(big.getvalue()) is None
    assert watch.read_result(b"not a zip") is None
    found = watch.classify("pinned", "ubuntu-latest", nightly_run(),
                           leg_job("pinned", "ubuntu-latest", "failure", failed="Run the hook scenario"),
                           lambda: {"outcome": "passed"})
    assert found.state == "could-not-run" and "step Run the hook scenario ended failure" in found.detail


def test_a_newer_codex_release_keeps_one_issue_until_the_pin_catches_up():
    pin = real_codex_hooks.PINNED
    major, minor, _ = real_codex_hooks.release_key(pin)
    newer, newest = f"{major}.{minor + 1}.0", f"{major}.{minor + 2}.0"
    github = Nightly(runs=[nightly_run()], jobs=all_pass())
    _, _, done = nightly_sync(github, latest=newer)
    (issue,) = github.issues
    assert issue["title"] == f"Real Codex hooks nightly: newest Codex release: Codex {newer} is out, the test pin is {pin}"
    assert "opened" in done[-1] and "#2324" in issue["body"] and "nothing is installed or run" in issue["body"]
    writes = len(github.writes)
    _, _, done = nightly_sync(github, latest=newer)
    assert len(github.writes) == writes and "unchanged" in done[-1]
    # A still newer release: the same issue, retitled.
    _, _, done = nightly_sync(github, latest=newest)
    assert len(github.issues) == 1 and newest in issue["title"] and "updated" in done[-1]
    # The pin catches up (or the registry's latest is older): closed.
    _, _, done = nightly_sync(github, latest=pin)
    assert issue["state"] == "closed" and "closed" in done[-1]
    comments = [w for w in github.writes if w[1].endswith("/comments")]
    assert len(comments) == 1 and "newest Codex release is the test pin" in comments[0][2]["body"]


def test_a_registry_it_cannot_read_is_could_not_check_not_up_to_date():
    pin = real_codex_hooks.PINNED
    major, minor, _ = real_codex_hooks.release_key(pin)
    github = Nightly(runs=[nightly_run()], jobs=all_pass())
    nightly_sync(github, latest=f"{major}.{minor + 1}.0")
    (issue,) = github.issues
    refused = real_codex_hooks.CouldNotRun("fetch", "a response from the registry", "URLError: timed out")
    legs, _, done = nightly_sync(github, latest=refused)
    # Never closed by a registry it could not read: retitled could-not-check.
    assert legs[-1].state == "could-not-check" and issue["state"] == "open"
    assert issue["title"] == "Real Codex hooks nightly: newest Codex release: could not check"
    assert "URLError" in issue["body"] and "updated" in done[-1]
    # Any other error is could-not-check too, never up to date.
    legs, _, _ = nightly_sync(Nightly(runs=[nightly_run()], jobs=all_pass()), latest=ValueError("bad json"))
    assert legs[-1].state == "could-not-check"


def test_the_release_check_reads_only_the_registrys_metadata_within_a_bound(monkeypatch):
    asked = []

    def registry(url, **options):
        asked.append((url, options))
        return json.dumps({"dist-tags": {"latest": "9.0.0", "linux-x64": "9.0.0-linux-x64",
                                         "win32-x64": "9.0.0-win32-x64"}}).encode()
    monkeypatch.setattr(real_codex_hooks, "http_get", registry)
    found = watch.read_release()
    assert found.state == "newer" and "9.0.0" in found.title
    ((url, options),) = asked
    assert url == real_codex_hooks.REGISTRY and options["attempts"] == 2 and options["timeout"] == 60
    assert options["limit"] <= 64 * 1024 * 1024
    # A platform tag that disagrees, or a latest that is not a plain release.
    for tags in ({"latest": "9.0.0", "linux-x64": "9.0.0-linux-x64", "win32-x64": "8.0.0-win32-x64"},
                 {"latest": "9.0.0-alpha.1", "linux-x64": "9.0.0-alpha.1-linux-x64"},
                 {"latest": "9.0.0 [link](https://evil.example)"}):
        monkeypatch.setattr(real_codex_hooks, "http_get", lambda url, **_: json.dumps({"dist-tags": tags}).encode())
        found = watch.read_release()
        assert found.state == "could-not-check" and "[" not in found.detail, tags


def stored_zip(payload: bytes, method: int = 0) -> bytes:
    """A zip holding result.json, its compression method field set to this."""
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as bundle:
        bundle.writestr("result.json", payload)
    data = bytearray(buffer.getvalue())
    local, central = data.index(b"PK\x03\x04"), data.index(b"PK\x01\x02")
    data[local + 8:local + 10] = method.to_bytes(2, "little")
    data[central + 10:central + 12] = method.to_bytes(2, "little")
    return bytes(data)


def test_a_hostile_result_artifact_is_unreadable_never_a_crash():
    # Each of these raised out of read_result before, stopping the sync for
    # every leg: a deeply nested result, an unknown compression method.
    deep = b"[" * 5000 + b"]" * 5000
    assert len(deep) < watch.RESULT_BYTES
    assert watch.read_result(stored_zip(deep)) is None
    assert watch.read_result(stored_zip(b'{"outcome": "failed"}', method=99)) is None
    assert watch.read_result(stored_zip(b'{"outcome": "failed"}')) == {"outcome": "failed"}
    assert watch.read_result(stored_zip(b"[1, 2]")) is None


def test_a_changed_registry_failure_updates_its_issue_and_a_stalled_registry_is_cut(monkeypatch):
    github = Nightly(runs=[nightly_run()], jobs=all_pass())
    nightly_sync(github, latest=real_codex_hooks.CouldNotRun("fetch", "a response", "URLError: timed out"))
    (issue,) = github.issues
    writes = len(github.writes)
    nightly_sync(github, latest=real_codex_hooks.CouldNotRun("fetch", "a response", "URLError: timed out"))
    assert len(github.writes) == writes                      # the same failure: unchanged
    _, _, done = nightly_sync(github, latest=real_codex_hooks.CouldNotRun(
        "fetch", "dist-tags.win32-x64 9.0.0-win32-x64", "None"))
    assert "updated" in done[-1] and "win32-x64" in issue["body"] and "URLError" not in issue["body"]
    # A registry that never answers costs RELEASE_SECONDS, then could-not-check.
    import threading
    stalled = threading.Event()
    monkeypatch.setattr(watch, "RELEASE_SECONDS", 0.2)
    found = watch.read_release(lambda platforms, **_: stalled.wait(30) or "9.0.0")
    stalled.set()
    assert found.state == "could-not-check" and "within 0.2s" in found.detail
