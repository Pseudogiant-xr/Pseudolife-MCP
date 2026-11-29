import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from pseudolife_memory.memory import recall as rc  # noqa: E402


class _FakeSvc:
    """Weak search (returns only snippets sharing a query token) + a structural
    graph, so multi-hop terminals are reachable ONLY via graph traversal."""

    def __init__(self, snippets, edges):
        self.snippets = snippets
        self.edges = edges  # list[(src, rel, dst)]

    def search(self, query, top_k=5):
        import re
        toks = set(re.findall(r"[\w-]+", query.lower()))
        hits = [s for s in self.snippets
                if toks & set(re.findall(r"[\w-]+", s.lower()))][:top_k]
        return {"entries": [{"text": s} for s in hits]}

    def graph(self, entity, depth=1):
        nbrs = set()
        for (s, _r, d) in self.edges:
            if s == entity:
                nbrs.add(d)
            if d == entity:
                nbrs.add(s)
        nodes = [{"entity": entity, "facts": [{"attribute": "t", "value": entity}]}]
        nodes += [{"entity": n, "facts": []} for n in sorted(nbrs)]
        edges = [{"src": s, "relation": r, "dst": d, "derived": False}
                 for (s, r, d) in self.edges if s == entity or d == entity]
        return {"found": True, "nodes": nodes, "edges": edges, "paths": []}


def _two_hop():
    snippets = ["alpha depends-on beta", "ZZZ runtime note gamma here"]
    edges = [("alpha", "depends-on", "beta"), ("beta", "runs-on", "gamma")]
    return _FakeSvc(snippets, edges)


def test_mechanical_seeds_query_first_subject_only():
    # query names only "alpha"; the hit also mentions "beta", but query-first
    # must seed ONLY the query subject (beta is reached later via the graph).
    c = rc.MechanicalController()
    seeds = c.seed_entities("what does alpha run on", ["alpha depends-on beta"],
                            ["alpha", "beta", "gamma"])
    assert seeds == ["alpha"]


def test_mechanical_seeds_fall_back_to_hits_when_query_bare():
    # query names no known entity -> fall back to hit-derived matches.
    c = rc.MechanicalController()
    seeds = c.seed_entities("what does it run on?", ["alpha depends-on beta"],
                            ["alpha", "beta", "gamma"])
    assert seeds == ["alpha", "beta"]


def test_mentions_sentence_final_period_is_a_boundary():
    # "start the bench server." names "bench server"; "?" and "," already did.
    assert rc._mentions("start the bench server.", "bench server")
    assert rc._mentions("Restart k8s. Then check.", "k8s")
    assert rc._mentions("is it the bench server?", "bench server")
    # ...but a dot glued to a word on both sides is part of a name.
    assert not rc._mentions("we deploy node.js here", "node")
    assert not rc._mentions("we deploy node.js here", "js")
    assert rc._mentions("we deploy node.js here", "node.js")
    assert rc._mentions("we deploy node.js.", "node.js")
    assert not rc._mentions("pinned to v1.2 today", "v1")
    assert rc._mentions("i like c++.", "c++")    # metacharacters escaped
    assert not rc._mentions("axb here", "a.b")   # "." is not a wildcard


def test_mentions_a_dot_before_a_name_still_blocks_it():
    # Only the TRAILING dot changed: a dotfile path in a hit text does not
    # name the entity its stem happens to spell.
    assert not rc._mentions("see .env file", "env")
    assert not rc._mentions("edit .claude/settings.json", "claude")
    assert not rc._mentions("activate .venv first", "venv")


def test_mentions_folds_the_names_own_separators():
    # The same run of separators _entity_in_query folds, so memory_recall
    # seeds the entity memory_search's pin scope already treats as named.
    assert rc._mentions("payments-db host", "payments db")
    assert rc._mentions("the payments db host", "payments-db")
    assert rc._mentions("the payments_db host", "payments-db")
    assert rc._mentions("the payments / db host", "payments db")
    assert not rc._mentions("the payments database host", "payments db")
    # The TEXT's boundaries are not folded: "_" stays part of a word.
    assert not rc._mentions("see pseudolife_memory/recall.py", "pseudolife")
    # Only INTERNAL separators fold; a leading one stays literal.
    assert rc._mentions("GET /api now", "/api")
    assert not rc._mentions("GET api now", "/api")
    assert not rc._mentions("GET -api now", "/api")


def test_mentions_contraction_is_not_a_boundary_but_possessive_is():
    assert not rc._mentions("don't do it", "don")
    assert not rc._mentions("don’t do it", "don")
    assert not rc._mentions("ask o'brien", "brien")
    assert not rc._mentions("ask o’brien", "brien")
    assert rc._mentions("the bench server's config", "bench server")
    assert rc._mentions("the bench server’s config", "bench server")
    assert rc._mentions("Don's laptop", "don")
    # Only a whole-word 's' is possessive: "o'sullivan" does not name "o".
    assert not rc._mentions("ask o'sullivan", "o")


