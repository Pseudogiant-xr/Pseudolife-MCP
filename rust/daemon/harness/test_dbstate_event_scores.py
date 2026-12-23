"""Retrieval events compare within the search harnesses' score tolerance.

A retrieval event's served scores rest on float32 arithmetic over the bank's
embeddings, so they compare within a tolerance, and nothing else does.
"""
from __future__ import annotations

import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parents[2]))

import dbstate  # noqa: E402


def _events(dense: float, score: float = 0.5, rank: int = 0, query: str = "probe") -> dict:
    served = [{"entry_id": 7, "score": score, "rank": rank, "via": "dense", "bank": "flat",
               "components": {"dense": dense, "bm25": 1.25, "recency": 0.0}}]
    return {"catalog": {}, "rows": {
        "public.retrieval_events": {"columns": ["id", "query_text", "served", "created_at"],
                                    "rows": [[1, query, served, "<created_at>"]]},
        "public.notes": {"columns": ["id", "weight"], "rows": [[1, 0.25]]}}}


def _diff(a: dict, b: dict) -> list[str]:
    return dbstate.diff(*dbstate.event_scores_free(a, b))


def test_a_dense_score_within_float32_noise_compares_equal():
    assert _diff(_events(0.3123456), _events(0.3123456 + 1e-6)) == []
    assert _diff(_events(0.3, score=0.5), _events(0.3, score=0.5 + 1.4e-6)) == []


def test_a_score_apart_by_more_than_the_tolerance_still_differs():
    tol = dbstate.EVENT_SCORE_TOL
    assert _diff(_events(0.3), _events(0.3 + 1e-3))
    assert _diff(_events(0.3), _events(0.3 + 10 * tol))
    assert _diff(_events(0.3, score=0.5), _events(0.3, score=0.5 + 10 * tol))


def test_no_other_column_or_field_is_loosened():
    # An event's other served fields and columns are compared exactly.
    assert _diff(_events(0.3), _events(0.3, rank=1))
    assert _diff(_events(0.3), _events(0.3, query="probe two"))
    # So is a float outside the retrieval events.
    a, b = _events(0.3), _events(0.3)
    b["rows"]["public.notes"]["rows"] = [[1, 0.25 + 1e-9]]
    assert _diff(a, b)
    # The inputs are left as they are.
    a, b = _events(0.3), _events(0.3 + 1e-6)
    _diff(a, b)
    assert a["rows"]["public.retrieval_events"]["rows"][0][2][0]["components"]["dense"] == 0.3


def test_w2e_events_keep_their_score_tolerance():
    """Review (Opus): comparing the two modules' constants could not fail
    once w2e aliased them. This pins w2e's own behaviour: a score inside the
    tolerance compares equal, one ten times outside it differs."""
    import w2e
    tol = dbstate.EVENT_SCORE_TOL
    assert w2e.events_diff(_events(0.3), _events(0.3 + tol / 2)) == []
    assert w2e.events_diff(_events(0.3), _events(0.3 + tol * 10))


def test_w2e_events_still_show_a_different_query_or_an_extra_search():
    """events_diff matches by id, so a run that searched something else, or
    once more, still differs."""
    import w2e
    assert w2e.events_diff(_events(0.3), _events(0.3, query="probe two")) == [
        'retrieval_events[1].query_text: python "probe" vs rust "probe two"']
    a, b = _events(0.3), _events(0.3)
    b["rows"]["public.retrieval_events"]["rows"].append(
        [2, "probe Hub", [], "<created_at>"])
    assert w2e.events_diff(a, b) == ["retrieval_events[2]: row only in rust"]
