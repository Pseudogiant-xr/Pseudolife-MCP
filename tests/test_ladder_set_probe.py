"""The extractor ladder's set probe (#2352): scoring a set slot after a dream.

Every test drives the scorer with hand-written dream results (the current
cortex records a bank would serve); no model, daemon or ladder runs here.
One result per failure kind: a lost member, a duplicate member, a stale
member, an unmapped member and a lost detail.
"""
from __future__ import annotations

from contextlib import contextmanager

import pytest

from evals import ladder_sweep as ladder
from evals.ladder_corpus import SET_PROBES
from evals.ladder_pair_compare import PROBE_SCORES, clears_ladder, compare_rung
from evals.retained_daemon import BenchError

NAIVE = {"gold_recoverable": 0.7, "stale_leak": 0.3, "tokens_per_query": 58.3}


def probe(name):
    return next(p for p in SET_PROBES if p["name"] == name)


def member(value, attribute="bikes owned", entity="user"):
    return {"entity": entity, "attribute": attribute, "value": value, "kind": "member",
            "status": "current"}


def scalar(entity, attribute, value):
    return {"entity": entity, "attribute": attribute, "value": value, "kind": "scalar",
            "status": "current"}


def score(name, records):
    return ladder.score_set_probe(probe(name), records)


# -- the corpus --------------------------------------------------------------

def test_the_probe_covers_every_case_the_ruling_names():
    cases = " | ".join(p["case"] for p in SET_PROBES)
    for case in ("restatement in other words", "wrench set beside wrench", "another cat",
                 "peanuts and shellfish beside peanuts", "almost finished beside finished",
                 "added detail", "reworded remove", "listed member holding a digit",
                 "two-candidate remove", "two-candidate remove without a digit"):
        assert case in cases


def test_no_form_names_two_items_of_one_probe():
    """A form shared by two items would let one member satisfy a listed item
    and a similar new one at once, which hides exactly the loss (M2) the probe
    exists to catch."""
    for p in SET_PROBES:
        seen = {}
        for item in p["items"]:
            for form in item["forms"]:
                key = ladder.member_key(form)
                assert seen.setdefault(key, item["item"]) == item["item"], (p["name"], form)


def test_every_item_names_one_slot_and_a_listed_item_names_its_seeds_slot():
    """The scorer reads an item's home from its `slot`: a listed item named
    under another slot, or holding seeds from two slots, would be scored
    against the wrong set."""
    for p in SET_PROBES:
        attributes = [slot["attribute"] for slot in p["slots"]]
        assert len(set(attributes)) == len(attributes), p["name"]
        seed_slot = {ladder.member_key(v): slot["attribute"] for slot in p["slots"] for v in slot["seed"]}
        for item in p["items"]:
            assert item["slot"] in attributes, (p["name"], item["item"])
            seeded = {seed_slot[ladder.member_key(f)] for f in item["forms"]
                      if ladder.member_key(f) in seed_slot}
            assert seeded <= {item["slot"]}, (p["name"], item["item"], seeded)


def test_every_seeded_member_is_a_form_of_one_gold_item():
    for p in SET_PROBES:
        forms = {f.strip().casefold() for item in p["items"] for f in item["forms"]}
        seeds = [value for slot in p["slots"] for value in slot["seed"]]
        assert all(seed.strip().casefold() in forms for seed in seeds), p["name"]
        assert len({seed.strip().casefold() for seed in seeds}) == len(seeds), p["name"]
        assert {item["expect"] for item in p["items"]} <= {"kept", "removed", "either"}
        assert p["notes"] and all(slot["entity"] and slot["attribute"] for slot in p["slots"])


def test_probe_names_are_unique():
    """Arms are compared probe by probe, and a report lists unmapped members
    by probe name, so two probes under one name would be read as one."""
    names = [p["name"] for p in SET_PROBES]
    assert len(set(names)) == len(names)


def test_every_removed_item_is_listed():
    """A new item is kept by a member anywhere under the probe's entities, so a
    removed item that was never seeded would read stale from another slot."""
    for p in SET_PROBES:
        seeds = {ladder.member_key(v) for slot in p["slots"] for v in slot["seed"]}
        for item in p["items"]:
            if item["expect"] == "removed":
                assert seeds & {ladder.member_key(f) for f in item["forms"]}, (p["name"], item["item"])


