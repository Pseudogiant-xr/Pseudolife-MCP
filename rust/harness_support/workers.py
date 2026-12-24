"""How the harness tests are shared among pytest-xdist workers, and the proof
that all of them ran.

xdist replaces a worker that dies. If one never starts, it gives up after a
few tries, runs no test at all and still ends with exit 0 (3.8.0, seen on 24
December 2026), and a worker that dies after its last test leaves no trace in
the exit code either. The batch's harness run decides whether a batch may
open, so here such a run never ends as passed."""
import pytest

# Files whose tests xdist may hand out one by one; every other file stays whole
# on one worker. test_workflow.py starts PowerShell 276 times, its tests share
# nothing, and whole it took 861 of the 911 seconds of the batch harness's run
# with four workers (Windows dev VM, 24 December 2026).
SPLIT_FILES = frozenset({"rust/ci/test_workflow.py"})
# The exit code of a run whose tests did not all run, or that lost a worker:
# none of pytest's own. ops/rust-harness-remote.ps1 reports it as not run.
INCOMPLETE = 70


def work_unit(nodeid):
    """What one worker takes as a whole: a test's file, or in SPLIT_FILES the
    test alone."""
    file = nodeid.split("::", 1)[0]
    return nodeid if file in SPLIT_FILES else file


class Workers:
    """The controller's side of a run with workers."""

    def __init__(self):
        self.collected, self.finished, self.lost = set(), set(), []

    def pytest_xdist_make_scheduler(self, config, log):
        """`--dist loadfile`, with `work_unit` as the unit."""
        if config.getoption("dist") != "loadfile":
            return None
        from xdist.scheduler import LoadFileScheduling

        class Scheduling(LoadFileScheduling):
            def _split_scope(self, nodeid):
                return work_unit(nodeid)

        return Scheduling(config, log)

    def pytest_xdist_node_collection_finished(self, node, ids):
        self.collected.update(ids)

    def pytest_runtest_logfinish(self, nodeid, location):
        self.finished.add(nodeid)

    def pytest_testnodedown(self, node, error):
        if error:
            self.lost.append(f"{node.gateway.id}: {str(error).strip().splitlines()[-1]}")

    def problems(self):
        found = [f"worker {lost}" for lost in self.lost[:4]]
        missing = sorted(self.collected - self.finished)
        if missing:
            found.append(f"{len(missing)} of {len(self.collected)} collected tests never ran, {missing[0]} among them")
        return found

    @pytest.hookimpl(trylast=True)
    def pytest_sessionfinish(self, session, exitstatus):
        # A failed test, an interrupt or -x already says that it is no pass.
        if exitstatus == 0 and self.problems():
            session.exitstatus = INCOMPLETE

    def pytest_terminal_summary(self, terminalreporter):
        for problem in self.problems():
            terminalreporter.write_line(f"INCOMPLETE RUN: {problem}", red=True)


def register(config):
    """Watch the run from its own process, not from a worker. Without workers
    nothing is counted, and without xdist its hooks do not exist."""
    if config.pluginmanager.hasplugin("xdist") and not hasattr(config, "workerinput"):
        config.pluginmanager.register(Workers(), "harness-workers")
