"""Token-matched rag arms (rag1, rag2, ragb<N>) in the retained readers.

The arms' serving and rebuild tests were deleted with the frozen Python
LongMemEval and BEAM harnesses; what stays pins the readers that still
aggregate their committed rows (``replicate``, ``beam_within_run_pairs``).

Every comparison published before 2026-09-04 pitted a ~160-token fact
context against a ~1,200-token raw-turn context and reported accuracy and
tokens as two findings. These arms serve the rag control's EXACT
retrieval, ranking and formatting at a narrower budget, so the two read as
one trade-off.
"""
from __future__ import annotations

import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "evals"))

import replicate  # noqa: E402


# ── the arms survive the answer/report/replicate path ─────────────────────
def _judged_row(qid, **arms):
    row = {"question_id": qid, "cortex_response": "the answer",
           "rag_context_tokens": 300, "cortex_context_tokens": 40,
           "hybrid_context_tokens": 340}
    for arm, ok in arms.items():
        row[f"{arm}_correct"] = ok
        row.setdefault(f"{arm}_context_tokens", 100)
        row[f"{arm}_response"] = "x"
    return row


def _rows(**arms):
    return [_judged_row(f"q{i}", **arms) for i in range(3)]


def test_replicate_aggregates_and_strips_the_new_arms():
    """PR #235 fixed exactly this class for refind/nomem: a comparator arm
    whose keys reach agg/compare/strip must not KeyError, and must not be
    left behind as a stale verdict on a stripped replicate."""
    rows = _rows(rag=True, cortex=False, hybrid=True, rag1=True, ragb300=False)
    assert "rag1" in replicate.row_arms(rows[0])
    agg = replicate.aggregate({"t1": rows, "t2": rows})
    for arm in ("rag", "cortex", "hybrid", "cascade", "rag1", "ragb300"):
        assert agg["arms"][arm]["mean"] is not None
    stripped = replicate.strip_judged(rows)
    assert not any(k.startswith(("rag1_", "ragb300_")) for k in stripped[0])
    assert replicate.judged_arms(rows) == (
        "rag", "cortex", "hybrid", "cascade", "rag1", "ragb300")


def test_gate_verdict_ignores_arms_the_baseline_never_carried():
    """A rag-lite run must not fail the gate for carrying EXTRA arms."""
    rows = _rows(rag=True, cortex=True, hybrid=True, rag1=True)
    agg = replicate.aggregate({"t1": rows, "t2": rows})
    baseline = {"arms": {a: {"mean": 0.5, "margin": 0.03}
                         for a in ("rag", "cortex", "hybrid")}}
    assert replicate.gate_verdict(agg, baseline) == []


def test_question_rates_and_permutation_take_a_rag_lite_arm():
    rows_a = _rows(rag=True, cortex=True, hybrid=True, rag1=True)
    rows_b = _rows(rag=True, cortex=True, hybrid=True, rag1=False)
    a = replicate.question_rates({"t": rows_a}, "rag1")
    b = replicate.question_rates({"t": rows_b}, "rag1")
    assert replicate.paired_permutation(a, b, n=200)["delta"] == 1.0


# ── BEAM: token accounting ────────────────────────────────────────────────
def test_beam_within_run_pairs_reports_tokens_beside_chars():
    sys.path.insert(0, str(REPO / "evals"))
    from beam_within_run_pairs import pair_run
    rows = [
        # recorded field present: used verbatim
        {"type": "t", "rag_score": 1.0, "x_score": 0.0,
         "contexts": {"rag": "abcd" * 10, "x": "ab" * 10},
         "rag_context_tokens": 10, "x_context_tokens": 5},
        # legacy row: estimated from the persisted characters (len//4)
        {"type": "t", "rag_score": 0.0, "x_score": 1.0,
         "contexts": {"rag": "a" * 40, "x": ""}},
    ]
    d = pair_run(rows, ["x"], perms=200, seed=0)
    assert d["control_context_tokens_mean"] == 10        # (10 + 10) / 2
    # 5 and max(1, 0) — the estimator floors at 1, so a served-nothing arm
    # reads 1 token beside 0 characters
    assert d["arms"]["x"]["context_tokens_mean"] == 3
    assert d["arms"]["x"]["context_chars_mean"] == 10