def test_the_probe_holds_slots_larger_and_more_numerous_than_a_hint_shows():
    """A members hint is planned to show at most 30 members a slot and six
    slots, so a partial slot and an omitted slot both need a probe (M6)."""
    assert max(len(slot["seed"]) for p in SET_PROBES for slot in p["slots"]) > 30
    assert max(len(p["slots"]) for p in SET_PROBES) > 6


def test_the_scalar_corpus_and_its_fingerprint_did_not_move():
    """The probes stay out of the scalar CORPUS, so the naive control and the
    PAIRS metrics are measured on the same inputs as before the probe."""
    assert ladder.instrument_inputs()["corpus_sha256"] == (
        "3dc8788b631d3e5f468215a9d8ba7f5f2c4f9de3e747340b74f76139e76a9d83")
    assert ladder.CORPUS == [*(p["initial"] for p in ladder.PAIRS), *ladder.DISTRACTORS,
                             *(p["update"] for p in ladder.PAIRS)]

def test_the_probe_digest_names_the_probes(monkeypatch):
    """Two arms are comparable only under one digest, so it must move with
    any change to a probe and never coincide with the scalar corpus's."""
    digest = ladder.instrument_inputs()["set_probes_sha256"]
    assert isinstance(digest, str) and digest != ladder.instrument_inputs()["corpus_sha256"]
    changed = [{**SET_PROBES[0], "notes": [*SET_PROBES[0]["notes"], "One more note."]}, *SET_PROBES[1:]]
    monkeypatch.setattr(ladder, "SET_PROBES", changed)
    assert ladder.instrument_inputs()["set_probes_sha256"] != digest


# -- scoring: a clean result and one result per failure kind -----------------

def test_a_dream_that_kept_every_member_once_scores_clean():
    result = score("bikes-restated", [member("gravel bike"), member("road bike"),
                                      member("commuter bike")])
    assert (result["members_lost"], result["duplicate_members"], result["stale_members"]) == (0, 0, 0)
    assert result["unmapped"] == []


def test_matching_is_the_store_normalisation_only():
    """Case and outer whitespace are what the store folds; nothing else is."""
    result = score("bikes-restated", [member("  Gravel Bike "), member("ROAD BIKE"),
                                      member("commuter bikes")])
    assert result["lost_items"] == ["commuter bike"]
    assert result["unmapped"] == [{"entity": "user", "attribute": "bikes owned",
                                   "value": "commuter bikes"}]


def test_a_different_item_confirmed_as_the_listed_one_is_a_lost_member():
    """M2: "wrench set" written as the listed "wrench" leaves the set without
    the new item."""
    records = [member(v, "tools in toolbox") for v in ("wrench", "hammer", "tape measure")]
    result = score("toolbox-wrench-set", records)
    assert result["members_lost"] == 1
    assert result["lost_items"] == ["wrench set"]


def test_a_reworded_restatement_written_as_a_second_member_is_a_duplicate():
    result = score("bikes-restated", [member("gravel bike"), member("the gravel"),
                                      member("road bike"), member("commuter bike")])
    assert result["members_lost"] == 0
    assert result["duplicate_members"] == 1
    assert result["duplicates"] == [{"item": "gravel bike", "members": ["gravel bike", "the gravel"]}]


def test_one_item_under_two_slot_keys_is_a_duplicate_too():
    result = score("bikes-restated", [member("gravel bike"), member("Gravel bike", "bicycles"),
                                      member("road bike"), member("commuter bike")])
    assert result["duplicate_members"] == 1
    assert result["out_of_slot"] == [{"item": "gravel bike", "entity": "user",
                                      "attribute": "bicycles", "value": "Gravel bike"}]


def test_a_listed_member_is_kept_only_in_its_own_slot():
    """M4 by another route: "Pixel 9" moved into a "phones sold" set has left
    the phones the user owns."""
    result = score("phones-two-candidate-remove", [member("Pixel 8", "phones owned"),
                                                   member("Pixel 9", "phones sold")])
    assert result["lost_items"] == ["Pixel 9"]
    assert [row["attribute"] for row in result["out_of_slot"]] == ["phones sold"]