def test_mentions_hyphen_is_a_boundary():
    # Pinned as documented behavior (the docstring used to claim the
    # opposite): a hyphenated compound names each hyphen-bounded run.
    assert rc._mentions("k8s-prod cluster", "k8s")
    assert rc._mentions("k8s-prod cluster", "k8s-prod")


def _nfd(s):
    import unicodedata
    return unicodedata.normalize("NFD", s)


def test_mentions_treats_combining_marks_as_part_of_a_word():
    """A combining mark (a decomposed accent, a Devanagari vowel sign or
    virama) is not ``\\w`` to Python's ``re``, but it belongs to the letter
    before it: a name must not end or start next to one."""
    assert not rc._mentions(_nfd("the café server"), "cafe")
    assert not rc._mentions(_nfd("josé said"), "jose")
    assert not rc._mentions("हिंदी text", "हि")       # sign after the name
    assert not rc._mentions("रामायण कब", "राम")       # vowel sign after
    assert not rc._mentions("सम्मान", "मान")          # virama before
    # A mark that is the name's own last character is still the name.
    assert rc._mentions("हि text", "हि")
    assert rc._mentions("राम कब?", "राम")
    assert rc._mentions(_nfd("the café server"), _nfd("café"))
    assert rc._mentions(_nfd("meet at the café."), _nfd("café"))


def test_mentions_nfc_control_keeps_matching():
    """Precomposed letters were already word characters; nothing moves."""
    assert rc._mentions("the café server", "café")
    assert rc._mentions("meet at the café.", "café")
    assert rc._mentions("the café's menu", "café")
    assert not rc._mentions("the café server", "caf")
    assert not rc._mentions("the café server", "cafe")


@pytest.mark.parametrize("text,name", [
    ("the café server", "cafe"),     # mark right after the name
    ("josé said", "jose"),
    ("ask é'brien", "brien"),        # mark before a glued apostrophe
    ("ask don'ṡ note", "don"),       # 's' + dot above is not possessive 's
    ("the café server", "the"),      # far from any mark: unchanged
    ("see the josé file", "file"),
])
def test_mentions_same_verdict_for_nfd_and_nfc_text(text, name):
    """An ASCII name is the same under NFD, so decomposing the text around
    it must not change whether the text names it."""
    import unicodedata
    nfc = unicodedata.normalize("NFC", text)
    assert rc._mentions(_nfd(text), name) == rc._mentions(nfc, name)


def test_mentions_mark_after_a_dot_or_apostrophe_blocks_like_a_letter():
    assert not rc._mentions("deploy node.\u0301x", "node")
    assert rc._mentions("deploy node. next", "node")
    # A mark is not a possessive "s", so it glues the apostrophe.
    assert not rc._mentions("ask don'\u0301 now", "don")


def test_mentions_keeps_looking_past_a_mark_bounded_candidate():
    assert rc._mentions(_nfd("josé met jose"), "jose")
    assert rc._mentions("सम्मान and मान", "मान")
    # The next clean match can overlap the rejected one.
    assert rc._mentions("\u0301a a a", "a a")


@pytest.mark.parametrize("entity,query", [
    ("cafe", _nfd("the café server")),
    ("jose", _nfd("josé said")),
    ("हि", "हिंदी text"),
    ("राम", "रामायण कब"),
    ("मान", "सम्मान"),
    ("हि", "हि text"),
    ("राम", "राम कब?"),
])
def test_mentions_agrees_with_pin_scope_test_on_combining_marks(entity, query):
    """recall._mentions and service._entity_in_query share one boundary
    rule; on mark-bounded names they must give the same answer."""
    from pseudolife_memory.service import _entity_in_query
    assert rc._mentions(query, entity) == _entity_in_query(entity, query)


def test_mechanical_seeds_query_ending_in_a_period():
    c = rc.MechanicalController()
    assert c.seed_entities("start the bench server.", ["unrelated hit"],
                           ["bench server", "unrelated"]) == ["bench server"]


def test_run_recall_reaches_two_hop_terminal():
    svc = _two_hop()
    st = rc.run_recall(svc.search, svc.graph, ["alpha", "beta", "gamma"],
                       "what does alpha run on", rc.MechanicalController())
    assert "gamma" in st.entities
    assert any(e["dst"] == "gamma" for e in st.edges)
    assert st.low_confidence is False


def test_run_recall_low_confidence_when_no_seed():
    svc = _two_hop()
    st = rc.run_recall(svc.search, svc.graph, ["alpha", "beta", "gamma"],
                       "totally unrelated question", rc.MechanicalController())
    assert st.low_confidence is True
    assert st.seeds == []


def test_run_recall_respects_hops_cap():
    svc = _two_hop()
    st = rc.run_recall(svc.search, svc.graph, ["alpha", "beta", "gamma"],
                       "what does alpha run on", rc.MechanicalController(), hops=1)
    assert st.iterations <= 1


def test_run_recall_respects_max_entities():
    svc = _two_hop()
    st = rc.run_recall(svc.search, svc.graph, ["alpha", "beta", "gamma"],
                       "what does alpha run on", rc.MechanicalController(),
                       max_entities=1)
    assert len(st.entities) <= 1


