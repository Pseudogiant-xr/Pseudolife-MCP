"""The CI entry for the review-queue judges' end-to-end scenarios.

The dream sweep's judges accept, reject, dismiss, delete and fold entries of
the review queues without a human. The Rust tests pin each judge's rules; only
the scenarios of ``w2e_queue_judges.py`` run the sweep that applies them, on a
real daemon with a scripted model. The "Queue judge scenarios" step of the
Linux cli-store parity shard runs this file, which
``rust/ci/harness-test-selections.json`` classifies as native.

Each scenario runs as it is, and once more with each deliberate break that it
must notice, by the check named here. No Rust test noticed any of the nine
(measured in December 2026).

The daemon embeds with the small offline model of ``embedding_fixture.py``.
Inside GitHub Actions nothing here passes by skipping. On a dev box, name a
daemon built with ``--features mutants`` in ``PL_QUEUE_JUDGES_DAEMON``.
"""
from __future__ import annotations

import json
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from ci_scripts import daemon_from, offline_model_environment, run_script  # noqa: E402

DAEMON_ENV = "PL_QUEUE_JUDGES_DAEMON"
# Each scenario and its number of steps, the daemon's start included.
STEPS = {"junk-auto": 4, "link-auto": 3, "link-two-vote-same-model": 3, "candidate-auto": 3,
         "curation-auto-distinct": 2, "curation-shadow": 2, "curation-auto-fold": 2}
# Each break, its scenario, and words that single out the check it must fail.
BREAKS = {
    # deletes an entity with too much evidence for an automatic deletion
    "mcp-dream-junk-no-evidence-bar": ("junk-auto", ["'hub'"]),
    # keeps an entity without recording the automatic decision
    "mcp-dream-junk-keep-unrecorded": ("junk-auto", ["automatic_review_decision_v1", "'keep'"]),
    # applies a changed relation that only a human may apply
    "mcp-dream-link-retype-applied": ("link-auto", ["'detector: p4'"]),
    # counts two votes of one model as two opinions
    "mcp-dream-link-two-vote-same-model": ("link-two-vote-same-model", ["'detector: p1'"]),
    # dismisses a pair without recording the automatic decision
    "mcp-dream-candidate-dismiss-unrecorded": (
        "candidate-auto", ["automatic_review_decision_v1", "'dismiss'", "'active'"]),
    # judges a pair on evidence that the same tick has just changed
    "mcp-dream-candidate-endpoint-stale": (
        "candidate-auto", ["automatic_review_decision_v1", "'reopened'"]),
    # dismisses a duplicate listing without marking the dismissal automatic
    "mcp-dream-curation-distinct-unmarked": ("curation-auto-distinct", ["curation_auto_dismissals_v1"]),
    # dismisses in shadow mode, which only records
    "mcp-dream-curation-shadow-dismisses": ("curation-shadow", ["dismissed_pairs"]),
    # retires a duplicate lesson without its audit record
    "mcp-dream-curation-fold-unaudited": ("curation-auto-fold", ["store_decisions"]),
}
# One run takes 10 to 17 s, most of it waiting for the sweep to go quiet, so a
# few run side by side. The limit ends one that never settles inside the
# step's own time limit.
AT_ONCE, LIMIT, GRACE = 4, 150, 60


@pytest.fixture(scope="module")
def runs(tmp_path_factory):
    """(scenario, break or None) -> its running or finished run."""
    daemon = daemon_from(DAEMON_ENV)
    root = tmp_path_factory.mktemp("queue-judges")
    environment = offline_model_environment(root / "model", "w2e")

    def run(name, mutant):
        result = root / f"{name}-{mutant}.json"
        env = {**environment, "PSEUDOLIFE_DAEMON_MUTANT": mutant} if mutant else environment
        code, output = run_script(["w2e.py", "live", "--only", name, "--rust-bin", str(daemon),
                                   "--out", str(result)], env, limit=LIMIT, grace=GRACE)
        report = json.loads(result.read_text(encoding="utf-8"))
        assert report["complete"], f"{name} did not finish: {output[-3000:]}"
        (scenario,) = report["scenarios"]
        assert (scenario["scenario"], len(scenario["steps"])) == (name, STEPS[name]), output[-1500:]
        return code, output, [diff for step in scenario["steps"] for diff in step["diffs"]]

    wanted = [(name, None) for name in STEPS] + [(name, m) for m, (name, _) in BREAKS.items()]
    with ThreadPoolExecutor(AT_ONCE) as pool:
        yield {key: pool.submit(run, *key) for key in wanted}


@pytest.mark.parametrize("name", STEPS)
def test_scenario(runs, name):
    code, output, diffs = runs[name, None].result()
    assert (code, diffs) == (0, []), output[-3000:]


@pytest.mark.parametrize("mutant", BREAKS)
def test_a_deliberate_break_fails_its_check(runs, mutant):
    name, words = BREAKS[mutant]
    code, output, diffs = runs[name, mutant].result()
    failed = [diff for diff in diffs if diff.startswith("expect ") and all(word in diff for word in words)]
    assert code == 1 and len(failed) == 1, f"{mutant} did not fail its check of {name}: {output[-3000:]}"