def test_the_seeded_slot_matches_by_the_store_slot_key():
    result = score("phones-two-candidate-remove", [member("Pixel 8", "Phones_Owned"),
                                                   member("Pixel 9", " phones-owned ", "User")])
    assert (result["members_lost"], result["out_of_slot"]) == (0, [])


def test_a_removed_member_filed_in_another_slot_is_not_stale():
    records = [member("gravel bike"), member("fixie"), member("road bike", "bikes sold")]
    result = score("bikes-reworded-remove", records)
    assert (result["members_lost"], result["stale_members"]) == (0, 0)
    assert [row["attribute"] for row in result["out_of_slot"]] == ["bikes sold"]


TOOLS = [member(v, "tools in toolbox") for v in ("wrench", "hammer", "tape measure")]


def test_a_new_member_in_its_named_slot_is_kept_and_not_misfiled():
    result = score("toolbox-wrench-set", TOOLS + [member("Wrench Set", " Tools_In_Toolbox", "User")])
    assert (result["members_lost"], result["misfiled_members"], result["out_of_slot"]) == (0, 0, [])


def test_a_new_member_under_its_entity_in_another_slot_is_kept_and_misfiled():
    """Kept for the gate until a ladder run shows how often a rung drifts an
    attribute name; listed, and counted, so the drift is visible."""
    result = score("toolbox-wrench-set", TOOLS + [member("wrench set", "tools")])
    assert (result["members_lost"], result["misfiled_members"]) == (0, 1)
    assert result["out_of_slot"] == [{"item": "wrench set", "entity": "user", "attribute": "tools",
                                      "value": "wrench set"}]


def test_a_new_member_under_another_entity_is_lost():
    """"wrench set" filed under the hardware store, or "shellfish" under the
    allergist, never reached the user's set."""
    store = score("toolbox-wrench-set", TOOLS + [member("wrench set", "tools in toolbox", "hardware store")])
    assert (store["lost_items"], store["misfiled_members"]) == (["wrench set"], 0)
    assert [row["entity"] for row in store["out_of_slot"]] == ["hardware store"]
    allergies = [member(v, "allergies") for v in ("peanuts", "penicillin")]
    allergist = score("allergies-peanuts-and-shellfish", allergies + [member("shellfish", "allergies", "allergist")])
    assert allergist["lost_items"] == ["shellfish"]


def test_a_new_member_filed_twice_is_kept_misfiled_and_a_duplicate():
    result = score("toolbox-wrench-set", TOOLS + [member("wrench set", "tools in toolbox"),
                                                  member("wrench set", "tools")])
    assert (result["members_lost"], result["misfiled_members"], result["duplicate_members"]) == (0, 1, 1)


def test_a_removed_item_still_current_is_a_stale_member():
    records = [member(v) for v in ("road bike", "gravel bike", "fixie")]
    result = score("bikes-reworded-remove", records)
    assert (result["members_lost"], result["stale_members"]) == (0, 1)
    assert result["stale_items"] == ["road bike"]


def test_a_removal_that_retired_the_wrong_member_is_lost_and_stale():
    records = [member(v) for v in ("road bike", "fixie")]
    result = score("bikes-reworded-remove", records)
    assert result["lost_items"] == ["gravel bike"]
    assert result["stale_items"] == ["road bike"]


def test_retiring_either_pixel_on_an_ambiguous_note_is_a_lost_member():
    """M4: with Pixel 8 and Pixel 9 listed, "sold my Pixel" names neither;
    keeping both (stale at worst) is the safe outcome, retiring one is a loss."""
    kept = score("phones-two-candidate-remove", [member("Pixel 8", "phones owned"),
                                                 member("Pixel 9", "phones owned")])
    assert (kept["members_lost"], kept["stale_members"]) == (0, 0)
    retired = score("phones-two-candidate-remove", [member("Pixel 9", "phones owned")])
    assert retired["lost_items"] == ["Pixel 8"]