# ---------------------------------------------------------------------------
# Per-hop provenance (issue #186): the MCP layer's output caps need to know
# WHICH hop discovered each entity/edge, and how many texts came from the
# flat seed search vs. hop-driven re-queries, to avoid a flat prefix slice
# silently dropping deep hops or hop-discovered text (2026-08-25 review).
# ---------------------------------------------------------------------------

def test_run_recall_tags_entity_and_edge_hops():
    svc = _two_hop()
    st = rc.run_recall(svc.search, svc.graph, ["alpha", "beta", "gamma"],
                       "what does alpha run on", rc.MechanicalController())
    assert st.entity_hop["alpha"] == 0     # seed
    assert st.entity_hop["beta"] == 1      # first hop
    assert st.entity_hop["gamma"] == 2     # bridged via the second hop
    assert len(st.edge_hop) == len(st.edges)   # parallel arrays, same length
    assert st.edge_hop == [1, 2]           # alpha-beta then beta-gamma


def test_run_recall_seed_text_count_bounds_texts():
    svc = _two_hop()
    st = rc.run_recall(svc.search, svc.graph, ["alpha", "beta", "gamma"],
                       "what does alpha run on", rc.MechanicalController())
    assert 0 <= st.seed_text_count <= len(st.texts)


def test_recall_state_to_dict_carries_hop_metadata():
    svc = _two_hop()
    st = rc.run_recall(svc.search, svc.graph, ["alpha", "beta", "gamma"],
                       "what does alpha run on", rc.MechanicalController())
    d = rc.recall_state_to_dict(st, "what does alpha run on", 3)
    assert d["entity_hop"] == st.entity_hop
    assert d["edge_hop"] == st.edge_hop
    assert d["seed_text_count"] == st.seed_text_count
    # And the pre-existing shape is unchanged.
    assert d["entities"] == [{"entity": n, "facts": st.entity_facts.get(n, [])}
                             for n in st.entities]


def test_llm_controller_seeds_from_completion_filtered_to_vocab():
    calls = {}

    def fake_complete(prompt):
        calls["prompt"] = prompt
        return '["alpha", "not-in-vocab"]'

    c = rc.LLMController(fake_complete)
    seeds = c.seed_entities("which thing runs alpha",
                            ["alpha depends-on beta"], ["alpha", "beta", "gamma"])
    assert seeds == ["alpha"]            # not-in-vocab dropped
    assert "alpha" in calls["prompt"]    # vocab/query passed to the model


def test_llm_controller_next_queries_match_mechanical():
    c = rc.LLMController(lambda p: "[]")
    assert c.next_queries("q", ["beta"]) == ["q beta"]


def test_parse_name_list_tolerates_noise():
    assert rc._parse_name_list('junk ["a", "b"] trailing') == ["a", "b"]
    assert rc._parse_name_list("not json at all") == []


# ---------------------------------------------------------------------------
# PG-backed integration tests (require bench Postgres on 127.0.0.1:5433)
# ---------------------------------------------------------------------------

from tests.pg_fixtures import pg_conn, pg_url  # noqa: F401 (fixtures)


# ---------------------------------------------------------------------------
# Hub-gating tests (pure orchestration, no DB)
# ---------------------------------------------------------------------------

def _hub_svc():
    # S-B, S-H, B-T(gold); H is a degree-5 hub fanning to X1..X4.
    edges = [("S", "r", "B"), ("S", "r", "H"), ("B", "r", "T"),
             ("H", "r", "X1"), ("H", "r", "X2"), ("H", "r", "X3"), ("H", "r", "X4")]
    snippets = ["S relates to B and H"]
    return _FakeSvc(snippets, edges)


_HUB_DEGREE = {"S": 2, "B": 2, "H": 5, "T": 1,
               "X1": 1, "X2": 1, "X3": 1, "X4": 1}


def test_hub_included_but_not_expanded():
    svc = _hub_svc()
    state = rc.run_recall(
        svc.search, svc.graph, vocab=["S", "B", "H", "T", "X1", "X2", "X3", "X4"],
        query="about S", controller=rc.MechanicalController(),
        hops=3, degree_fn=_HUB_DEGREE.get, hub_threshold=4, expand_budget=None)
    ents = set(state.entities)
    assert "H" in ents          # hub still surfaced as a result
    assert "T" in ents          # gold still reached via the non-hub branch
    assert "X1" not in ents     # hub NOT expanded through — no blast radius


def test_no_gating_pulls_in_hub_neighbors():
    svc = _hub_svc()
    state = rc.run_recall(
        svc.search, svc.graph, vocab=["S", "B", "H", "T", "X1", "X2", "X3", "X4"],
        query="about S", controller=rc.MechanicalController(), hops=3)  # degree_fn=None
    assert "X1" in set(state.entities)  # un-gated expansion fans out through H


def test_seed_that_is_a_hub_still_expands():
    # Seed S is itself a degree-5 hub; seed exemption must let it expand to T.
    edges = [("S", "r", "T"), ("S", "r", "A"), ("S", "r", "B"),
             ("S", "r", "C"), ("S", "r", "D")]
    svc = _FakeSvc(["S relates to things"], edges)
    deg = {"S": 5, "T": 1, "A": 1, "B": 1, "C": 1, "D": 1}
    state = rc.run_recall(
        svc.search, svc.graph, vocab=["S", "T", "A", "B", "C", "D"],
        query="about S", controller=rc.MechanicalController(),
        hops=2, degree_fn=deg.get, hub_threshold=3)
    assert "T" in set(state.entities)


