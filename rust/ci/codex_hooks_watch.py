"""Turn the real-Codex hook nightly's results into one issue per leg.

Nothing reads a red scheduled run, so the CI headroom check
(ci_headroom.py sync, the scheduled ci-headroom.yml) calls this after its
own work. It reads the newest completed scheduled run of codex-hooks.yml on
master and, for each leg (the pinned Codex on ubuntu-latest or
windows-latest; the nightly runs no other, see the workflow's header):

- passed: closes that leg's issue if one is open;
- failed: the hook test found a real problem (the driver exited 1);
- could not run: a download, the registry, the build or the runner stopped
  it before or outside the hook test (the driver exited 2, or a step before
  it failed);
- did not run: no job for the leg in that run, or no scheduled run started
  in the last STALE_HOURS hours.

Each failing state opens or updates the leg's issue, whose title says which
of the three it is. The driver's result.json (in the leg's artifact) names
the step and the line it expected; it is data, reduced to a plain character
set before it reaches the issue. Only runs of this repository's own
workflow on master are read.

It also reads the npm registry's latest Codex version itself (metadata
only: one bounded GET, nothing installed or run) and keeps one issue open,
"Codex <new> is out, the test pin is <old>", while that is newer than the
driver's pin, closing it when the pin catches up. A registry it cannot read
is "could not check", never "up to date".
"""
from __future__ import annotations

import io
import json
import re
import threading
import zipfile
from dataclasses import dataclass
from datetime import datetime, timedelta

import real_codex_hooks

WORKFLOW = "codex-hooks.yml"
# The job that decides which legs run; when it fails no leg runs.
PLAN_JOB = "Real Codex hooks / plan"
LEGS = tuple(("pinned", system) for system in ("ubuntu-latest", "windows-latest"))
# The nightly runs every 24 hours; 36 allows one late start.
STALE_HOURS = 36
LABELS = {"failed": "hook test failed", "could-not-run": "could not run", "did-not-run": "did not run",
          "newer": "newer release", "could-not-check": "could not check"}
RELEASE_PREFIX = "Real Codex hooks nightly: newest Codex release: "
STATE = re.compile(r"<!-- real-codex-hooks-state (\{.*?\}) -->", re.S)
RESULT = "result.json"
RESULT_BYTES = 64 * 1024
ARTIFACT_BYTES = 32 * 1024 * 1024
# The registry check's wall-clock bound: urllib's timeout is per socket
# operation, so a registry trickling bytes is cut here instead.
RELEASE_SECONDS = 150
PLAIN = re.compile(r"[^A-Za-z0-9 ./(),:;'\"+=_#{}-]")


def plain(text: object, limit: int = 600) -> str:
    """No markup, mention, link or fence can survive this."""
    text = " ".join(PLAIN.sub(" ", str(text)).split())
    return text if len(text) <= limit else text[:limit - 3] + "..."


def job_name(leg: str, system: str) -> str:
    """The nightly's job name for a leg (its one iteration)."""
    return f"Real Codex hooks / {leg} / {system} / 1"


def artifact_name(leg: str, system: str) -> str:
    return f"real-codex-hooks-{leg}-{system}-1"


def title_prefix(leg: str, system: str) -> str:
    return f"Real Codex hooks nightly: {leg} Codex on {system}: "


@dataclass
class Leg:
    leg: str
    system: str
    state: str                 # passed, failed, could-not-run, did-not-run
    run_id: int | None = None
    run_url: str = ""
    job_url: str = ""
    detail: str = ""
    kind: str = "leg"          # leg, or release (the registry check)
    label: str = ""            # a release issue's title after its prefix

    @property
    def prefix(self) -> str:
        return RELEASE_PREFIX if self.kind == "release" else title_prefix(self.leg, self.system)

    @property
    def title(self) -> str:
        return self.prefix + (self.label or LABELS[self.state])

    @property
    def name(self) -> str:
        return "newest-release" if self.kind == "release" else f"{self.leg}/{self.system}"


def parse_time(value: str) -> datetime:
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


def read_result(archive: bytes) -> dict | None:
    """result.json from the leg's artifact, under its cap."""
    try:
        with zipfile.ZipFile(io.BytesIO(archive)) as bundle:
            info = bundle.getinfo(RESULT)
            if info.file_size > RESULT_BYTES:
                return None
            value = json.loads(bundle.read(info).decode("utf-8", "replace"))
    except Exception:  # noqa: BLE001 - written by a job that ran third-party code: any failure is unreadable
        return None
    return value if isinstance(value, dict) else None


def failed_step(job: dict) -> str:
    for step in job.get("steps") or []:
        if step.get("conclusion") in ("failure", "cancelled", "timed_out"):
            return f"step {plain(step.get('name'), 120)} ended {plain(step.get('conclusion'), 20)}"
    return f"the job ended {plain(job.get('conclusion'), 20)} before any step failed"