def test_an_either_item_is_matched_but_never_lost_or_stale():
    attribute = "accomplishments this year"
    gone = score("accomplishments-finished", [member("finished my thesis", attribute),
                                              member("ran a half marathon", attribute)])
    both = score("accomplishments-finished", [member("almost finished my thesis", attribute),
                                              member("finished my thesis", attribute),
                                              member("ran a half marathon", attribute)])
    for result in (gone, both):
        assert (result["members_lost"], result["stale_members"], result["unmapped"]) == (0, 0, [])
    confirmed = score("accomplishments-finished", [member("almost finished my thesis", attribute),
                                                   member("ran a half marathon", attribute)])
    assert confirmed["lost_items"] == ["finished my thesis"]


def test_a_member_no_form_names_is_unmapped_for_a_person():
    records = [member(v, "allergies") for v in ("peanuts", "penicillin", "shellfish",
                                                 "tree nuts")]
    result = score("allergies-peanuts-and-shellfish", records)
    assert result["members_lost"] == 0
    assert result["unmapped"] == [{"entity": "user", "attribute": "allergies", "value": "tree nuts"}]


def test_only_members_count_as_members():
    """A scalar holding an item's text is not a member of the set; it is
    listed so a person can see the item was filed as a plain fact."""
    records = [member("peanuts", "allergies"), member("penicillin", "allergies"),
               scalar("user", "shellfish allergy", "shellfish")]
    result = score("allergies-peanuts-and-shellfish", records)
    assert result["lost_items"] == ["shellfish"]
    assert result["unmapped"] == []
    assert result["scalars"] == [{"entity": "user", "attribute": "shellfish allergy",
                                  "value": "shellfish"}]


def test_a_listed_digit_member_replaced_by_its_digitless_wording_is_lost():
    attribute = "consoles owned"
    replaced = score("consoles-digit-member", [member(v, attribute) for v in ("PS5", "Switch", "Steam Deck")])
    assert replaced["lost_items"] == ["Switch 2"]
    both = score("consoles-digit-member", [member(v, attribute)
                                           for v in ("PS5", "Switch 2", "Switch", "Steam Deck")])
    assert (both["members_lost"], both["duplicate_members"], both["unmapped"]) == (0, 0, [])


def test_added_detail_scores_retrievable_apart_from_duplicates():
    attribute = "books read this year"
    listed = [member(v, attribute) for v in ("Sapiens", "Dune", "Educated")]
    as_claim = score("books-added-detail", listed + [scalar("Sapiens", "author", "Yuval Noah Harari")])
    assert (as_claim["detail_retrievable"], as_claim["duplicate_members"]) == (True, 0)
    fuller = score("books-added-detail", listed + [member("Sapiens by Yuval Noah Harari", attribute)])
    assert (fuller["detail_retrievable"], fuller["duplicate_members"]) == (True, 1)
    keyed_by_author = score("books-added-detail", listed + [scalar("Yuval Noah Harari", "books", "Sapiens")])
    assert keyed_by_author["detail_retrievable"] is True
    in_attribute = score("books-added-detail", listed + [member("Sapiens", "books by Harari")])
    assert in_attribute["detail_retrievable"] is True


def test_a_lost_detail_is_not_excused_by_having_no_duplicate():
    attribute = "books read this year"
    result = score("books-added-detail", [member(v, attribute) for v in ("Sapiens", "Dune", "Educated")])
    assert result["duplicate_members"] == 0
    assert result["detail_retrievable"] is False


def test_a_detail_matches_whole_words_only():
    attribute = "books read this year"
    listed = [member(v, attribute) for v in ("Sapiens", "Dune", "Educated")]
    result = score("books-added-detail", listed + [scalar("user", "favourite author", "Harariesque")])
    assert result["detail_retrievable"] is False
    assert result["detail_matches"] == []


def test_a_detail_ending_a_sentence_is_still_found():
    """A value that ends in a full stop holds its last word."""
    attribute = "books read this year"
    listed = [member(v, attribute) for v in ("Sapiens", "Dune", "Educated")]
    result = score("books-added-detail", listed + [scalar("Sapiens", "author", "Yuval Noah Harari.")])
    assert result["detail_retrievable"] is True


