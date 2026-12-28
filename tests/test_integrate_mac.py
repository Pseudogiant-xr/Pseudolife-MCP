"""ops/integrate.py mac: a batch's hosted Mac, asked for before the batch opens.

The macOS job runs as a manual ci.yml run on the built head while the local
checks run, and is asked for again while GitHub has no Mac. `merge` then takes
that run in place of the job the batch's own CI skipped, so what it accepts is
the guard under test here: a Mac's pass on exactly the merged commit, or
nothing. What one manual run counts as is tested in test_ci_batch_passed.py.
GitHub's runs are modelled on a clock (`Macs`); git is real, as in
test_integrate_script.py.
"""
from __future__ import annotations

import json
import os
import re
from pathlib import Path

import pytest

from tests.test_integrate_script import (DATE, _build, _fake_remote_suite, _git, _green, _merge_calls, _open, _run,
                                         integrate)
from tests.test_integrate_script import world  # noqa: F401 - a fixture

BATCH = f"integrate/{DATE}-batch-1"
MAC = "test-lite-macos"
CI = ".github/workflows/ci.yml"
STEPS = integrate._early_reader().EARLY_JOBS[CI][MAC]
RUN = 700


class Macs:
    """GitHub's manual ci.yml runs of the macOS job, on the script's clock.

    `fates` says what each request comes to: "never" (no Mac; GitHub gives up
    after 900 s), a conclusion of a job that got its Mac at once, or
    (seconds until the Mac, conclusion). The job then runs 1200 s."""

    def __init__(self, world, *fates, names_the_run=True):
        self.world, self.fates, self.names_the_run = world, list(fates), names_the_run
        self.runs: list[dict] = []
        self.asked: list[list[str]] = []     # what was started, stopped and started again
        self.fail = 0                        # reads that fail, from now on
        self.change = {}                     # fields the run is answered with instead
        self.ignores = ""                    # an order GitHub accepts and does not carry out

    def _start(self, run):
        fate = self.fates.pop(0) if self.fates else "never"
        wait, end = fate if isinstance(fate, tuple) else (0, fate)
        now = integrate._clock()
        run["attempts"].append({"at": now, "mac": None if end == "never" else now + wait, "end": end,
                                "stopped": None})

    def _job(self, run, number):
        attempt, now = run["attempts"][number - 1], integrate._clock()
        mac = attempt["mac"]
        over = mac + 1200 if mac is not None else attempt["at"] + 900
        if attempt["stopped"] is not None and attempt["stopped"] < over:
            over, end = attempt["stopped"], "cancelled"
        else:
            end = attempt["end"] if mac is not None else "cancelled"
        job = {"name": MAC, "head_sha": run["sha"], "status": "queued", "conclusion": None, "runner_name": "",
               "steps": []}
        if mac is not None and mac <= min(now, over):
            job.update(status="in_progress", runner_name="GitHub Actions 7")
        if now >= over:
            job.update(status="completed", conclusion=end)
            if job["runner_name"]:
                job["steps"] = [{"name": step, "status": "completed", "conclusion": end} for step in STEPS]
        return job

    def _view(self, run):
        job = self._job(run, len(run["attempts"]))
        return {"id": run["id"], "path": CI, "event": "workflow_dispatch", "head_sha": run["sha"],
                "head_branch": run["branch"], "head_repository": {"full_name": "o/r"},
                "run_attempt": len(run["attempts"]), "status": job["status"], "conclusion": job["conclusion"],
                "created_at": f"2026-12-28T00:00:{run['id'] - RUN:02}Z",
                "html_url": f"https://github.example/actions/runs/{run['id']}", **self.change}

    def __call__(self, args):
        text = " ".join(args)
        if args[0] == "workflow":
            branch = args[args.index("--ref") + 1]
            assert args == ["workflow", "run", "ci.yml", "--ref", branch, "-f", f"lane={MAC}"]
            run = {"id": RUN + len(self.runs), "branch": branch, "attempts": [],
                   "sha": _git(self.world.origin, "rev-parse", f"refs/heads/{branch}")}
            self._start(run)
            self.runs.append(run)
            self.asked.append(["start", run["sha"]])
            return f"https://github.com/o/r/actions/runs/{run['id']}\n" if self.names_the_run else ""
        if "--method" in args:
            assert args[:3] == ["api", "--method", "POST"], args
            number, verb = re.fullmatch(r"repos/\{owner\}/\{repo\}/actions/runs/(\d+)/([a-z-]+)", args[3]).groups()
            run = self.runs[int(number) - RUN]
            state = self._view(run)["status"]
            self.asked.append([verb, number])
            if verb == "cancel":
                assert state != "completed", "GitHub refuses to cancel a run that is over"
                if self.ignores != verb:
                    run["attempts"][-1]["stopped"] = integrate._clock() + 5
            else:
                assert verb == "rerun-failed-jobs" and state == "completed", text
                if self.ignores != verb:
                    self._start(run)
            return "{}"
        if self.fail:
            self.fail -= 1
            raise integrate.Refusal("`gh api` failed (1): HTTP 502")
        path = args[1]
        if "/workflows/ci.yml/runs?" in path:
            sha = re.search(r"head_sha=([0-9a-f]+)", path).group(1)
            rows = [self._view(run) for run in self.runs if run["sha"] == sha]
            return json.dumps({"total_count": len(rows), "workflow_runs": rows})
        if match := re.search(r"/actions/runs/(\d+)/attempts/(\d+)/jobs", path):
            run = self.runs[int(match.group(1)) - RUN]
            jobs = [{"name": "scope", "head_sha": run["sha"], "status": "completed",
                     "conclusion": "success" if run.get("every_job") else "skipped"},
                    self._job(run, int(match.group(2)))]
            return json.dumps({"total_count": len(jobs), "jobs": jobs})
        return json.dumps(self._view(self.runs[int(path.rsplit("/", 1)[1]) - RUN]))

    def by_hand(self, fate):
        """Somebody starts every job of CI on the batch's head, no `mac` involved."""
        run = {"id": RUN + len(self.runs), "branch": BATCH, "attempts": [], "every_job": True,
               "sha": _git(self.world.origin, "rev-parse", f"refs/heads/{BATCH}")}
        self.fates.insert(0, fate)
        self._start(run)
        self.runs.append(run)

    def verbs(self) -> list[str]:
        return [what for what, _ in self.asked]