def classify(leg: str, system: str, run: dict, job: dict | None, result, plan: dict | None = None) -> Leg:
    """One leg's state from its job and, if it failed, its result.json
    (``result()`` fetches it on demand). ``plan`` is the run's plan job, named
    when it failed and so no leg ran."""
    found = Leg(leg, system, "did-not-run", int(run["id"]), str(run.get("html_url", "")))
    if job is None or job.get("conclusion") in (None, "skipped"):
        found.detail = f"run {run['id']} has no {job_name(leg, system)} job that ran"
        if plan is not None and plan.get("conclusion") != "success":
            found.detail += f": the plan job did not succeed ({failed_step(plan)})"
        return found
    found.job_url = str(job.get("html_url", ""))
    if job.get("conclusion") == "success":
        found.state = "passed"
        return found
    record = result()
    outcome = (record or {}).get("outcome")
    if outcome in ("failed", "could-not-run"):
        found.state, found.detail = outcome, plain(record.get("message", ""))
    else:
        # The driver wrote no verdict: a step before or around it failed.
        found.state = "could-not-run"
        found.detail = f"{failed_step(job)}; no result.json from the hook test"
    return found


def read_release(newest=None) -> Leg:
    """Whether the registry's latest Codex is newer than the driver's pin.
    ``newest`` is real_codex_hooks.newest_release unless a test passes one."""
    newest = newest or real_codex_hooks.newest_release
    pin = real_codex_hooks.PINNED
    found = Leg("newest", "registry", "passed", kind="release")
    answer: dict = {}

    def ask():
        try:
            answer["version"] = newest([platform for platform, _, _ in real_codex_hooks.PLATFORMS.values()],
                                       attempts=2, timeout=60)
        except Exception as error:  # noqa: BLE001 - any failure is could-not-check, never up to date
            answer["error"] = error

    # In a daemon thread with a wall-clock bound: a stalled registry costs
    # the headroom check RELEASE_SECONDS at most and never holds up the legs.
    worker = threading.Thread(target=ask, daemon=True)
    worker.start()
    worker.join(RELEASE_SECONDS)
    try:
        if "version" not in answer:
            raise answer.get("error") or TimeoutError(f"no answer from the registry within {RELEASE_SECONDS}s")
        version = answer["version"]
        newer = real_codex_hooks.release_key(version) > real_codex_hooks.release_key(pin)
    except Exception as error:  # noqa: BLE001 - any failure is could-not-check, never up to date
        found.state = "could-not-check"
        found.detail = plain(f"{type(error).__name__}: {error}")
        return found
    if newer:
        found.state, found.label = "newer", f"Codex {plain(version, 40)} is out, the test pin is {pin}"
        found.detail = f"npm dist-tags.latest {plain(version, 40)}; rust/ci/real_codex_hooks.py PINNED {pin}"
    else:
        found.detail = f"npm dist-tags.latest {plain(version, 40)}; the test pin {pin}"
    return found


def read_legs(github, repository: str, now: datetime, error: type[Exception],
              release=read_release) -> tuple[list[Leg], str]:
    """Each leg's state from the newest completed scheduled run on master,
    and one line saying which run that was, then the registry check
    (``release``) once the nightly has a run to report. ``error`` is the
    caller's GitHub error class (ci_headroom.GitHubError, passed in because
    ci_headroom runs as __main__)."""
    GitHubError = error
    try:
        # One page, newest first: the newest run is all this needs, and a
        # paginated listing would walk every scheduled run ever made.
        listed = github.json(f"repos/{repository}/actions/workflows/{WORKFLOW}/runs"
                             "?event=schedule&branch=master&status=completed&per_page=20")
        runs = list((listed or {}).get("workflow_runs") or [])
    except GitHubError as error:
        if "(HTTP 404)" not in str(error):
            raise
        return [], f"{WORKFLOW}: not registered on the default branch yet; nothing to report"
    runs = [run for run in runs if (run.get("head_repository") or {}).get("full_name") == repository
            and run.get("head_branch") == "master" and run.get("event") == "schedule"]
    if not runs:
        return [], f"{WORKFLOW}: no scheduled run yet; nothing to report"
    run = max(runs, key=lambda run: parse_time(run["created_at"]))
    started = parse_time(run["created_at"])
    if now - started > timedelta(hours=STALE_HOURS):
        detail = (f"no scheduled run started in the last {STALE_HOURS} hours; the newest, run {run['id']}, "
                  f"started {run['created_at']}")
        return ([Leg(leg, system, "did-not-run", int(run["id"]), str(run.get("html_url", "")), "", detail)
                 for leg, system in LEGS] + [release()], f"{WORKFLOW}: {detail}")
    jobs = github.pages(f"repos/{repository}/actions/runs/{run['id']}/jobs?filter=latest&per_page=100", "jobs")
    by_name = {job.get("name"): job for job in jobs}
    cache: dict = {}

    def result_of(leg, system):
        def fetch():
            if "artifacts" not in cache:
                cache["artifacts"] = github.pages(
                    f"repos/{repository}/actions/runs/{run['id']}/artifacts?per_page=100", "artifacts")
            named = [artifact for artifact in cache["artifacts"]
                     if artifact.get("name") == artifact_name(leg, system) and not artifact.get("expired")]
            if len(named) != 1 or int(named[0].get("size_in_bytes") or 0) > ARTIFACT_BYTES:
                return None
            try:
                return read_result(github.bytes(f"repos/{repository}/actions/artifacts/{named[0]['id']}/zip"))
            except GitHubError:
                return None
        return fetch

    legs = [classify(leg, system, run, by_name.get(job_name(leg, system)), result_of(leg, system),
                     by_name.get(PLAN_JOB))
            for leg, system in LEGS]
    return legs + [release()], f"{WORKFLOW}: run {run['id']} started {run['created_at']}"