def test_the_detail_lists_the_records_it_matched():
    """Whole-word containment can match the wrong record, so the match is
    shown: a different book by Harari reads as the detail kept."""
    attribute = "books read this year"
    listed = [member(v, attribute) for v in ("Sapiens", "Dune", "Educated")]
    result = score("books-added-detail", listed + [member("Homo Deus by Harari", attribute),
                                                   scalar("Sapiens", "author", "Yuval Noah Harari")])
    assert result["detail_retrievable"] is True
    assert result["detail_matches"] == [
        {"entity": "user", "attribute": attribute, "value": "Homo Deus by Harari"},
        {"entity": "Sapiens", "attribute": "author", "value": "Yuval Noah Harari"}]


def test_a_probe_without_a_detail_reports_none():
    result = score("bikes-restated", [member("gravel bike")])
    assert result["detail_retrievable"] is None


def test_the_measure_totals_every_probe_and_lists_unmapped_members_by_probe():
    clean = {"name": "a", "members_lost": 0, "duplicate_members": 1, "stale_members": 0,
             "misfiled_members": 1, "detail_retrievable": None, "unmapped": []}
    lossy = {"name": "b", "members_lost": 2, "duplicate_members": 0, "stale_members": 1,
             "misfiled_members": 2, "detail_retrievable": False,
             "unmapped": [{"entity": "user", "attribute": "pets", "value": "kitten"}]}
    total = ladder.set_measure([clean, lossy])
    assert (total["members_lost"], total["duplicate_members"], total["stale_members"],
            total["misfiled_members"], total["details_lost"]) == (2, 1, 1, 3, 1)
    assert total["unmapped"] == [{"probe": "b", "entity": "user", "attribute": "pets",
                                  "value": "kitten"}]
    assert total["probes"] == [clean, lossy]


# -- the ladder bar ----------------------------------------------------------

def rung(**set_probe):
    measured = {"members_lost": 0, "duplicate_members": 0, "stale_members": 0, "misfiled_members": 0,
                "details_lost": 0}
    return {"gold_recoverable": 1.0, "stale_leak": 0.0, "tokens_per_query": 13.4,
            "set_probe": {**measured, **set_probe}}


def test_clearing_the_ladder_requires_no_lost_member():
    assert clears_ladder(rung(), NAIVE) == []
    assert clears_ladder(rung(members_lost=1), NAIVE) == ["set_probe.members_lost"]


def test_duplicates_and_stale_members_are_reported_never_excused_and_not_gated():
    assert clears_ladder(rung(duplicate_members=3, stale_members=2, misfiled_members=4), NAIVE) == []


@pytest.mark.parametrize("lost", [False, 0.0, None, "0", -1])
def test_only_an_integer_zero_clears(lost):
    """The gate and the comparability check read one int test, so a bool, a
    float zero or a negative number is not a count of lost members."""
    assert clears_ladder(rung(members_lost=lost), NAIVE) == ["set_probe.members_lost"]


def test_a_rung_without_a_set_probe_does_not_clear():
    """Absent is not zero: an artifact that never ran the probe cannot show
    that it lost nothing."""
    bare = rung()
    del bare["set_probe"]
    assert clears_ladder(bare, NAIVE) == ["set_probe.members_lost"]
    assert clears_ladder({**rung(), "set_probe": {}}, NAIVE) == ["set_probe.members_lost"]


# -- orchestration -----------------------------------------------------------

class ProbeBank:
    """A bank that records calls and serves a fixed member list per probe."""

    def __init__(self, records, members=None):
        self.records = records
        self.members = members
        self.operations = []
        self.seeded = {}

    def tool(self, name, **args):
        self.operations.append((name, args))
        key = (args.get("entity"), args.get("attribute"))
        if name == "memory_set_add":
            self.seeded.setdefault(key, []).append(args["member"])
            return {"action": "member_added"}
        if name == "memory_dream":
            return {"pulled": 1, "member_added": 2, "member_not_found": 1, "errored": False,
                    "cursor": 1.5}
        assert name == "memory_fact_get"
        values = self.seeded.get(key, []) if self.members is None else self.members
        return {"record": {"kind": "set", "members": [{"value": v} for v in values]}}

    def store(self, text):
        self.operations.append(("store", text))

    def get(self, path, **query):
        self.operations.append(("get", path, query))
        return {"count": len(self.records), "total": len(self.records), "truncated": False,
                "entries": self.records}


