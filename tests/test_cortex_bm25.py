"""BM25 lexical channel on cortex fact retrieval (service layer).

The turn-path pool (cms.py) has had hybrid dense+BM25 retrieval since
0.9.0; cortex fact retrieval stayed pure dense cosine. That asymmetry is
measurable: on the 2026-07-30 ceiling-e2e run, a "How many Korean
restaurants…" question was served 7 facts about basmati rice — the dense
channel bridges neither identifiers nor rare exact tokens, which is the
documented reason BM25 exists for the turn pool.

These tests pin the service-level contract for `cortex_search(bm25=...)`:
same tri-state override as `memory_search`, same `memory.bm25` config
family, and — the load-bearing piece — lexical hits are gated by the
normalised `bm25.min_score`, NOT by the caller's dense `min_score` floor,
so a fact the dense channel scores below the floor can still be served
when the query names it exactly.

Like test_cortex_contenders.py this runs against a real MemoryService
(offline embedder). Most tests here only READ an identical seeded corpus, so
they share one module-scoped seeded service; the two that seed a different
corpus take conftest's ``pristine_service`` instead.
"""
from __future__ import annotations

import pytest

from pseudolife_memory.service import MemoryService

pytestmark = pytest.mark.real_model

# Filler facts so the BM25 index has a corpus with real IDF spread.
# Fillers are deliberately spread across semantic distance from the test
# queries (one ops-adjacent, the rest remote): three ops-flavored fillers
# once clustered within 0.004 fused score of each other against the
# ops-flavored query below, which put the lockstep assertions at the mercy
# of cross-environment embedding numerics (the 2026-08 CI flap). The
# knife-edge guard inside the lockstep tests enforces the separation.
_FILLER = [
    ("dinner party menu", "selected side dishes", "kimchi and bokkeumbap"),
    ("basmati rice", "cooking tips", "soak before cooking, correct ratio"),
    ("hallway repaint", "chosen color", "sage green"),
    ("payments-db", "host", "10.0.0.7"),
    ("garden birdfeeder", "refill cadence", "weekly, sunflower hearts"),
]


def _seed(svc: MemoryService) -> None:
    for e, a, v in _FILLER:
        svc.cortex_write(e, a, v, provenance=["seed"])
    # The target: an identifier-style token with no semantic neighbours.
    svc.cortex_write("ticket PRB052840832", "workflow",
                     "Knowledge Search; Problems; Private Task",
                     provenance=["seed"])


@pytest.fixture(scope="module")
def seeded_service(tmp_path_factory):
    """One service per module, seeded ONCE with ``_seed``'s six facts, for the
    tests that only READ that corpus.

    Deliberately its own service rather than conftest's ``warm_service``: the
    two set-slot tests below take ``pristine_service``, which empties
    warm_service's bank, so sharing one service would make this corpus depend
    on file order. Any test that WRITES must take ``pristine_service``, not
    this fixture — a write here leaks into every later reader.
    """
    svc = MemoryService(data_dir=tmp_path_factory.mktemp("cortex-bm25"))
    _seed(svc)
    return svc


def test_bm25_serves_lexical_fact_the_dense_floor_drops(seeded_service):
    svc = seeded_service
    # min_score=0.99: no dense cosine hit survives, so anything
    # returned came through the lexical channel.
    got = svc.cortex_search("redistribute PRB052840832", top_k=5,
                            min_score=0.99, bm25=True)["entries"]
    assert any("PRB052840832" in e["entity"] for e in got), got
    # Same call without the lexical channel: starved.
    got_off = svc.cortex_search("redistribute PRB052840832", top_k=5,
                                min_score=0.99, bm25=False)["entries"]
    assert got_off == []


def test_bm25_cortex_defaults_off_even_when_turn_pool_is_on(seeded_service):
    """The 2026-07-30 pre-registered _s A/B failed (bm25-ab-confirmation.json:
    56/78 contexts changed, zero accuracy/commit-rate movement, ~1 question
    cost on the oracle gate slice), so the cortex-side channel ships OPT-IN:
    `memory.bm25.cortex_enabled = False` by default, independent of the turn
    pool's `enabled = True`."""
    svc = seeded_service
    assert svc.config.memory.bm25.enabled is True          # turn pool on
    assert svc.config.memory.bm25.cortex_enabled is False  # facts off
    # Default call: dense only — the lexical fact channel must not fire.
    assert svc.cortex_search("redistribute PRB052850000 PRB052840832",
                             top_k=5, min_score=0.99)["entries"] == []
    # Config opt-in turns it on without a per-call override.
    svc.config.memory.bm25.cortex_enabled = True
    try:
        got = svc.cortex_search("redistribute PRB052850000 PRB052840832",
                                top_k=5, min_score=0.99)["entries"]
        assert any("PRB052840832" in e["entity"] for e in got)
        # Per-call False overrides config True (tri-state preserved).
        assert svc.cortex_search("redistribute PRB052850000 PRB052840832",
                                 top_k=5, min_score=0.99,
                                 bm25=False)["entries"] == []
    finally:
        # The service is module-scoped: leaving the opt-in on would silently
        # change the channel default for every later test in this file.
        svc.config.memory.bm25.cortex_enabled = False


def test_bm25_boost_raises_score_of_lexical_match(seeded_service):
    svc = seeded_service
    query = "workflow for ticket PRB052840832"

    def score_of(entries):
        for e in entries:
            if "PRB052840832" in e["entity"]:
                return e["score"]
        return None

    on = score_of(svc.cortex_search(query, top_k=6, bm25=True)["entries"])
    off = score_of(svc.cortex_search(query, top_k=6,
                                     bm25=False)["entries"])
    assert on is not None
    # Load-bearing check: with the channel disabled the fused boost
    # disappears — the same fact scores strictly lower (or is absent).
    assert off is None or on > off


def test_bm25_entries_keep_cortex_shape(seeded_service):
    """Lexically-injected entries carry the same dict shape as dense hits
    (entity/attribute/value/score/contested), so consumers cannot tell
    the channels apart structurally."""
    got = seeded_service.cortex_search("PRB052840832", top_k=3,
                                       min_score=0.99, bm25=True)["entries"]
    assert got, "lexical channel should have served the identifier fact"
    entry = got[0]
    for key in ("entity", "attribute", "value", "score", "contested"):
        assert key in entry, f"missing {key!r} in {entry}"