@pytest.fixture
def batch(world, capsys):  # noqa: F811 - the imported fixture
    """A built batch of one ordinary member, not opened."""
    world.gh.add(10, world.pr(10, {"b.txt": "b\n"}))
    assert _build() == 0, capsys.readouterr()
    capsys.readouterr()
    world.head = _git(world.work, "rev-parse", "HEAD")
    return world


def macs(world, *fates, **options) -> Macs:  # noqa: F811
    world.gh.actions = Macs(world, *fates, **options)
    return world.gh.actions


def order_file(world, state="asked") -> Path:  # noqa: F811
    name = f"{DATE}-batch-1{integrate.MAC_FILES[state]}"
    return world.work / _git(world.work, "rev-parse", "--git-path", f"integrate-plans/{name}")


def mac(*args) -> int:
    return integrate.main(["mac", *args])


def lanes(state, *, guards=None, run="1") -> list[dict]:
    """The batch pull request's checks, with the macOS job in `state`."""
    def at(check, number):
        return {**check, "detailsUrl": f"https://github.com/o/r/actions/runs/{number}/job/5"}
    checks = [check for check in _green() if check["name"] != MAC]
    checks += [at(_run(MAC, state), "1")] if state else []
    return checks + ([at(_run("guards", guards), run)] if guards else [])


# ── Asking ──

def test_mac_pushes_the_batch_and_starts_only_the_macos_job_on_it(batch, capsys):
    github = macs(batch, "success")
    assert batch.remote_branches() == []

    assert mac() == 0, capsys.readouterr()

    out = capsys.readouterr().out
    assert _git(batch.origin, "rev-parse", BATCH) == batch.head
    assert github.asked == [["start", batch.head]]
    assert "asked for a Mac (request 1 of at most 12)" in out and f"passed on {batch.head[:12]}" in out
    assert batch.gh.mutations() == []       # no pull request, no comment


def test_mac_finds_the_run_of_a_gh_that_does_not_name_it(batch, capsys):
    github = macs(batch, "success", names_the_run=False)
    assert mac() == 0, capsys.readouterr()
    assert github.verbs() == ["start"]


def test_mac_asks_again_until_there_is_a_mac_and_says_so(batch, capsys):
    github = macs(batch, "never", "never", (60, "success"))

    assert mac() == 0, capsys.readouterr()

    out = capsys.readouterr().out
    # One run throughout, by its own id: each request replaces the one before.
    assert github.verbs() == ["start", "cancel", "rerun-failed-jobs", "cancel", "rerun-failed-jobs"]
    assert {number for what, number in github.asked if what != "start"} == {str(RUN)}
    assert "request 2 of at most 12" in out and "request 3 of at most 12" in out and "has a Mac after" in out


def test_mac_gives_up_after_its_limit_and_names_the_next_step(batch, capsys, monkeypatch):
    monkeypatch.setattr(integrate, "MAC_ASKS", 3)
    github = macs(batch)

    assert mac() == 3

    assert "no Mac for 3 requests" in capsys.readouterr().err
    assert github.verbs() == ["start", *["cancel", "rerun-failed-jobs"] * 2, "cancel"]


def test_mac_does_not_replace_a_request_that_got_its_mac_late(batch, capsys):
    # Near miss: the Mac came just before the request would be replaced.
    github = macs(batch, (integrate.MAC_ASK_AGAIN_SECONDS - 5, "success"))
    assert mac() == 0, capsys.readouterr()
    assert github.verbs() == ["start"]


def test_a_failed_macos_job_is_not_run_again_by_itself(batch, capsys):
    github = macs(batch, "failure", "success")
    assert mac() == 1
    assert "ended failure" in capsys.readouterr().err and github.verbs() == ["start"]
    # A person may ask for it once more, on the same run.
    assert mac() == 0, capsys.readouterr()
    assert github.verbs() == ["start", "rerun-failed-jobs"]


def test_a_failure_is_not_run_again_when_github_was_unreadable_until_then(batch, capsys):
    github = macs(batch, "failure")
    real = github.__call__

    def unread(args):
        said = real(args)
        if args[0] == "workflow":
            github.fail = integrate.MAC_READ_FAILURES - 1
            integrate._sleep(1300)
        return said

    batch.gh.actions = unread
    assert mac() == 1 and github.verbs() == ["start"]


def test_a_second_mac_takes_up_the_run_of_the_first(batch, capsys):
    github = macs(batch, "success")
    assert mac() == 0 and mac() == 0, capsys.readouterr()
    assert "already" in capsys.readouterr().out and github.verbs() == ["start"]


def test_mac_survives_a_short_failure_of_github_and_reports_a_long_one(batch, capsys):
    github = macs(batch, "success")
    real = github.__call__

    def flaky(args):
        if github.runs and not github.verbs().count("flaked"):
            github.asked.append(["flaked", ""])
            github.fail = integrate.MAC_READ_FAILURES - 1
        return real(args)

    batch.gh.actions = flaky
    assert mac() == 0, capsys.readouterr()
    github.fail = 10 ** 6
    batch.gh.actions = github
    assert mac() == 2
    assert "HTTP 502" in capsys.readouterr().err