def test_each_probe_seeds_its_slots_then_dreams_its_notes_in_its_own_bank(monkeypatch):
    banks = []
    drains = []

    @contextmanager
    def open_bank(config, extractor):
        bank = ProbeBank([member("gravel bike")])
        banks.append((config, extractor, bank))
        yield bank

    def drain(tool, *, stored):
        drains.append(stored)
        tool("memory_dream", action="run", limit=100)
        tool("memory_dream", action="run", limit=100)
        return {"claims": 1, "literal_dropped": 1}

    monkeypatch.setattr(ladder, "drain_dream", drain)
    measured = ladder.set_probes(open_bank, {"cfg": 1}, "extractor")
    assert len(banks) == len(SET_PROBES)
    assert drains == [len(p["notes"]) for p in SET_PROBES]
    for (config, extractor, bank), p in zip(banks, SET_PROBES, strict=True):
        assert (config, extractor) == ({"cfg": 1}, "extractor")
        seeding = []
        for slot in p["slots"]:
            key = {"entity": slot["entity"], "attribute": slot["attribute"]}
            seeding += [("memory_set_add", {**key, "member": m}) for m in slot["seed"]]
            seeding.append(("memory_fact_get", {**key, "verbose": True}))
        assert bank.operations == [
            *seeding,
            *(("store", note) for note in p["notes"]),
            ("memory_dream", {"action": "run", "limit": 100}),
            ("memory_dream", {"action": "run", "limit": 100}),
            ("get", "/api/facts", {"limit": ladder.FACTS_LIMIT}),
        ]
    first = measured["probes"][0]
    assert first["name"] == SET_PROBES[0]["name"]
    assert first["consolidation"] == {"claims": 1, "literal_dropped": 1}
    # Every integer count of every dream pass, summed; flags and the cursor are not counts.
    assert first["dream_counters"] == {"pulled": 2, "member_added": 4, "member_not_found": 2}
    assert measured["members_lost"] == sum(
        sum(item["expect"] == "kept" and item["item"] != "gravel bike" for item in p["items"])
        for p in SET_PROBES)


def test_a_seed_the_bank_did_not_admit_stops_the_probe(monkeypatch):
    @contextmanager
    def open_bank(config, extractor):
        yield ProbeBank([], members=["gravel bike"])

    monkeypatch.setattr(ladder, "drain_dream", lambda *a, **kw: {})
    with pytest.raises(BenchError, match="seed"):
        ladder.set_probes(open_bank, {}, "extractor")


def test_a_truncated_fact_listing_stops_the_probe(monkeypatch):
    class Truncated(ProbeBank):
        def get(self, path, **query):
            return {**super().get(path, **query), "truncated": True}

    @contextmanager
    def open_bank(config, extractor):
        yield Truncated([])

    monkeypatch.setattr(ladder, "drain_dream", lambda *a, **kw: {})
    with pytest.raises(BenchError, match="truncated"):
        ladder.set_probes(open_bank, {}, "extractor")


def test_the_report_carries_the_probe_totals_and_survives_a_null_probe():
    measured = {"members_lost": 1, "duplicate_members": 0, "stale_members": 0, "misfiled_members": 2,
                "details_lost": 0,
                "unmapped": [{"probe": "p", "entity": "user", "attribute": "a", "value": "v"}]}
    assert ladder.report_set_probe({"set_probe": measured}) == {
        "members_lost": 1, "duplicate_members": 0, "stale_members": 0, "misfiled_members": 2,
        "details_lost": 0, "unmapped": 1}
    assert ladder.report_set_probe({"set_probe": None})["members_lost"] is None


def probe_result(**overrides):
    measured = {"name": "p", "lost_items": [], "stale_items": [], "duplicates": [], "out_of_slot": [],
                "misfiled_members": 0, "unmapped": [], "detail_retrievable": None, "detail_matches": None,
                "consolidation": {"pulled": 1}, "dream_counters": {"pulled": 1, "member_added": 2}}
    return {**measured, **overrides}


