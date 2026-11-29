"""rebuild_contexts.py must strip EVERY arm's verdict, not three of them.

It rewrites the cortex/hybrid contexts under new serving knobs and strips
the verdicts so the answer phase re-runs. A comparator arm's verdict left
behind is a stale judgement sitting beside freshly rebuilt contexts — and
`leak_check.py` does not filter on judged-ness, so a half-answered file
would produce a real-looking artifact whose arms are averaged over
different row sets.
"""
from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "evals"))

import replicate  # noqa: E402


def test_is_judge_field_is_the_one_rule_both_strippers_use():
    assert replicate.is_judge_field("refind_correct")
    assert replicate.is_judge_field("hybrid_ctg_context_tokens")
    assert replicate.is_judge_field("nomem_response")
    # answerability_probe --judge verdicts are judged fields too: a
    # rebuilt or replicated row must not carry a stale one.
    assert replicate.is_judge_field("rag_answerable_judge")
    # row fields that merely look similar must survive
    for keep in ("answer_in_current_fact", "gold_in_question",
                 "refind_top_k", "question_id", "contexts", "answer"):
        assert not replicate.is_judge_field(keep)