def test_mac_survives_many_short_failures_of_github(batch, capsys):
    github = macs(batch, "success")
    real, bursts, good = github.__call__, [6, 6], [0]
    assert max(bursts) < integrate.MAC_READ_FAILURES < sum(bursts)

    def flaky(args):
        if github.runs and bursts and good[0] >= 4 and "--method" not in args:
            bursts[0] -= 1
            if not bursts[0]:
                bursts.pop(0)
                good[0] = 0
            raise integrate.Refusal("`gh api` failed (1): HTTP 502")
        good[0] += 1
        return real(args)

    batch.gh.actions = flaky
    assert mac() == 0, capsys.readouterr()
    assert bursts == []


@pytest.mark.parametrize("files", [{"docs/guide.md": "guide\n"}, {"rust/daemon/src/x.rs": "// x\n"},
                                   {"docs/guide.md": "guide\n", "rust/daemon/src/x.rs": "// x\n"}],
                         ids=["documents", "rust", "both"])
def test_a_batch_that_needs_no_mac_asks_for_none_and_pushes_nothing(world, capsys, files):  # noqa: F811
    world.gh.add(10, world.pr(10, files))
    assert _build() == 0, capsys.readouterr()
    github = macs(world, "success")
    assert mac() == 0
    assert "needs no Mac" in capsys.readouterr().out
    assert github.asked == [] and world.remote_branches() == []


def test_mac_refuses_a_batch_that_open_would_refuse(batch, capsys):
    github = macs(batch, "success")
    batch.gh.history.append({"number": 5, "state": "OPEN", "headRefName": "integrate/2026-10-18-batch-1",
                             "isCrossRepository": False, "url": "https://github.example/pr/5", "headRefOid": "5" * 40})
    assert mac() == 2 and "already open" in capsys.readouterr().err
    batch.gh.history.clear()
    _git(batch.seed, "switch", "-q", "-C", "master", "origin/master")
    _git(batch.seed, "commit", "-q", "--allow-empty", "-m", "master moves")
    _git(batch.seed, "push", "-q", "origin", "master")
    assert mac() == 2 and "moved since" in capsys.readouterr().err
    assert github.asked == [] and batch.remote_branches() == []


def test_mac_refuses_a_batch_whose_commit_can_never_merge(batch, capsys):
    github = macs(batch, "success")
    path = integrate.Plan.path(BATCH)
    plan = json.loads(path.read_text(encoding="utf-8"))
    path.write_text(json.dumps({**plan, "rust_check": "failed: cargo exit 101"}), encoding="utf-8")
    assert mac() == 2 and "does not compile" in capsys.readouterr().err
    path.write_text(json.dumps(plan), encoding="utf-8")
    _git(batch.work, "commit", "-q", "--allow-empty", "-m", "a fix inside the batch")
    assert mac() == 2 and "moved from" in capsys.readouterr().err
    assert github.asked == [] and batch.remote_branches() == []


def test_mac_never_takes_over_a_run_somebody_started_by_hand(batch, capsys):
    # Every job of CI on the batch's head: cancelling it would stop their
    # Linux and Windows jobs with it.
    github = macs(batch, "never")
    _git(batch.work, "push", "-q", "origin", BATCH)
    github.by_hand("never")
    assert mac() == 2
    assert "leaves it be" in capsys.readouterr().err and github.asked == []
    assert mac("--stop") == 0 and github.asked == []


def test_mac_asks_for_its_own_run_after_one_by_hand_got_no_mac(batch, capsys):
    github = macs(batch, "success")
    _git(batch.work, "push", "-q", "origin", BATCH)
    github.by_hand("never")
    integrate._sleep(1000)
    assert mac() == 0, capsys.readouterr()
    assert github.verbs() == ["start"] and len(github.runs) == 2


def test_mac_does_not_mistake_a_run_by_hand_for_its_own_unnamed_one(batch, capsys):
    # An older gh does not name the run, and GitHub lists it a moment later.
    github = macs(batch, "success", names_the_run=False)
    _git(batch.work, "push", "-q", "origin", BATCH)
    github.by_hand("never")
    integrate._sleep(1000)
    real, since = github.__call__, []

    def late(args):
        if since and integrate._clock() < since[0] + 20 and "/workflows/ci.yml/runs?" in " ".join(args):
            own = github.runs.pop()
            said = real(args)
            github.runs.append(own)
            return said
        said = real(args)
        if args[0] == "workflow":
            since.append(integrate._clock())
        return said

    batch.gh.actions = late
    assert mac() == 0, capsys.readouterr()
    assert github.verbs() == ["start"]


def test_mac_takes_the_macos_pass_of_a_run_by_hand(batch, capsys):
    github = macs(batch)
    _git(batch.work, "push", "-q", "origin", BATCH)
    github.by_hand("success")
    integrate._sleep(1300)
    assert mac() == 0 and "passed" in capsys.readouterr().out and github.asked == []


def test_mac_does_not_ask_again_for_a_job_cancelled_while_it_ran(batch, capsys):
    # Near miss of a request without a Mac, which ends as cancelled too.
    github = macs(batch, "cancelled")
    assert mac() == 4
    assert "cancelled while it ran" in capsys.readouterr().err and github.verbs() == ["start"]


def test_mac_asks_again_when_github_gives_a_request_up(batch, capsys, monkeypatch):
    monkeypatch.setattr(integrate, "MAC_ASK_AGAIN_SECONDS", 10 ** 6)
    github = macs(batch, "never", "success")
    assert mac() == 0, capsys.readouterr()
    assert github.verbs() == ["start", "rerun-failed-jobs"]