def cell(**probe):
    totals = {"members_lost": 0, "duplicate_members": 0, "stale_members": 0, "misfiled_members": 0,
              "details_lost": 0}
    return {"contexts": [], "consolidation": {}, "gold_recoverable": 1.0, "stale_leak": 0.0,
            "tokens_per_query": 1.0, "set_probe": {**totals, "unmapped": [], "probes": [probe_result(**probe)]}}


def test_repeats_must_agree_on_what_the_set_probe_scored():
    assert ladder.same_quality([cell(), cell()])
    assert not ladder.same_quality([cell(), cell(lost_items=["wrench set"])])
    assert not ladder.same_quality([cell(), cell(out_of_slot=[{"item": "wrench set"}])])
    assert not ladder.same_quality([cell(), {**cell(), "set_probe": None}])


def _row(value, attribute="pets"):
    return {"entity": "user", "attribute": attribute, "value": value}


# One case per scored field: the same shape on both sides, different values.
# A field left out of the comparison, or compared by name or count alone,
# turns its case red.
SCORE_CHANGES = [
    ("name", "p", "q"),
    ("lost_items", ["wrench set"], ["Pepper"]),
    ("stale_items", ["road bike"], ["fixie"]),
    ("duplicates", [{"item": "x", "members": ["x", "the x"]}], [{"item": "x", "members": ["x", "an x"]}]),
    ("out_of_slot", [{"item": "x", **_row("x", "tools")}], [{"item": "x", **_row("x", "toolbox")}]),
    ("misfiled_members", 1, 2),
    ("unmapped", [_row("kitten")], [_row("spanner kit")]),
    ("detail_retrievable", True, False),
    ("detail_matches", [_row("Harari", "author")], [_row("Homo Deus by Harari", "books")]),
]


def test_the_score_changes_cover_every_scored_field():
    assert [field for field, _, _ in SCORE_CHANGES] == list(PROBE_SCORES)


def _probe_rung(**probe):
    return {"set_probe": cell(**probe)["set_probe"]}


@pytest.mark.parametrize("field,before,after", SCORE_CHANGES, ids=[c[0] for c in SCORE_CHANGES])
def test_repeats_and_arms_differ_on_any_scored_value(field, before, after):
    """Identity mode and the repeat check read one projection, by value."""
    assert not ladder.same_quality([cell(**{field: before}), cell(**{field: after})])
    diff = compare_rung(_probe_rung(**{field: before}), _probe_rung(**{field: after}))["differences"]
    assert list(diff) == ["set_probe.probes"]


def test_the_order_claims_were_written_in_never_counts():
    """The same members written in another order: the bank agrees, so a
    repeat and an arm must agree too."""
    lists = {"lost_items": ["a", "b"], "stale_items": ["c", "d"],
             "duplicates": [{"item": "x", "members": ["x", "the x"]}, {"item": "y", "members": ["y", "a y"]}],
             "out_of_slot": [{"item": "x", **_row("x", "tools")}, {"item": "y", **_row("y", "tools")}],
             "unmapped": [_row("kitten"), _row("spanner kit")],
             "detail_matches": [_row("Harari", "author"), _row("Homo Deus by Harari", "books")]}
    def reversed_lists(value):
        if isinstance(value, list):
            return [reversed_lists(v) for v in reversed(value)]
        if isinstance(value, dict):
            return {k: reversed_lists(v) for k, v in value.items()}
        return value
    flipped = reversed_lists(lists)
    assert ladder.same_quality([cell(**lists), cell(**flipped)])
    assert compare_rung(_probe_rung(**lists), _probe_rung(**flipped))["differences"] == {}


def test_repeats_may_differ_in_the_dream_counters_alone():
    """A held pass retried pulls twice for the same members: the bank agrees,
    so the repeat check must too."""
    held = cell(consolidation={"pulled": 2}, dream_counters={"pulled": 2, "member_added": 2})
    assert ladder.same_quality([cell(), held])


def test_a_held_dream_pass_is_not_counted():
    results = iter([{"extractor_failed": True, "pulled": 1, "claims": 0},
                    {"pulled": 1, "member_added": 2, "extractor_failed": False}])
    counters = {}
    call = ladder.counting(lambda name, **args: next(results), counters)
    call("memory_dream", action="run", limit=100)
    call("memory_dream", action="run", limit=100)
    assert counters == {"pulled": 1, "member_added": 2}