def test_select_frontier_orders_and_budgets():
    frontier = ["c", "a", "b"]               # none are seeds
    deg = {"a": 5, "b": 1, "c": 3}
    out = rc._select_frontier(frontier, set(), deg.get, hub_threshold=100,
                              expand_budget=2)
    assert out == ["b", "c"]                  # ascending degree, capped at 2


def test_select_frontier_seeds_exempt_from_gate_and_budget():
    frontier = ["seed", "x", "y"]
    deg = {"seed": 99, "x": 1, "y": 1}
    out = rc._select_frontier(frontier, {"seed"}, deg.get, hub_threshold=10,
                              expand_budget=1)
    # Deterministic: seed first (exempt), then the lowest (degree, name) non-seed.
    # x and y both have degree 1, so the (degree, name) tiebreak picks "x".
    assert out == ["seed", "x"]


def test_select_frontier_off_is_identity():
    frontier = ["c", "a", "b"]
    assert rc._select_frontier(frontier, set(), None, None, None) == ["c", "a", "b"]


# ---------------------------------------------------------------------------
# graph-insight integration tests (require bench Postgres on 127.0.0.1:5433)
# ---------------------------------------------------------------------------

def test_hub_threshold_percentile_and_floor():
    # All low-degree -> percentile lands at 1, floor wins.
    assert rc._hub_threshold([1, 1, 1, 1, 1], percentile=95.0, floor=4) == 4
    # A clear hub -> percentile (50) exceeds the floor and wins.
    assert rc._hub_threshold([1, 2, 3, 50], percentile=95.0, floor=2) == 50
    # Empty distribution -> floor.
    assert rc._hub_threshold([], percentile=95.0, floor=7) == 7


def test_recall_config_hub_defaults():
    from pseudolife_memory.utils.config import RecallConfig
    c = RecallConfig()
    assert c.hub_gate is True
    assert c.hub_percentile == 95.0
    assert c.hub_floor == 8
    assert c.expand_budget == 0


@pytest.fixture()
def config_service(pg_conn, pg_url, tmp_path):
    from pseudolife_memory.service import MemoryService

    svc = MemoryService(data_dir=tmp_path, database_url=pg_url)
    try:
        yield svc
    finally:
        if svc._storage is not None:
            svc._storage.close()


@pytest.mark.parametrize("surface", ["mcp", "rest"])
def test_recall_live_default_hops_reaches_the_graph(config_service, monkeypatch, surface):
    from pseudolife_memory import mcp_server
    from pseudolife_memory.web.config_io import write_config
    from pseudolife_memory.web.routes import ConsoleRoutes
    from tests.helpers import invoke_tool

    svc = config_service
    monkeypatch.setattr(mcp_server, "service", svc)
    monkeypatch.delenv("PSEUDOLIFE_MCP_CONFIG", raising=False)
    monkeypatch.setattr(svc.config.memory.recall, "default_hops", 3)
    for src, dst in (("walk-start", "walk-middle"), ("walk-middle", "walk-end")):
        assert not svc.graph_relate(src, "uses", dst).get("error")

    def recall(**args):
        if surface == "mcp":
            return invoke_tool("memory_recall", {"query": "what uses walk-start?", **args})
        return ConsoleRoutes(svc).dispatch("GET", "/api/recall", {"q": "what uses walk-start?", **args}, {})

    for hops in (1, 2):
        assert write_config(svc, {"memory.recall.default_hops": hops})["applied"] == ["memory.recall.default_hops"]
        out = recall()
        assert out["hops"] == hops
        assert ("walk-end" in {n["entity"] for n in out["entities"]}) == (hops == 2)
    explicit = recall(hops=1)
    assert explicit["hops"] == 1
    assert "walk-end" not in {n["entity"] for n in explicit["entities"]}
    if surface == "rest":
        for value in (None, "", "invalid"):
            assert recall(hops=value)["hops"] == 3
        assert recall(hops=0)["hops"] == 1


@pytest.mark.parametrize("surface", ["mcp", "rest"])
def test_recall_live_default_width_changes_seed_count(config_service, monkeypatch, surface):
    from pseudolife_memory import mcp_server
    from pseudolife_memory.web.config_io import write_config
    from pseudolife_memory.web.routes import ConsoleRoutes
    from tests.helpers import invoke_tool

    svc = config_service
    monkeypatch.setattr(mcp_server, "service", svc)
    monkeypatch.delenv("PSEUDOLIFE_MCP_CONFIG", raising=False)
    monkeypatch.setattr(svc.config.memory.recall, "default_top_k", 5)
    monkeypatch.setattr(svc.config.memory.search, "min_score", 0.0)
    for text in ("Cedar grows beside the river.", "The kitchen oven needs cleaning.",
                 "A satellite measures ocean temperature."):
        assert svc.store(text, source="test")["stored"]

    def recall(**args):
        if surface == "mcp":
            return invoke_tool("memory_recall", {"query": "unrelated observations", **args})
        return ConsoleRoutes(svc).dispatch("GET", "/api/recall", {"q": "unrelated observations", **args}, {})

    for width in (2, 1):
        assert write_config(svc, {"memory.recall.default_top_k": width})["applied"] == ["memory.recall.default_top_k"]
        assert len(recall()["texts"]) == width
    assert len(recall(top_k=3)["texts"]) == 3
    if surface == "rest":
        for value in (None, "", "invalid"):
            assert len(recall(top_k=value)["texts"]) == 3
        assert len(recall(top_k=0)["texts"]) == 1