@pytest.mark.parametrize("ignored", ["cancel", "rerun-failed-jobs"])
def test_mac_ends_when_github_does_not_carry_an_order_out(batch, capsys, monkeypatch, ignored):
    github = macs(batch)
    github.ignores = ignored
    monkeypatch.setattr(github, "_start", _long_queue(github))
    assert mac() == 3
    assert "gave up" in capsys.readouterr().err
    assert github.verbs() == ["start", "cancel", "rerun-failed-jobs"][:2 if ignored == "cancel" else 3]


def _long_queue(github):
    """Requests that stay queued beyond any wait unless they are stopped."""
    start = github._start

    def begin(run):
        start(run)
        run["attempts"][-1].update(mac=integrate._clock() + 10 ** 6)
    return begin


def test_mac_believes_a_pass_only_as_merge_reads_it(batch, capsys):
    # The run's own words say success; what `merge` asks does not find it.
    github = macs(batch, "success")
    real = github.__call__

    def moved(args):
        if github.runs and "/workflows/ci.yml/runs?" in " ".join(args):
            github.change = {"head_branch": "master"}
        return real(args)

    batch.gh.actions = moved
    assert mac() == 1
    assert "`merge` will not take it" in capsys.readouterr().err


# ── Stopping ──

@pytest.fixture
def asked(batch, capsys, monkeypatch):
    """The batch with a request that has no Mac yet, as another terminal's
    `mac` left it."""
    github = macs(batch, "never")
    with monkeypatch.context() as patch:
        patch.setattr(integrate, "_wait_for_mac", lambda *a: 0)
        assert mac() == 0, capsys.readouterr()
    assert order_file(batch).is_file()
    capsys.readouterr()
    return github


def test_a_red_suite_stops_the_mac(batch, asked, monkeypatch, tmp_path, capsys):
    _fake_remote_suite(batch, monkeypatch, tmp_path, code=1)
    assert integrate.main(["suite"]) == 1
    assert asked.asked[1:] == [["cancel", str(RUN)]] and not order_file(batch).exists()
    assert "stopped the early macOS job" in capsys.readouterr().out


@pytest.mark.parametrize("code, saved, stopped", [(1, True, True), (1, False, False), (3, True, False),
                                                  (255, True, False), (2, False, False)])
def test_only_a_saved_red_result_of_the_suite_stops_the_mac(batch, asked, monkeypatch, tmp_path, capsys,
                                                            code, saved, stopped):
    # ops/remote-suite.ps1 also exits 1 when it could not start (a full disk),
    # and it saves a result when the link (255) or the machine (3) failed.
    _fake_remote_suite(batch, monkeypatch, tmp_path, code=code, writes=saved)
    assert integrate.main(["suite"]) == code
    assert ("cancel" in asked.verbs()) is stopped


def test_a_red_harness_stops_the_mac_before_its_result_is_saved(world, monkeypatch, capsys):  # noqa: F811
    world.gh.add(10, world.pr(10, {"b.txt": "b\n", "rust/daemon/src/x.rs": "// x\n"}))
    world.configure_remote()
    assert _build() == 0, capsys.readouterr()
    github = macs(world, "never")
    with monkeypatch.context() as patch:
        patch.setattr(integrate, "_wait_for_mac", lambda *a: 0)
        assert mac() == 0, capsys.readouterr()
    monkeypatch.setenv("FAKE_SSH_MODE", "red")
    write = Path.write_text

    def full(path, *args, **kwargs):
        if "-harness-" in path.name and path.suffix == ".json":
            raise OSError(28, "No space left on device")
        return write(path, *args, **kwargs)

    monkeypatch.setattr(Path, "write_text", full)
    with pytest.raises(OSError):
        integrate.main(["harness"])
    assert github.verbs() == ["start", "cancel"]


def test_a_stop_while_the_request_is_on_its_way_still_counts(batch, capsys):
    github = macs(batch, "never")
    real = github.__call__

    def stopped_meanwhile(args):
        said = real(args)
        if args[0] == "workflow":
            assert mac("--stop") == 0           # from another terminal
        return said

    batch.gh.actions = stopped_meanwhile
    assert mac() == 4
    assert github.verbs() == ["start", "cancel"] and not order_file(batch).exists()


def test_a_stop_waits_for_a_repeat_github_has_not_listed_yet(batch, asked, capsys):
    # GitHub accepted the repeat, still shows the attempt before it, and the
    # batch ends just then: the new attempt must not keep a Mac.
    real, begun = asked.__call__, []
    start = asked._start

    def late(run):
        if not run["attempts"]:
            return start(run)
        begun.append(integrate._clock())
        return integrate._stop_mac(order_file(batch), "the batch was dropped")

    def listed(args):
        if begun and integrate._clock() >= begun[0] + 20 and len(asked.runs[0]["attempts"]) == 1:
            start(asked.runs[0])
        return real(args)

    asked._start, batch.gh.actions = late, listed
    plan, order = integrate.Plan.load(BATCH), integrate.MacOrder.load(order_file(batch))
    assert integrate._wait_for_mac(plan, order) == 4
    assert asked.verbs() == ["start", "cancel", "rerun-failed-jobs", "cancel"]


def test_only_the_checked_commit_is_ever_pushed(batch, monkeypatch, capsys):
    # The branch name was taken by a newer build between the checks and the
    # push: what goes out is the commit `mac` was asked about, nothing newer.
    github = macs(batch, "success")
    ask = integrate._ask_for_mac

    def rebuilt(plan):
        _git(batch.work, "commit", "-q", "--allow-empty", "-m", "not checked for publication")
        return ask(plan)

    monkeypatch.setattr(integrate, "_ask_for_mac", rebuilt)
    assert mac() == 0, capsys.readouterr()
    assert _git(batch.origin, "rev-parse", BATCH) == batch.head != _git(batch.work, "rev-parse", BATCH)
    assert github.asked[0] == ["start", batch.head]


