"""The CI entry for daemon scenarios of ``run.py`` that no other step runs.

Until December 2026 these ran only by hand, so a fault they catch went out
unseen. The "Recorded daemon scenarios" step of the Linux cli-store parity
shard runs this file, which ``rust/ci/harness-test-selections.json``
classifies as native. ``rust/ci/inventory.py`` reads ``SCENARIOS`` to know
which scenarios CI runs, so the table stays a plain literal.

Each scenario runs as it is and, where the daemon has a deliberate break that
it must notice, with that break, so it cannot lose its force unseen.
``run.py`` answers 0 for a scenario it skips; the case count rules that out.

Inside GitHub Actions nothing here passes by skipping. On a dev box, name a
daemon built with ``--features mutants`` in ``PL_RECORDED_SCENARIOS_DAEMON``.
"""
from __future__ import annotations

import json
import os
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from ci_scripts import daemon_from, run_script  # noqa: E402

DAEMON_ENV = "PL_RECORDED_SCENARIOS_DAEMON"
# What each one proves; how run.py runs it ("golden" against its recording,
# "live" against the values in the scenario itself); its number of cases; the
# break in the daemon, and what must notice it: a case, or, after "error: ",
# the words of the scenario's own refusal of the bank.
SCENARIOS = {
    # A database that refuses connections is a 503 naming it, and the daemon
    # is ready again without a restart. No Rust test does this (#2547).
    "db-lost": ("live", 2, "health-omits-db", "health while the database refuses connections"),
    # So is a bank whose writer lease another process holds, until it is free.
    "lease-held": ("live", 3, "no-backoff", "search before the next try"),
    # The MCP protocol without a session: routing, envelope and every refusal.
    "mcp-modern": ("golden", 49, "mcp-modern-envelope-ignored", "no meta"),
    # Its subscriptions name themselves and hear of a changed tool list.
    "mcp-modern-subscriptions": ("golden", 2, "mcp-modern-subscription-id-lost", "honored subscription filter"),
    # A cancelled store answers "Request cancelled" and is stored all the same.
    "mcp-cancellation": ("golden", 2, "mcp-cancel-ignored", "cancelled request settlement"),
    # Without a session a posted cancellation changes nothing. The daemon has
    # no break for it: seen red in December 2026 on a daemon built to obey one.
    "mcp-modern-cancellation": ("golden", 3, None, None),
    # Undoing a dream answers "skipped:no_reversal" for a journal row that has
    # no reversal, and keeps the dream cursor and the journal. The daemon's
    # break leaves the run unmarked; all three were seen red in December 2026
    # on daemons built to break them.
    "mcp-dream-rollback": ("golden", 6, "mcp-dream-rollback-audit-kept",
                           "cursor and journal retained; run audit updated"),
    # memory_search's explain traces a ranking and does not change it.
    "mcp-search-explain": ("golden", 9, "trace-no-trace", "explain implies verbose"),
    # An idle session is closed, titled and dreamed about once, and a restart
    # keeps all of it. The break shows that the bank is compared; what each of
    # the three is about was seen red in December 2026 on daemons built to
    # move a close, to lose a tombstone and to dream after a refusal.
    "session-restart": ("live", 2, "skip-lease-epoch", "error: writer_lease_epoch"),
    # The same for an empty session, which is deleted and leaves a tombstone.
    "session-tombstone-restart": ("live", 2, "skip-lease-epoch", "error: writer_lease_epoch"),
    # An unreadable resume setting closes the sessions and starts no dream.
    "session-resume-refusal": ("live", 1, "skip-lease-epoch", "error: writer_lease_epoch"),
}
# One run takes 1 to 15 s, most of it waiting, so a few run side by side. The
# limit ends a daemon that never starts well inside the step's own time limit.
AT_ONCE, LIMIT, GRACE = 4, 150, 60


@pytest.fixture(scope="module")
def runs(tmp_path_factory):
    """(scenario, break or None) -> its running or finished run: run.py's
    exit code, its output and the scenario's cases."""
    daemon = daemon_from(DAEMON_ENV)
    root = tmp_path_factory.mktemp("recorded-scenarios")

    def run(name, mutant):
        result = root / f"{name}-{mutant}.json"
        env = {**os.environ, "PL_HARNESS_SLICE": "w1a", "PL_HARNESS_SCRATCH": str(root / f"homes-{name}-{mutant}"),
               "TZ": "UTC"}  # the recordings hold dates
        env.pop("PSEUDOLIFE_DAEMON_MUTANT", None)
        arguments = ["run.py", SCENARIOS[name][0], "--only", name, "--rust-bin", str(daemon), "--out", str(result)]
        if mutant:
            env["PSEUDOLIFE_DAEMON_MUTANT"] = mutant
            # The daemon must count as started although its /health is broken.
            arguments.append("--settle-with-search")
        code, output = run_script(arguments, env, limit=LIMIT, grace=GRACE)
        scenarios = json.loads(result.read_text(encoding="utf-8"))["scenarios"]
        assert [s["scenario"] for s in scenarios] == [name], f"run.py did not run {name}: {output[-1500:]}"
        return code, output, scenarios[0]["cases"]

    wanted = [(name, mutant) for name, row in SCENARIOS.items() for mutant in {None, row[2]}]
    with ThreadPoolExecutor(AT_ONCE) as pool:
        yield {key: pool.submit(run, *key) for key in wanted}


@pytest.mark.parametrize("name", SCENARIOS)
def test_scenario(runs, name):
    code, output, cases = runs[name, None].result()
    assert code == 0, f"{name} exited {code}: {output[-3000:]}"
    assert len(cases) == SCENARIOS[name][1], f"{name} ran {len(cases)} cases"


@pytest.mark.parametrize("name", [name for name, row in SCENARIOS.items() if row[2]])
def test_a_deliberate_break_turns_the_scenario_red(runs, name):
    _, count, mutant, witness = SCENARIOS[name]
    code, output, cases = runs[name, mutant].result()
    red = [case["case"] for case in cases if case["diffs"]]
    refusal = witness.removeprefix("error: ")
    if refusal != witness:
        noticed = red == ["scenario error"] and refusal in str(cases[0]["diffs"])
    else:
        # The same number of cases: an error that ended the scenario is no verdict.
        noticed = len(cases) == count and witness in red
    assert code == 1 and noticed, \
        f"{mutant} did not turn {witness!r} of {name} red (exit {code}, {len(cases)} cases, red {red}): {output[-1500:]}"