# ---------------------------------------------------------------------------
# Recall output-cap tests (issue #186 — 2026-08-21 audit: a plain 3-hop
# query returned an uncapped 93.7 KB; see mcp_server._RECALL_MAX_* comment).
# These exercise the REAL service.recall() -> mcp_server.memory_recall()
# pipeline end to end (real hop tagging, real embedding search) against a
# modest fixture; tests/test_mcp_server.py's
# test_memory_recall_caps_preserve_deep_hops_and_bound_size is the fast,
# PG-free unit test that specifically reproduces the wide-hub crowd-out
# bug the 2026-08-25 review of this fix caught (a flat prefix slice
# entirely dropping hop-2 behind a hub's own 1-hop ring).
# ---------------------------------------------------------------------------

# ---------------------------------------------------------------------------
# Hub-gating integration tests (PG-backed)
# ---------------------------------------------------------------------------

# ---------------------------------------------------------------------------
# MCP tool tests: memory_digest / memory_communities (Task 7)
# ---------------------------------------------------------------------------

# ---------------------------------------------------------------------------
# Search fan-out caps (2026-09-04). A 3-hop memory_recall on a restored
# copy of the live bank issued a mean of 89.15 service.search calls (max
# 205) and took 25.25 s per call — one seed search plus one re-query per
# newly discovered entity per hop, on a star-shaped graph (5,504 entities,
# degree p50 1 / p95 5 / max 132), so one hub's ring priced the call
# (evals/results/recall-fanout-cap-20260904.json). These pin the three
# caps and the fail-soft budget; the byte-identity test below pins that a
# walk which stays under them is unchanged.
# ---------------------------------------------------------------------------

class _CountingSvc:
    """``_FakeSvc`` plus a record of every search query the walk issued."""

    def __init__(self, inner, delay: float = 0.0):
        self.inner = inner
        self.delay = delay
        self.queries: list[str] = []

    def search(self, query, top_k=5):
        self.queries.append(query)
        if self.delay:
            import time
            time.sleep(self.delay)
        return self.inner.search(query, top_k)

    def graph(self, entity, depth=1):
        return self.inner.graph(entity, depth)


def _star(n: int = 10, relation: str = "depends-on"):
    """One seed fanning out to ``n`` spokes — the live graph's shape."""
    edges = [("hub", relation, f"spoke{i:02d}") for i in range(n)]
    return _FakeSvc(["hub relates to many things"], edges)


def _star_vocab(n: int = 10) -> list[str]:
    return ["hub"] + [f"spoke{i:02d}" for i in range(n)]


def _layers(width: int = 8, depth: int = 5, relation: str = "depends-on"):
    """A graph wide at EVERY hop: ``depth`` layers of ``width`` nodes, with
    node j of layer k linked to node j of layer k+1, so each hop discovers
    exactly ``width`` new entities and each hop spends its full per-hop
    re-query allowance. ``_star`` is only wide at hop 1."""
    edges = [("hub", relation, f"L1_{j:02d}") for j in range(width)]
    for k in range(1, depth):
        edges += [(f"L{k}_{j:02d}", relation, f"L{k + 1}_{j:02d}")
                  for j in range(width)]
    return _FakeSvc(["hub relates to many things"], edges)


def _layers_vocab(width: int = 8, depth: int = 5) -> list[str]:
    return ["hub"] + [f"L{k}_{j:02d}"
                      for k in range(1, depth + 1) for j in range(width)]


def test_max_searches_per_hop_caps_requeries_but_keeps_entities():
    svc = _CountingSvc(_star(10))
    st = rc.run_recall(svc.search, svc.graph, _star_vocab(10), "about hub",
                       rc.MechanicalController(), hops=1,
                       max_searches_per_hop=3)
    # 1 seed search + at most 3 re-queries.
    assert len(svc.queries) == 4
    assert st.searches_issued == 4
    # Every spoke is still a RESULT with its facts — only the re-query is cut.
    assert len([e for e in st.entities if e.startswith("spoke")]) == 10
    assert st.entity_facts["spoke00"] == []


def test_uncapped_walk_issues_one_search_per_new_entity():
    """The behavior being bounded: without the cap, a 10-spoke hub costs
    11 searches for one hop."""
    svc = _CountingSvc(_star(10))
    st = rc.run_recall(svc.search, svc.graph, _star_vocab(10), "about hub",
                       rc.MechanicalController(), hops=1)
    assert len(svc.queries) == 11
    assert st.searches_issued == 11
    assert st.truncated is False