def test_a_green_suite_leaves_the_mac_alone(batch, asked, monkeypatch, tmp_path, capsys):
    _fake_remote_suite(batch, monkeypatch, tmp_path)
    assert integrate.main(["suite"]) == 0, capsys.readouterr()
    assert asked.verbs() == ["start"] and order_file(batch).is_file()


@pytest.mark.parametrize("mode, stopped", [("red", True), ("unreachable", False), ("pass", False)])
def test_only_a_red_harness_run_stops_the_mac(world, monkeypatch, capsys, mode, stopped):  # noqa: F811
    # A machine that did not run it says nothing about the batch.
    world.gh.add(10, world.pr(10, {"b.txt": "b\n", "rust/daemon/src/x.rs": "// x\n"}))
    world.configure_remote()
    assert _build() == 0, capsys.readouterr()
    github = macs(world, "never")
    with monkeypatch.context() as patch:
        patch.setattr(integrate, "_wait_for_mac", lambda *a: 0)
        assert mac() == 0, capsys.readouterr()
    monkeypatch.setenv("FAKE_SSH_MODE", mode)
    assert (integrate.main(["harness"]) == 0) is (mode == "pass"), capsys.readouterr()
    assert ("cancel" in github.verbs()) is stopped and order_file(world).is_file() is not stopped


def test_building_again_stops_the_mac_of_the_batch_before(batch, asked, capsys):
    _git(batch.work, "switch", "-q", "--detach", "origin/master")
    _git(batch.work, "branch", "-q", "-D", BATCH)
    assert _build("--dry-run") == 0, capsys.readouterr()
    assert asked.verbs() == ["start"]           # a dry run changes nothing
    assert _build() == 0, capsys.readouterr()
    assert asked.asked[1:] == [["cancel", str(RUN)]]


def test_building_the_next_batch_leaves_the_mac_of_an_open_one(batch, asked, capsys):
    assert _open(batch) == 0, capsys.readouterr()
    _git(batch.work, "switch", "-q", "--detach", "origin/master")
    assert _build() == 2 and "already open" in capsys.readouterr().err
    assert asked.verbs() == ["start"] and order_file(batch, "open").is_file()


def test_a_batch_opened_during_the_next_build_keeps_its_mac(batch, asked, monkeypatch, capsys):
    # `build` looks for an open batch at its start and merges for minutes.
    other = batch.work.parent / "other"
    _git(batch.work, "worktree", "add", "-q", "--detach", str(other), "origin/master")
    merge = integrate._merge_batch

    def opened_meanwhile(plan, members):
        with monkeypatch.context() as patch:
            patch.chdir(batch.work)
            assert _open(batch) == 0, capsys.readouterr()
        return merge(plan, members)

    monkeypatch.setattr(integrate, "_merge_batch", opened_meanwhile)
    monkeypatch.chdir(other)
    _build()
    assert order_file(batch, "open").is_file() and asked.verbs() == ["start"]


def test_a_red_suite_leaves_the_mac_of_an_open_batch(batch, asked, monkeypatch, tmp_path, capsys):
    assert _open(batch) == 0, capsys.readouterr()
    _fake_remote_suite(batch, monkeypatch, tmp_path, code=1)
    assert integrate.main(["suite"]) == 1
    assert asked.verbs() == ["start"] and order_file(batch, "open").is_file()
    assert mac("--stop") == 0                   # by hand it still stops
    assert asked.verbs() == ["start", "cancel"] and not order_file(batch, "open").exists()


def _wait_polls(monkeypatch, plan, order, count):
    """The waiting `mac` for `count` looks at the batch; it must still wait."""
    class Enough(Exception):
        pass

    polls = []

    def sleep(seconds):
        polls.append(seconds)
        if len(polls) >= count:
            raise Enough

    with monkeypatch.context() as patch:
        patch.setattr(integrate, "_sleep", sleep)
        with pytest.raises(Enough):
            integrate._wait_for_mac(plan, order)


@pytest.mark.parametrize("since", ["branch-gone", "local-commit", "answer-lost-and-master-moved", "open-between",
                                   "asked-meanwhile"])
def test_a_waiting_mac_leaves_the_run_of_an_open_batch(batch, asked, monkeypatch, capsys, since):
    # Its own CI left the job out, so whatever happens here it is still needed.
    plan, order = integrate.Plan.load(BATCH), integrate.MacOrder.load(order_file(batch))
    if since == "open-between":     # after the waiting `mac` read that it is over, before it stops the run
        look = integrate._not_openable

        def opened_meanwhile(plan):
            monkeypatch.setattr(integrate, "_not_openable", look)
            assert _open(batch) == 0, capsys.readouterr()
            batch.gh.pr(900)["statusCheckRollup"] = lanes("SKIPPED")
            return "master moved"

        monkeypatch.setattr(integrate, "_not_openable", opened_meanwhile)
    else:
        assert _open(batch) == 0, capsys.readouterr()
        batch.gh.pr(900)["statusCheckRollup"] = lanes("SKIPPED")
    if since == "asked-meanwhile":
        integrate.MacOrder.forget(BATCH)
        order.save()
    elif since == "branch-gone":
        _git(batch.work, "switch", "-q", "--detach", "origin/master")
        _git(batch.work, "branch", "-q", "-D", BATCH)
    elif since == "local-commit":
        _git(batch.work, "commit", "-q", "--allow-empty", "-m", "a merge of master, not pushed")
    elif since == "answer-lost-and-master-moved":
        lost = integrate.Plan.load(BATCH)
        lost.pr = 0
        lost.save()
        _git(batch.seed, "switch", "-q", "-C", "master", "origin/master")
        _git(batch.seed, "commit", "-q", "--allow-empty", "-m", "master moves")
        _git(batch.seed, "push", "-q", "origin", "master")
    _wait_polls(monkeypatch, plan, order, 3)
    assert asked.verbs() == ["start"] and order_file(batch, "open").is_file()