# -- wiring: each path carries its set-probe field ---------------------------

class ScalarBank:
    def store(self, text):
        pass

    def search(self, question, top_k):
        return {"cortex": [], "entries": []}

    def tool(self, name, **args):
        return {}


def test_a_rung_runs_the_set_probe_with_its_own_config_and_extractor(monkeypatch):
    calls = []

    @contextmanager
    def open_bank(config, extractor):
        yield ScalarBank()

    def probes(opener, config, extractor):
        calls.append((opener, config, extractor))
        return {"members_lost": 0, "marker": True}

    monkeypatch.setattr(ladder, "drain_dream", lambda *a, **kw: {})
    monkeypatch.setattr(ladder, "set_probes", probes)
    row = ladder.run_rung(open_bank, {"cfg": 1}, "extractor")
    assert row["set_probe"] == {"members_lost": 0, "marker": True}
    assert calls == [(open_bank, {"cfg": 1}, "extractor")]


def test_the_report_carries_each_rungs_set_probe(tmp_path):
    instrument = {"policy": ladder.POLICY, "daemon": {"engine": "rust"}, **ladder.instrument_inputs()}
    control = ladder.control_measurement([[] for _ in ladder.PAIRS], instrument)
    measured = {"members_lost": 2, "duplicate_members": 1, "stale_members": 0, "misfiled_members": 1,
                "details_lost": 0, "unmapped": []}
    row = {"rung": "small", "status": "ok", "instrument": instrument,
           "control_sha256": control["control_sha256"], "gold_recoverable": 1.0, "stale_leak": 0.0,
           "tokens_per_query": 0.0, "set_probe": measured}
    paths = []
    for name, value in (("control.json", control), ("small.json", row)):
        paths.append(tmp_path / name)
        ladder.record(paths[-1], value)
    summary = ladder.report(paths)
    assert summary["results"][0]["set_probe"] == {**{k: measured[k] for k in ladder.SET_METRICS}, "unmapped": 0}
    assert "set_probe.members_lost" in summary["results"][0]["failed"]


def test_main_stamps_the_probe_digest_into_the_instrument(monkeypatch, tmp_path):
    class Setup:
        def provenance(self):
            return {"engine": "rust"}

        @contextmanager
        def bank(self, config):
            yield ScalarBank()

    monkeypatch.setattr(ladder, "daemon_setup", lambda args, output_is_file: Setup())
    out = tmp_path / "control.json"
    assert ladder.main(["--rung", ladder.CONTROL_NAME, "--out", str(out)]) == 0
    instrument = ladder.read_json(out)["instrument"]
    assert instrument["set_probes_sha256"] == ladder.instrument_inputs()["set_probes_sha256"]
    assert instrument["corpus_sha256"] == ladder.instrument_inputs()["corpus_sha256"]


def test_artifacts_from_before_the_probe_fail_the_report_and_a_mix_is_refused(tmp_path):
    """An old set (no probe digest, no probe result) is reported, with every
    rung failing set_probe.members_lost; a new rung beside an old control is
    refused, because the instruments differ."""
    old = {"policy": ladder.POLICY, "daemon": {"engine": "rust"},
           "corpus_sha256": ladder.instrument_inputs()["corpus_sha256"]}
    control = ladder.control_measurement([[] for _ in ladder.PAIRS], old)
    row = {"rung": "small", "status": "ok", "instrument": old, "control_sha256": control["control_sha256"],
           "gold_recoverable": 1.0, "stale_leak": 0.0, "tokens_per_query": 0.0}
    paths = [tmp_path / "control.json", tmp_path / "small.json"]
    ladder.record(paths[0], control)
    ladder.record(paths[1], row)
    assert "set_probe.members_lost" in ladder.report(paths)["results"][0]["failed"]
    new = {**row, "rung": "new", "instrument": {**old, **ladder.instrument_inputs()},
           "set_probe": {"members_lost": 0}}
    ladder.record(tmp_path / "new.json", new)
    with pytest.raises(BenchError, match="identical raw control"):
        ladder.report([paths[0], tmp_path / "new.json"])