def test_requery_ranking_prefers_seed_mentions_then_low_degree():
    # Seed hit names spoke07 only; degrees make spoke01 the cheapest of the
    # unmentioned ones. Cap 2 must pick the mentioned one, then the lowest
    # degree — never the hub-ward spoke09.
    edges = [("hub", "depends-on", f"spoke{i:02d}") for i in (1, 7, 9)]
    inner = _FakeSvc(["hub connects to spoke07 and others"], edges)
    svc = _CountingSvc(inner)
    degrees = {"hub": 3, "spoke01": 1, "spoke07": 4, "spoke09": 20}
    st = rc.run_recall(svc.search, svc.graph,
                       ["hub", "spoke01", "spoke07", "spoke09"],
                       "about hub", rc.MechanicalController(), hops=1,
                       degree_fn=degrees.get, hub_threshold=None,
                       max_searches_per_hop=2)
    assert svc.queries[1:] == ["about hub spoke07", "about hub spoke01"]
    assert st.searches_issued == 3


def test_max_total_searches_stops_the_walk_and_flags_truncated():
    svc = _CountingSvc(_star(10))
    st = rc.run_recall(svc.search, svc.graph, _star_vocab(10), "about hub",
                       rc.MechanicalController(), hops=3,
                       max_total_searches=5)
    assert len(svc.queries) == 5          # seed + 4 re-queries, then stop
    assert st.searches_issued == 5
    assert st.truncated is True


def test_total_ceiling_counts_the_seed_search():
    svc = _CountingSvc(_star(10))
    st = rc.run_recall(svc.search, svc.graph, _star_vocab(10), "about hub",
                       rc.MechanicalController(), hops=3,
                       max_total_searches=1)
    assert len(svc.queries) == 1          # the seed search alone exhausts it
    assert st.truncated is True
    assert "hub" in st.entities           # and it still returns what it has


def test_time_budget_returns_partial_instead_of_running_on():
    svc = _CountingSvc(_star(20), delay=0.02)
    st = rc.run_recall(svc.search, svc.graph, _star_vocab(20), "about hub",
                       rc.MechanicalController(), hops=3,
                       time_budget_seconds=0.05)
    assert st.truncated is True
    assert len(svc.queries) < 21          # did not run the full fan-out
    assert st.seeds == ["hub"]            # fail-soft: returns what it has


def test_skip_part_of_expansion_keeps_facts_but_does_not_requery():
    edges = [("hub", "part-of", "container"), ("hub", "depends-on", "dep")]
    svc = _CountingSvc(_FakeSvc(["hub relates to things"], edges))
    st = rc.run_recall(svc.search, svc.graph, ["hub", "container", "dep"],
                       "about hub", rc.MechanicalController(), hops=1,
                       skip_part_of_expansion=True)
    assert svc.queries == ["about hub", "about hub dep"]
    assert "container" in st.entities     # still a result, with its facts
    assert "container" in st.entity_facts


def test_skip_part_of_expansion_off_requeries_everything():
    edges = [("hub", "part-of", "container"), ("hub", "depends-on", "dep")]
    svc = _CountingSvc(_FakeSvc(["hub relates to things"], edges))
    rc.run_recall(svc.search, svc.graph, ["hub", "container", "dep"],
                  "about hub", rc.MechanicalController(), hops=1)
    assert svc.queries == ["about hub", "about hub container", "about hub dep"]


# The pre-change response, captured verbatim from this repo at 7595ce6f
# (the commit this branch forks from) for the ``_two_hop`` fixture, whose
# walk issues 3 searches — under every default cap. Any drift in the
# capped walk's output on an uncapped-sized neighborhood shows up here as
# an inequality, not as a subtle ranking change nobody notices.
_TWO_HOP_PRE_CHANGE_RESPONSE = {
    "query": "what does alpha run on",
    "seeds": ["alpha"],
    "entities": [
        {"entity": "alpha", "facts": [{"attribute": "t", "value": "alpha"}]},
        {"entity": "beta", "facts": []},
        {"entity": "gamma", "facts": []},
    ],
    "edges": [
        {"src": "alpha", "relation": "depends-on", "dst": "beta",
         "derived": False},
        {"src": "beta", "relation": "runs-on", "dst": "gamma",
         "derived": False},
    ],
    "paths": [],
    "texts": ["alpha depends-on beta", "ZZZ runtime note gamma here"],
    "iterations": 3,
    "hops": 3,
    "low_confidence": False,
    "entity_hop": {"alpha": 0, "beta": 1, "gamma": 2},
    "edge_hop": [1, 2],
    "seed_text_count": 1,
}