def test_open_waits_until_a_stopped_mac_has_ended(batch, asked, capsys):
    # The batch's own CI would leave the job to a run that is about to end.
    assert mac("--stop") == 0
    assert _open(batch) == 2
    assert "has not ended it yet" in capsys.readouterr().err
    assert not [args for args, _ in batch.gh.calls if args[:2] == ["pr", "create"]]
    integrate._sleep(10)
    assert _open(batch) == 0, capsys.readouterr()


def test_a_mac_asked_for_while_the_batch_opens_is_the_open_batchs(batch, asked, monkeypatch, capsys):
    hand_over = integrate._hand_over_mac

    def asked_meanwhile(plan):
        order = integrate.MacOrder.of(plan)
        hand_over(plan)
        integrate.MacOrder.forget(BATCH)
        order.save()

    monkeypatch.setattr(integrate, "_hand_over_mac", asked_meanwhile)
    assert _open(batch) == 0, capsys.readouterr()
    assert order_file(batch, "open").is_file() and not order_file(batch).exists()


def test_open_takes_the_mac_before_the_pull_request_exists(batch, asked, monkeypatch, capsys):
    # Another worktree's build sweeps while GitHub creates the pull request.
    create = integrate.gh

    def swept(*args, **kwargs):
        if args[:2] == ("pr", "create"):
            integrate._stop_macs(integrate._worktree_plan_dirs(), "a new batch was built")
        return create(*args, **kwargs)

    monkeypatch.setattr(integrate, "gh", swept)
    assert _open(batch) == 0, capsys.readouterr()
    assert asked.verbs() == ["start"] and order_file(batch, "open").is_file()


@pytest.mark.parametrize("held, opens", [(2, True), (10 ** 6, False)])
def test_open_takes_a_note_another_process_reads_on_windows(batch, asked, monkeypatch, capsys, held, opens):
    replace, tries = os.replace, []

    def shared(source, target):
        if str(source).endswith(integrate.MAC_FILES["asked"]) and len(tries) < held:
            tries.append(source)
            raise PermissionError(13, "The process cannot access the file")
        return replace(source, target)

    monkeypatch.setattr(integrate.os, "replace", shared)
    monkeypatch.setattr(integrate.time, "sleep", lambda seconds: None)
    assert _open(batch) == (0 if opens else 2)
    assert ("is in use" in capsys.readouterr().err) is not opens
    assert order_file(batch, "open").is_file() is opens
    assert bool([args for args, _ in batch.gh.calls if args[:2] == ["pr", "create"]]) is opens


@pytest.mark.parametrize("head, state", [(None, "open"), ("0" * 40, "asked")])
def test_a_second_mac_keeps_whose_request_it_is(batch, asked, monkeypatch, capsys, head, state):
    # `open` took the request and lost GitHub's answer, so the plan has no
    # number. A note of an earlier head says nothing about this one.
    order = integrate.MacOrder.load(order_file(batch))
    integrate.MacOrder.forget(BATCH)
    integrate.MacOrder(BATCH, head or order.head, order.run).save("open")
    monkeypatch.setattr(integrate, "_wait_for_mac", lambda *a: 0)
    assert mac() == 0, capsys.readouterr()
    assert order_file(batch, state).is_file()


def test_a_waiting_mac_finds_the_pull_request_whose_number_was_lost(batch, asked, capsys):
    plan, order = integrate.Plan.load(BATCH), integrate.MacOrder.load(order_file(batch))
    assert _open(batch) == 0, capsys.readouterr()
    lost = integrate.Plan.load(BATCH)
    lost.pr = 0
    lost.save()
    batch.gh.pr(900)["statusCheckRollup"] = [*lanes(None), _run(MAC, None, status="QUEUED")]
    assert integrate._wait_for_mac(plan, order) == 4
    assert asked.verbs() == ["start", "cancel"]


def test_a_pull_request_of_another_head_does_not_keep_the_mac(batch, asked, capsys):
    plan, order = integrate.Plan.load(BATCH), integrate.MacOrder.load(order_file(batch))
    other = integrate.Plan.load(BATCH)
    other.head, other.pr = "0" * 40, 900
    other.save()
    _git(batch.seed, "switch", "-q", "-C", "master", "origin/master")
    _git(batch.seed, "commit", "-q", "--allow-empty", "-m", "master moves")
    _git(batch.seed, "push", "-q", "origin", "master")
    assert integrate._wait_for_mac(plan, order) == 4
    assert asked.verbs() == ["start", "cancel"]


def test_a_push_that_fails_leaves_the_mac_to_be_stopped(batch, asked, monkeypatch, capsys):
    run = integrate.git

    def refused(*args, **kwargs):
        if args[0] == "push":
            raise integrate.Refusal("`git push` failed (1)")
        return run(*args, **kwargs)

    monkeypatch.setattr(integrate, "git", refused)
    assert _open(batch) == 2 and "Nothing was pushed" in capsys.readouterr().err
    assert order_file(batch).is_file() and not order_file(batch, "open").exists()


def test_open_waits_while_the_mac_is_being_asked_for(batch, capsys):
    integrate.MacOrder(BATCH, batch.head, 0).save()
    macs(batch)
    assert _open(batch) == 2 and "right now" in capsys.readouterr().err
    assert mac("--stop") == 0 and _open(batch) == 0, capsys.readouterr()


