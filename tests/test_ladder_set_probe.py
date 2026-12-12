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
from evals.ladder_pair_compare import clears_ladder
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
                 "two-candidate remove"):
        assert case in cases


def test_no_form_names_two_items_of_one_probe():
    """A form shared by two items would let one member satisfy a listed item
    and a similar new one at once, which hides exactly the loss (M2) the probe
    exists to catch."""
    for p in SET_PROBES:
        seen = {}
        for item in p["items"]:
            for form in item["forms"]:
                key = form.strip().casefold()
                assert seen.setdefault(key, item["item"]) == item["item"], (p["name"], form)


def test_every_seeded_member_is_a_form_of_one_gold_item():
    for p in SET_PROBES:
        forms = {f.strip().casefold() for item in p["items"] for f in item["forms"]}
        seeds = [value for slot in p["slots"] for value in slot["seed"]]
        assert all(seed.strip().casefold() in forms for seed in seeds), p["name"]
        assert len({seed.strip().casefold() for seed in seeds}) == len(seeds), p["name"]
        assert {item["expect"] for item in p["items"]} <= {"kept", "removed", "either"}
        assert p["notes"] and all(slot["entity"] and slot["attribute"] for slot in p["slots"])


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
    assert ladder.instrument_inputs()["set_probes_sha256"] == ladder.fingerprint(SET_PROBES)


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


def test_a_new_member_may_land_in_any_slot():
    records = [member(v, "tools in toolbox") for v in ("wrench", "hammer", "tape measure")]
    result = score("toolbox-wrench-set", records + [member("wrench set", "tools")])
    assert (result["members_lost"], result["out_of_slot"]) == (0, [])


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


def test_a_probe_without_a_detail_reports_none():
    result = score("bikes-restated", [member("gravel bike")])
    assert result["detail_retrievable"] is None


def test_the_measure_totals_every_probe_and_lists_unmapped_members_by_probe():
    clean = {"name": "a", "members_lost": 0, "duplicate_members": 1, "stale_members": 0,
             "detail_retrievable": None, "unmapped": []}
    lossy = {"name": "b", "members_lost": 2, "duplicate_members": 0, "stale_members": 1,
             "detail_retrievable": False,
             "unmapped": [{"entity": "user", "attribute": "pets", "value": "kitten"}]}
    total = ladder.set_measure([clean, lossy])
    assert (total["members_lost"], total["duplicate_members"], total["stale_members"],
            total["details_lost"]) == (2, 1, 1, 1)
    assert total["unmapped"] == [{"probe": "b", "entity": "user", "attribute": "pets",
                                  "value": "kitten"}]
    assert total["probes"] == [clean, lossy]


# -- the ladder bar ----------------------------------------------------------

def rung(**set_probe):
    measured = {"members_lost": 0, "duplicate_members": 0, "stale_members": 0, "details_lost": 0}
    return {"gold_recoverable": 1.0, "stale_leak": 0.0, "tokens_per_query": 13.4,
            "set_probe": {**measured, **set_probe}}


def test_clearing_the_ladder_requires_no_lost_member():
    assert clears_ladder(rung(), NAIVE) == []
    assert clears_ladder(rung(members_lost=1), NAIVE) == ["set_probe.members_lost"]


def test_duplicates_and_stale_members_are_reported_never_excused_and_not_gated():
    assert clears_ladder(rung(duplicate_members=3, stale_members=2), NAIVE) == []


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
    measured = {"members_lost": 1, "duplicate_members": 0, "stale_members": 0, "details_lost": 0,
                "unmapped": [{"probe": "p", "entity": "user", "attribute": "a", "value": "v"}]}
    assert ladder.report_set_probe({"set_probe": measured}) == {
        "members_lost": 1, "duplicate_members": 0, "stale_members": 0, "details_lost": 0,
        "unmapped": 1}
    assert ladder.report_set_probe({"set_probe": None})["members_lost"] is None


def test_a_rung_carries_the_set_probe_and_repeats_must_agree_on_it():
    cell = {"contexts": [], "consolidation": {}, "gold_recoverable": 1.0, "stale_leak": 0.0,
            "tokens_per_query": 1.0, "set_probe": {"members_lost": 0}}
    assert ladder.same_quality([cell, dict(cell)])
    assert not ladder.same_quality([cell, {**cell, "set_probe": {"members_lost": 1}}])