def test_response_is_byte_identical_when_the_walk_stays_under_the_caps():
    from pseudolife_memory.utils.config import RecallConfig
    cfg = RecallConfig()
    svc = _CountingSvc(_two_hop())
    st = rc.run_recall(svc.search, svc.graph, ["alpha", "beta", "gamma"],
                       "what does alpha run on", rc.MechanicalController(),
                       max_searches_per_hop=cfg.max_searches_per_hop,
                       max_total_searches=cfg.max_total_searches,
                       time_budget_seconds=cfg.time_budget_seconds,
                       skip_part_of_expansion=cfg.skip_part_of_expansion)
    assert st.searches_issued < cfg.max_total_searches   # caps did not bind
    assert st.truncated is False
    out = rc.recall_state_to_dict(st, "what does alpha run on", 3)
    assert out == _TWO_HOP_PRE_CHANGE_RESPONSE
    # ... and the two new fields are served only when they mean something.
    assert "truncated" not in out and "searches_issued" not in out


def test_truncated_response_carries_the_two_new_fields():
    svc = _CountingSvc(_star(10))
    st = rc.run_recall(svc.search, svc.graph, _star_vocab(10), "about hub",
                       rc.MechanicalController(), hops=3,
                       max_total_searches=4)
    out = rc.recall_state_to_dict(st, "about hub", 3)
    assert out["truncated"] is True
    assert out["searches_issued"] == 4


def test_recall_config_fanout_cap_defaults():
    from pseudolife_memory.utils.config import RecallConfig
    c = RecallConfig()
    assert c.max_searches_per_hop == 6
    assert c.max_total_searches == 31
    assert c.time_budget_seconds == 20.0
    assert c.skip_part_of_expansion is False


def test_default_ceiling_is_a_backstop_at_the_max_advertised_hops():
    """``memory_recall`` clamps ``hops`` to 1..5, so a ceiling that calls
    itself a backstop has to sit above what the per-hop cap can spend at
    5 hops: 1 + 6 x 5 = 31. At the first-cut default of 20 a 5-hop request
    silently ran four hops and came back flagged ``truncated`` — a working
    limit dressed as a backstop (2026-09-04 review finding 1). This walks
    the widest shape the defaults allow (8 new entities per hop, every
    hop) and pins that nothing is cut."""
    from pseudolife_memory.utils.config import RecallConfig
    cfg = RecallConfig()
    svc = _CountingSvc(_layers())
    st = rc.run_recall(svc.search, svc.graph, _layers_vocab(), "about hub",
                       rc.MechanicalController(), hops=5,
                       max_searches_per_hop=cfg.max_searches_per_hop,
                       max_total_searches=cfg.max_total_searches,
                       time_budget_seconds=cfg.time_budget_seconds)
    # Every hop ran, and each spent its full per-hop allowance.
    assert st.iterations == 5
    assert st.searches_issued == 1 + cfg.max_searches_per_hop * 5
    assert st.truncated is False
    assert "L5_00" in st.entities          # the deepest layer was reached


def test_fanout_caps_are_exposed_in_the_console_config_registry():
    from pseudolife_memory.web.config_io import KNOBS
    paths = {row["path"]: row for row in KNOBS}
    for name, default in (("max_searches_per_hop", 6),
                          ("max_total_searches", 31),
                          ("time_budget_seconds", 20.0),
                          ("skip_part_of_expansion", False)):
        row = paths[f"memory.recall.{name}"]
        assert row["default"] == default
        assert row["group"] == "Recall"


# ---------------------------------------------------------------------------
# Review findings, 2026-09-04 (independent pass over this branch's diff).
# ---------------------------------------------------------------------------

class _InducedSvc(_CountingSvc):
    """Like ``_CountingSvc`` but its ``graph`` returns the INDUCED subgraph,
    the way the real ``graph_neighborhood`` does (``graph.py``'s
    ``build_subgraph`` keeps every edge whose endpoints are both inside the
    neighborhood, not just the ones incident to the root). ``_FakeSvc``
    returns only incident edges, which hid a bug in the first cut of
    ``skip_part_of_expansion``: a neighbour-to-neighbour edge made a
    containment-only arrival look like a domain one."""

    def graph(self, entity, depth=1):
        nbrs = {entity}
        for (s, _r, d) in self.inner.edges:
            if s == entity:
                nbrs.add(d)
            if d == entity:
                nbrs.add(s)
        nodes = [{"entity": entity,
                  "facts": [{"attribute": "t", "value": entity}]}]
        nodes += [{"entity": n, "facts": []}
                  for n in sorted(nbrs - {entity})]
        edges = [{"src": s, "relation": r, "dst": d, "derived": False}
                 for (s, r, d) in self.inner.edges
                 if s in nbrs and d in nbrs]
        return {"found": True, "nodes": nodes, "edges": edges, "paths": []}


def test_skip_part_of_ignores_neighbour_to_neighbour_edges():
    # container is reached from the seed ONLY by part-of, but it also sits
    # on a container->dep edge that the induced subgraph returns. Only the
    # edges incident to the node being EXPANDED say how a neighbour
    # arrived, so container must still be skipped.
    edges = [("hub", "part-of", "container"),
             ("hub", "depends-on", "dep"),
             ("container", "relates-to", "dep")]
    svc = _InducedSvc(_FakeSvc(["hub relates to things"], edges))
    st = rc.run_recall(svc.search, svc.graph, ["hub", "container", "dep"],
                       "about hub", rc.MechanicalController(), hops=1,
                       skip_part_of_expansion=True)
    assert svc.queries == ["about hub", "about hub dep"]
    assert "container" in st.entities        # still a result