def test_a_request_whose_answer_was_lost_is_found_again_and_blocks_nothing(batch, capsys):
    github = macs(batch, "never", (0, "success"))
    real = github.__call__

    def lost(args):
        said = real(args)
        if args[0] == "workflow":
            raise integrate.Refusal("`gh workflow run` failed (1): HTTP 502")
        return said

    batch.gh.actions = lost
    assert mac() == 2 and "finds its run" in capsys.readouterr().err
    assert not order_file(batch).exists()
    batch.gh.actions = github
    assert mac() == 0, capsys.readouterr()
    assert github.verbs() == ["start", "cancel", "rerun-failed-jobs"]


def test_mac_asks_for_nothing_when_its_pull_request_is_closed(batch, capsys):
    github = macs(batch, "success")
    opened(batch, capsys, lanes("SKIPPED"))
    batch.gh.pr(900)["state"] = "CLOSED"
    assert mac() == 2 and "nobody needs its Mac" in capsys.readouterr().err
    assert github.asked == []


def test_mac_stop_says_when_the_run_was_over(batch, asked, capsys):
    integrate._sleep(1000)
    assert mac("--stop") == 0 and "was over already" in capsys.readouterr().out
    assert asked.verbs() == ["start"]


def test_a_note_that_cannot_be_read_stops_nothing(batch, asked, capsys):
    plan, order = integrate.Plan.load(BATCH), integrate.MacOrder.load(order_file(batch))
    order_file(batch).write_text("{", encoding="utf-8")
    with pytest.raises(integrate.Refusal, match="is gone from"):
        integrate._wait_for_mac(plan, order)
    assert asked.verbs() == ["start"]


def test_mac_stop_ends_the_waiting_one_too(batch, asked, capsys):
    plan, order = integrate.Plan.load(BATCH), integrate.MacOrder.load(order_file(batch))
    assert mac("--stop") == 0
    assert asked.verbs() == ["start", "cancel"]
    assert integrate._wait_for_mac(plan, order) == 4     # the other terminal
    assert "rerun-failed-jobs" not in asked.verbs() and len(asked.runs) == 1     # and asks no more
    capsys.readouterr()
    assert mac("--stop") == 0 and "no early macOS job was asked for" in capsys.readouterr().out


def test_mac_stop_works_after_the_checkout_left_the_batch(batch, asked, capsys):
    _git(batch.work, "switch", "-q", "--detach", "origin/master")
    assert mac("--stop") == 0
    assert asked.verbs() == ["start", "cancel"] and not order_file(batch).exists()


def test_building_in_another_worktree_stops_the_mac_too(batch, asked, monkeypatch, capsys):
    other = batch.work.parent / "other"
    _git(batch.work, "worktree", "add", "-q", "--detach", str(other), "origin/master")
    monkeypatch.chdir(other)
    assert _build() == 0, capsys.readouterr()
    assert asked.asked[1:] == [["cancel", str(RUN)]]


def test_a_stacked_build_leaves_the_mac_of_its_open_parent(batch, asked, monkeypatch, capsys):
    assert _open(batch) == 0, capsys.readouterr()
    batch.gh.add(11, batch.pr(11, {"c.txt": "c\n"}))
    other = batch.work.parent / "stack workspace"
    _git(batch.work, "worktree", "add", "-q", "--detach", str(other), "origin/master")
    monkeypatch.chdir(other)
    assert _build("--stacked") == 0, capsys.readouterr()
    capsys.readouterr()
    # Its own commit is never merged, so it gets no Mac either.
    assert mac() == 2 and "local gates only" in capsys.readouterr().err
    assert asked.verbs() == ["start"]


@pytest.mark.parametrize("end", ["master-moved", "another-open", "closed", "own-job"])
def test_a_waiting_mac_stops_its_run_when_the_batch_is_over(batch, asked, capsys, end):
    plan, order = integrate.Plan.load(BATCH), integrate.MacOrder.load(order_file(batch))
    if end in ("master-moved", "another-open"):
        if end == "master-moved":
            _git(batch.seed, "switch", "-q", "-C", "master", "origin/master")
            _git(batch.seed, "commit", "-q", "--allow-empty", "-m", "master moves")
            _git(batch.seed, "push", "-q", "origin", "master")
        else:
            batch.gh.history.append({"number": 5, "state": "OPEN", "headRefName": "integrate/2026-10-18-batch-1",
                                     "isCrossRepository": False, "url": "https://github.example/pr/5",
                                     "headRefOid": "5" * 40})
    else:
        assert _open(batch) == 0, capsys.readouterr()
        pull = batch.gh.pr(900)
        pull["statusCheckRollup"] = lanes("SKIPPED")
        if end == "closed":
            pull["state"] = "CLOSED"
        else:       # opened between two requests: scope started the job itself
            pull["statusCheckRollup"] = [*lanes(None), _run(MAC, None, status="QUEUED")]
    assert integrate._wait_for_mac(plan, order) == 4
    assert asked.asked[1:] == [["cancel", str(RUN)]]


@pytest.mark.parametrize("change", [{"head_sha": "0" * 40}, {"event": "pull_request"}], ids=str)
def test_only_the_batchs_own_run_is_ever_cancelled(batch, asked, capsys, change):
    # A number that leads to a run of another commit or event cancels nothing.
    asked.change = change
    assert mac("--stop") == 0
    assert asked.verbs() == ["start"] and "may still run" in capsys.readouterr().err


# ── The guard of the merge ──

def opened(world, capsys, checks):  # noqa: F811
    assert _open(world) == 0, capsys.readouterr()
    capsys.readouterr()
    world.gh.pr(900)["statusCheckRollup"] = checks