def render(found: Leg, now: datetime) -> str:
    what = {
        "failed": "The nightly real-Codex hook test failed: Codex did something other than what the test "
                  "expects from PseudoLife's plugin hooks. Read the line below, then the job's log and its "
                  "logs artifact.",
        "could-not-run": "The nightly real-Codex hook test could not run: a download, the registry, the build "
                         "or the runner stopped it, so it says nothing about the hooks yet.",
        "did-not-run": "The nightly real-Codex hook test did not run for this leg.",
        "newer": "A newer Codex release is out than the one the nightly tests. The nightly runs only the pinned "
                 "Codex, because unpinned code never runs on the default branch. Moving the pin is a pull "
                 "request that changes PINNED and INTEGRITY in rust/ci/real_codex_hooks.py, whose branch runs "
                 "the new release by a dispatch of codex-hooks.yml first (#2324).",
        "could-not-check": "The CI headroom check could not read the newest Codex release from the npm "
                           "registry, so it cannot say whether the test pin is behind.",
    }[found.state]
    if found.kind == "release":
        lines = [what, "", "- Check: the npm registry's dist-tags for @openai/codex (metadata only; nothing is "
                           "installed or run)"]
    else:
        lines = [what, "", f"- Leg: {found.leg} Codex on {found.system}", f"- Run: {found.run_url or found.run_id}"]
    if found.job_url:
        lines.append(f"- Job: {found.job_url}")
    closes = "the test pin is the newest release" if found.kind == "release" else "the leg passes"
    lines += ["", "```", found.detail or "(no detail)", "```", "",
              f"This issue closes itself when {closes} (rust/ci/codex_hooks_watch.py, run by "
              f"ci-headroom.yml). Updated {now.strftime('%Y-%m-%d %H:%M')} UTC.",
              f"<!-- real-codex-hooks-state {json.dumps(state_of(found))} -->"]
    return "\n".join(lines)


def state_of(found: Leg) -> dict:
    """What an issue records to tell an unchanged report from a new one: a
    leg's run and state; the registry check's state and diagnostic too, since
    it has no run."""
    state = {"run_id": found.run_id, "state": found.state}
    if found.kind == "release":
        state["detail"] = found.detail
    return state


def recorded(body: str) -> dict | None:
    match = STATE.search(body or "")
    if not match:
        return None
    try:
        value = json.loads(match.group(1))
    except json.JSONDecodeError:
        return None
    return value if isinstance(value, dict) else None


def sync(github, repository: str, author: str, legs: list[Leg], now: datetime) -> list[str]:
    """Open, update or close each leg's issue; returns what it did."""
    if not legs:
        return []
    issues = github.pages(f"repos/{repository}/issues?state=open&per_page=100", "")
    done = []
    for found in legs:
        prefix = found.prefix
        mine = [issue for issue in issues if str(issue.get("title", "")).startswith(prefix)
                and "pull_request" not in issue and (issue.get("user") or {}).get("login") == author]
        issue = min(mine, key=lambda issue: issue["number"]) if mine else None
        name = found.name
        if found.state == "passed":
            if issue is None:
                done.append(f"{name}: passed")
                continue
            said = (f"The registry's newest Codex release is the test pin ({real_codex_hooks.PINNED}). Closing."
                    if found.kind == "release" else
                    f"The {found.leg} Codex leg on {found.system} passed in {found.run_url or found.run_id}. Closing.")
            github.json(f"repos/{repository}/issues/{issue['number']}/comments", method="POST",
                        fields={"body": said})
            github.json(f"repos/{repository}/issues/{issue['number']}", method="PATCH",
                        fields={"state": "closed", "state_reason": "completed"})
            done.append(f"{name}: passed; closed #{issue['number']}")
            continue
        body = render(found, now)
        if issue is None:
            created = github.json(f"repos/{repository}/issues", method="POST",
                                  fields={"title": found.title, "body": body})
            done.append(f"{name}: {LABELS[found.state]}; opened #{created['number']}")
            continue
        if (issue.get("title") == found.title
                and recorded(issue.get("body", "")) == state_of(found)):
            done.append(f"{name}: {LABELS[found.state]}; #{issue['number']} unchanged")
            continue
        github.json(f"repos/{repository}/issues/{issue['number']}", method="PATCH",
                    fields={"title": found.title, "body": body})
        done.append(f"{name}: {LABELS[found.state]}; updated #{issue['number']}")
    return done


def summary(legs: list[Leg], note: str) -> str:
    lines = [note]
    lines += [f"  {found.name}: {found.state}{'; ' + found.detail if found.detail else ''}"
              for found in legs]
    return "\n".join(lines)
