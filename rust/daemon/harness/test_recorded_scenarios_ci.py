"""The CI entry for daemon scenarios of ``run.py`` that no other step runs.

Until December 2026 these ran only by hand, so a fault they catch went out
unseen. The "Recorded daemon scenarios" step of the Linux cli-store parity
shard runs this file, which ``rust/ci/harness-test-selections.json``
classifies as native. ``rust/ci/inventory.py`` reads ``SCENARIOS`` to know
which scenarios CI runs, so the table stays a plain literal.

Each scenario runs twice: as it is, and with a deliberate break in the daemon
that must turn the named case red, so a scenario cannot lose its force unseen.
``run.py`` answers 0 for a scenario it skips; the case count rules that out.

Inside GitHub Actions nothing here passes by skipping. On a dev box, name a
daemon built with ``--features mutants`` in ``PL_RECORDED_SCENARIOS_DAEMON``.
"""
from __future__ import annotations

import json
import os
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from ci_scripts import daemon_from, run_script  # noqa: E402

DAEMON_ENV = "PL_RECORDED_SCENARIOS_DAEMON"
# What each one proves; how run.py runs it ("golden" against its recording,
# "live" against the values in the scenario itself); its number of cases; the
# break in the daemon, and a case that must notice it.
SCENARIOS = {
    # A database that refuses connections is a 503 naming it, and the daemon
    # is ready again without a restart. No Rust test does this (#2547).
    "db-lost": ("live", 2, "health-omits-db", "health while the database refuses connections"),
    # The MCP protocol without a session: routing, envelope and every refusal.
    "mcp-modern": ("golden", 49, "mcp-modern-envelope-ignored", "no meta"),
    # Its subscriptions name themselves and hear of a changed tool list.
    "mcp-modern-subscriptions": ("golden", 2, "mcp-modern-subscription-id-lost", "honored subscription filter"),
    # memory_search's explain traces a ranking and does not change it.
    "mcp-search-explain": ("golden", 9, "trace-no-trace", "explain implies verbose"),
}
# One scenario takes 1 to 10 s. The limit ends a daemon that never starts well
# inside the step's own time limit.
LIMIT, GRACE = 180, 60


@pytest.fixture(scope="module")
def daemon():
    return daemon_from(DAEMON_ENV)


def run_scenario(daemon, tmp_path, name, mutant=None):
    """run.py's exit code, output and the scenario's cases."""
    result = tmp_path / "result.json"
    env = {**os.environ, "PL_HARNESS_SLICE": "w1a", "PL_HARNESS_SCRATCH": str(tmp_path / "homes"),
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


@pytest.mark.parametrize("name", SCENARIOS)
def test_scenario(daemon, tmp_path, name):
    code, output, cases = run_scenario(daemon, tmp_path, name)
    assert code == 0, f"{name} exited {code}: {output[-3000:]}"
    assert len(cases) == SCENARIOS[name][1], f"{name} ran {len(cases)} cases"


@pytest.mark.parametrize("name", SCENARIOS)
def test_a_deliberate_break_turns_the_scenario_red(daemon, tmp_path, name):
    _, count, mutant, witness = SCENARIOS[name]
    code, output, cases = run_scenario(daemon, tmp_path, name, mutant)
    red = [case["case"] for case in cases if case["diffs"]]
    # The same number of cases: an error that ended the scenario is no verdict.
    assert code == 1 and len(cases) == count and witness in red, \
        f"{mutant} did not turn {witness!r} of {name} red (exit {code}, {len(cases)} cases, red {red}): {output[-1500:]}"