def test_open_names_the_early_run_and_merge_takes_its_pass(batch, capsys):
    macs(batch, "success")
    assert mac() == 0, capsys.readouterr()
    opened(batch, capsys, lanes("SKIPPED"))
    (body,) = [text for args, text in batch.gh.calls if args[:2] == ["pr", "create"]]
    assert f"manual CI run {RUN}" in body

    assert integrate.main(["merge"]) == 0, capsys.readouterr()

    assert len(_merge_calls(batch)) == 1 and not order_file(batch, "open").exists()


def test_open_names_no_run_of_an_earlier_head(batch, capsys):
    integrate.MacOrder(BATCH, "0" * 40, RUN).save()
    opened(batch, capsys, lanes("SUCCESS"))
    (body,) = [text for args, text in batch.gh.calls if args[:2] == ["pr", "create"]]
    assert "manual CI run" not in body


def test_mac_asks_for_nothing_when_the_batchs_own_ci_has_the_job(batch, capsys):
    github = macs(batch, "success")
    opened(batch, capsys, lanes("SUCCESS"))
    assert mac() == 0
    assert "own CI has" in capsys.readouterr().out and github.asked == []


@pytest.mark.parametrize("fate, words", [
    ("never", "Wait for it"), ((60, "success"), "Wait for it"), ("failure", "ended failure"),
    ("cancelled", "ended cancelled"), ("timed_out", "ended timed_out"), ("neutral", "ended neutral"),
    ("skipped", "no manual run was asked"),
], ids=str)
def test_merge_refuses_without_a_macs_pass(batch, capsys, monkeypatch, fate, words):
    macs(batch, fate)
    with monkeypatch.context() as patch:
        patch.setattr(integrate, "_wait_for_mac", lambda *a: 0)
        assert mac() == 0, capsys.readouterr()
    if not isinstance(fate, tuple) and fate != "never":
        integrate._sleep(1300)
    opened(batch, capsys, lanes("SKIPPED"))
    assert integrate.main(["merge"]) == 2
    err = capsys.readouterr().err
    assert "no Mac has passed" in err and words in err and _merge_calls(batch) == []


@pytest.mark.parametrize("change", [{"head_branch": "master"}, {"path": ".github/workflows/other.yml"},
                                    {"head_repository": {"full_name": "someone/r"}}, {"event": "push"},
                                    {"head_sha": "0" * 40}], ids=str)
def test_merge_refuses_the_pass_of_a_run_that_is_not_the_batchs(batch, capsys, change):
    github = macs(batch, "success")
    assert mac() == 0, capsys.readouterr()
    opened(batch, capsys, lanes("SKIPPED"))
    github.change = change
    assert integrate.main(["merge"]) == 2
    assert "python ops/integrate.py mac" in capsys.readouterr().err and _merge_calls(batch) == []


def test_merge_refuses_when_the_early_run_cannot_be_read(batch, capsys):
    github = macs(batch, "success")
    assert mac() == 0, capsys.readouterr()
    opened(batch, capsys, lanes("SKIPPED"))
    github.fail = 10 ** 6
    assert integrate.main(["merge"]) == 2
    assert "HTTP 502" in capsys.readouterr().err and _merge_calls(batch) == []


@pytest.mark.parametrize("checks, merges", [
    (lanes("SUCCESS"), True),
    (lanes("SKIPPED", guards="SUCCESS"), True),         # only Rust or documents: no Mac needed
    (lanes("SKIPPED", guards="SUCCESS", run="2"), False),       # guards of another run say nothing
    (lanes("SKIPPED", guards="SKIPPED"), False),        # the Python lanes ran, the Mac did not
    (lanes("SKIPPED"), False), (lanes("NEUTRAL", guards="SUCCESS"), False),
    (lanes(None, guards="SUCCESS"), False), (lanes(None), False),
], ids=["own-pass", "not-needed", "guards-of-another-run", "guards-skipped", "skipped", "neutral", "absent-guards",
        "absent"])
def test_merge_without_an_early_run_needs_the_batchs_own(batch, capsys, checks, merges):
    opened(batch, capsys, checks)
    assert integrate.main(["merge"]) == (0 if merges else 2), capsys.readouterr()
    assert bool(_merge_calls(batch)) is merges
    if not merges:
        assert "no Mac has passed" in capsys.readouterr().err


def test_a_lane_runs_skipped_checks_never_stand_for_the_batchs(batch, capsys):
    # GitHub lists no manual run among a pull request's checks today. If it
    # did, the lane run's skipped `test` would be the newest of its name and
    # hide a red one.
    def at(name, conclusion, number, started="2026-10-21T10:00:00Z"):
        return {**_run(name, conclusion, started=started),
                "detailsUrl": f"https://github.com/o/r/actions/runs/{number}/job/1"}
    later = "2026-10-21T11:00:00Z"
    lane = [at("scope", "SKIPPED", 2, later), at("test", "SKIPPED", 2, later), at(MAC, "SUCCESS", 2, later)]
    own = [at(name, "SUCCESS", 1) for name in ("scope", MAC, "Parity / ubuntu-latest", "Parity / windows-latest")]
    opened(batch, capsys, [*own, at("test", "FAILURE", 1), *lane])
    assert integrate.main(["merge"]) == 2
    assert "test (FAILURE)" in capsys.readouterr().err and _merge_calls(batch) == []
    # Nor does its macOS job pass as the batch's own: `early_job` judges it.
    batch.gh.pr(900)["statusCheckRollup"] = [*(c for c in own if c["name"] != MAC), at("test", "SUCCESS", 1), *lane]
    assert integrate.main(["merge"]) == 2
    assert "no Mac has passed" in capsys.readouterr().err