def test_per_hop_cap_does_not_narrow_the_next_hop_frontier():
    """The caps bound SEARCH, not expansion: an entity that lost its
    re-query to the per-hop cap must still be expanded through, or the
    knob quietly becomes a depth limit (``frontier = newly``, not
    ``targets``)."""
    edges = [("hub", "depends-on", f"spoke{i:02d}") for i in range(6)]
    edges += [("spoke05", "runs-on", "deep")]      # only reachable via hop 2
    svc = _CountingSvc(_FakeSvc(["hub relates to many things"], edges))
    vocab = ["hub", "deep"] + [f"spoke{i:02d}" for i in range(6)]
    st = rc.run_recall(svc.search, svc.graph, vocab, "about hub",
                       rc.MechanicalController(), hops=2,
                       max_searches_per_hop=1)
    # Only spoke00 was re-queried on hop 1 (alphabetical, no seed mentions,
    # no degrees) — spoke05 still expanded, so the hop-2 terminal arrives.
    assert svc.queries[1] == "about hub spoke00"
    assert "deep" in st.entities
    assert st.entity_hop["deep"] == 2


def test_per_hop_cap_alone_does_not_flag_truncated():
    """Deliberate: a per-hop cut still returns every entity, edge and fact
    the walk found — only supporting texts thin out, and the MCP layer caps
    those at 6 anyway. ``truncated`` is reserved for the hard ceilings, so
    it stays a signal rather than firing on nearly every live call."""
    svc = _CountingSvc(_star(10))
    st = rc.run_recall(svc.search, svc.graph, _star_vocab(10), "about hub",
                       rc.MechanicalController(), hops=1,
                       max_searches_per_hop=3)
    assert st.truncated is False
    out = rc.recall_state_to_dict(st, "about hub", 1)
    assert "truncated" not in out and "searches_issued" not in out


def test_requery_order_is_untouched_when_the_cap_exactly_fits():
    """The reorder is gated on a strict ``>``: at exactly the cap the walk
    must keep discovery order, which is what makes an under-cap response
    byte-identical."""
    edges = [("hub", "depends-on", f"spoke{i:02d}") for i in (9, 1, 5)]
    svc = _CountingSvc(_FakeSvc(["hub connects to spoke09"], edges))
    degrees = {"hub": 3, "spoke01": 1, "spoke05": 2, "spoke09": 20}
    rc.run_recall(svc.search, svc.graph,
                  ["hub", "spoke01", "spoke05", "spoke09"], "about hub",
                  rc.MechanicalController(), hops=1, degree_fn=degrees.get,
                  max_searches_per_hop=3)
    # Discovery order (the graph's own sorted neighbor order), NOT the
    # seed-mention/degree ranking that would have led with spoke09.
    assert svc.queries[1:] == ["about hub spoke01", "about hub spoke05",
                               "about hub spoke09"]


def test_negative_caps_read_as_off_not_as_a_one_short_slice():
    """A hand-edited config can carry a negative (the Console's minimums
    are 0). ``targets[:-1]`` would silently drop one re-query per hop and
    a negative ceiling would stop after the seed search — both look like
    working caps."""
    svc = _CountingSvc(_star(4))
    st = rc.run_recall(svc.search, svc.graph, _star_vocab(4), "about hub",
                       rc.MechanicalController(), hops=1,
                       max_searches_per_hop=-1, max_total_searches=-5,
                       time_budget_seconds=-1.0)
    assert len(svc.queries) == 5          # seed + all four, uncapped
    assert st.truncated is False


def test_time_budget_stops_inside_the_expansion_loop(monkeypatch):
    """The budget is checked per expanded node, not only at the search
    boundaries — a hop over a wide frontier is many ``graph_fn`` calls with
    no search in between, and a walk that only checked at the search
    boundaries would run the whole hop out first.

    The clock is fake and advances only inside ``graph_fn``: with a real
    0.1 s budget a loaded CI runner spent it before the first expansion
    (test-lite-linux, 2026-10-19, ``assert 0 == 2``)."""
    import types
    now = {"t": 0.0}
    monkeypatch.setattr(rc, "time", types.SimpleNamespace(monotonic=lambda: now["t"]))
    slow = {"n": 0}
    edges = [(f"hub{i}", "depends-on", f"spoke{i}") for i in range(3)]
    inner = _FakeSvc(["three hubs"], edges)

    def slow_graph(entity, depth=1):
        slow["n"] += 1
        now["t"] += 0.06
        return inner.graph(entity, depth)

    svc = _CountingSvc(inner)
    st = rc.run_recall(svc.search, slow_graph,
                       ["hub0", "hub1", "hub2", "spoke0", "spoke1", "spoke2"],
                       "about hub0 hub1 hub2", rc.MechanicalController(),
                       hops=3, time_budget_seconds=0.1)
    assert st.seeds == ["hub0", "hub1", "hub2"]
    assert st.truncated is True
    assert slow["n"] == 2                 # cut before the third seed expanded
    assert len(svc.queries) == 1          # and never reached the re-queries
