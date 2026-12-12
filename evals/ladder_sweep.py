"""Measure Rust dream extraction against a frozen no-dream raw control."""
from __future__ import annotations

import argparse
from pathlib import Path
import re
from statistics import fmean
import sys
from time import perf_counter

if not __package__:
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from evals.ladder_corpus import (DISTRACTORS, NO_MERGE, PAIRS, SET_PROBES, TOP_K, UNANSWERABLE, approx_tokens,
                                 value_present)
from evals.ladder_pair_compare import clears_ladder
from evals.retained_artifacts import fingerprint, read_json, record
from evals.retained_daemon import (
    BenchError, add_daemon_arguments, add_endpoint_arguments, bench_config, daemon_setup,
    drain_dream, endpoint_args, report_incomplete,
)


CORPUS = [*(p["initial"] for p in PAIRS), *DISTRACTORS, *(p["update"] for p in PAIRS)]
POLICY = "rust-extractor-ladder-v1"
CONTROL_NAME = "naive-rag"


def measure(contexts):
    matched = list(zip(contexts, PAIRS, strict=True))
    return {"gold_recoverable": fmean(any(value_present(text, p["gold"]) for text in values)
                                      for values, p in matched),
            "stale_leak": fmean(any(value_present(text, p["stale"]) for text in values)
                                for values, p in matched),
            "tokens_per_query": fmean(approx_tokens("\n".join(values)) for values, _ in matched)}


def control_measurement(contexts, instrument):
    return {"rung": CONTROL_NAME, "status": "ok", "instrument": instrument, "contexts": contexts,
            "control_sha256": fingerprint(contexts), **measure(contexts)}


def check_control(control, instrument):
    contexts = control.get("contexts")
    if (control.get("instrument") != instrument or control.get("rung") != CONTROL_NAME
            or not isinstance(contexts, list) or len(contexts) != len(PAIRS)
            or any(not isinstance(values, list) or any(not isinstance(text, str) for text in values)
                   for values in contexts)
            or control.get("control_sha256") != fingerprint(contexts)):
        raise BenchError("the ladder raw control is incomplete or from different inputs")
    return measure(contexts)


def ingest(bank, turns):
    for text in turns:
        bank.store(text)


def read_contexts(bank, *, cortex):
    context = []
    elapsed = []
    key, field = ("cortex", "value") if cortex else ("entries", "text")
    for pair in PAIRS:
        start = perf_counter()
        response = bank.search(pair["question"], TOP_K)
        elapsed.append((perf_counter() - start) * 1000)
        context.append([entry[field] for entry in response.get(key, [])])
    return context, round(fmean(elapsed), 3)


def run_rung(open_bank, config, extractor):
    with open_bank(config, extractor) as bank:
        ingest(bank, CORPUS)
        started = perf_counter()
        tally = drain_dream(bank.tool, stored=len(CORPUS))
        elapsed = round(perf_counter() - started, 3)
        contexts, query_ms = read_contexts(bank, cortex=True)
    return {"status": "ok", "contexts": contexts, "consolidation": tally, "extract_seconds": elapsed,
            "query_ms": query_ms, **measure(contexts), "set_probe": set_probes(open_bank, config, extractor)}


def abstention(open_bank, extractor, options):
    rows = []
    for guard in (0.3, 0.5, 0.65, 0.75, 0.85):
        for floor in (0.0, 0.5, 0.65, 0.70, 0.75, 0.80):
            config = bench_config(**{**options, "floor": guard})
            config["memory"]["search_confidence_floor"] = floor
            with open_bank(config, extractor) as bank:
                ingest(bank, CORPUS)
                tally = drain_dream(bank.tool, stored=len(CORPUS))

                def refuses(question):
                    hit = bank.search(question, TOP_K)
                    return hit.get("low_confidence") is True and not hit.get("cortex")

                rows.append({"guard": guard, "floor": floor, "config": config, "consolidation": tally,
                             "abstain_recall_unanswerable": round(fmean(refuses(q) for _, _, q in UNANSWERABLE), 3),
                             "false_abstain_answerable": round(fmean(refuses(p["question"]) for p in PAIRS), 3)})
    return rows


def supersession(open_bank, extractor, options):
    rows = []
    extra = [pair[key] for pair in NO_MERGE for key in ("a_text", "b_text")]
    for threshold in (0.0, 0.80, 0.85, 0.90, 0.95):
        config = bench_config(**options, slot_match=threshold)
        with open_bank(config, extractor) as bank:
            ingest(bank, CORPUS + extra)
            tally = drain_dream(bank.tool, stored=len(CORPUS) + len(extra))
            contexts, _ = read_contexts(bank, cortex=True)
            false_merges = [pair[side] for pair in NO_MERGE for side in ("a", "b")
                            if not bank.tool("memory_fact_get", entity=pair[side][0],
                                             attribute=pair[side][1]).get("record")]
        rows.append({"threshold": threshold, "config": config, "missing_distinct_slots": false_merges,
                     "consolidation": tally, **measure(contexts)})
    return rows


# The probe reads the whole bank's current records, so a member written under a
# drifted slot key is still found and listed. A probe bank holds a few dozen
# records; a listing the daemon truncated would hide members, so it stops the run.
FACTS_LIMIT = 500
SET_METRICS = ("members_lost", "duplicate_members", "stale_members", "misfiled_members", "details_lost")
# What a probe scored, apart from the dream's own counters and tallies: the
# fields a repeat must reproduce. A held pass that was retried changes the
# counters (two pulls for one) without changing a single member.
PROBE_SCORES = ("name", "lost_items", "stale_items", "duplicates", "out_of_slot", "misfiled_members",
                "unmapped", "detail_retrievable", "detail_matches")


def instrument_inputs():
    """What the instrument fingerprints: the scalar corpus and, apart from it, the set probes."""
    return {"corpus_sha256": fingerprint(PAIRS + DISTRACTORS), "set_probes_sha256": fingerprint(SET_PROBES)}


def member_key(value):
    """The store's own member normalisation (`norm_value`: strip, then casefold), and nothing more."""
    return value.strip().casefold()


def norm_key(text):
    """The store's key normalisation (`norm_key`): casefolded, separator runs folded to one dash."""
    return re.sub(r"[\s._\-/]+", "-", text.strip().casefold()).strip("-")


def slot_key(entity, attribute):
    """The store's slot key: both halves through `norm_key`."""
    return norm_key(entity), norm_key(attribute)


def detail_matches(records, forms):
    """The records holding one of `forms` as a whole word (case folded) in their entity,
    attribute or value. Unlike `value_present`, a trailing period is a word boundary, so
    "Yuval Noah Harari." holds "Harari"."""
    pattern = re.compile(r"(?<!\w)(?:" + "|".join(map(re.escape, forms)) + r")(?!\w)", re.IGNORECASE)
    return [{key: record.get(key) for key in ("entity", "attribute", "value")} for record in records
            if any(pattern.search(record.get(key) or "") for key in ("entity", "attribute", "value"))]


def score_set_probe(probe, records):
    """Score one probe's bank after its dream from the current cortex records it serves.

    Only records of kind "member" are members. A member matches a gold item when its
    normalised value equals one of the item's forms; there is no fuzzy matching. Each
    item names its slot. A listed item (one whose forms hold a seeded member) is kept or
    stale only through a member in that slot. A new item is kept by a member under an
    entity the probe's slots use; one outside the item's slot is listed in `out_of_slot`
    and counted in `misfiled_members`. A match under any other entity keeps nothing.
    Every match counts toward duplicates, wherever it is filed.
    """
    entity_of = {slot["attribute"]: slot["entity"] for slot in probe["slots"]}
    entities = {norm_key(slot["entity"]) for slot in probe["slots"]}
    seeded = {member_key(value) for slot in probe["slots"] for value in slot["seed"]}
    homes = [slot_key(entity_of[item["slot"]], item["slot"]) for item in probe["items"]]
    listed = [any(member_key(form) in seeded for form in item["forms"]) for item in probe["items"]]
    owner = {member_key(form): index for index, item in enumerate(probe["items"])
             for form in item["forms"]}
    matched = [[] for _ in probe["items"]]
    kept = [[] for _ in probe["items"]]
    unmapped, out_of_slot, scalars = [], [], []
    misfiled = 0
    for record in records:
        row = {key: record[key] for key in ("entity", "attribute", "value")}
        if record.get("kind") != "member":
            scalars.append(row)
            continue
        index = owner.get(member_key(record["value"]))
        if index is None:
            unmapped.append(row)
            continue
        matched[index].append(record["value"])
        key = slot_key(record["entity"], record["attribute"])
        if key == homes[index]:
            kept[index].append(record["value"])
            continue
        out_of_slot.append({"item": probe["items"][index]["item"], **row})
        if not listed[index] and key[0] in entities:
            kept[index].append(record["value"])
            misfiled += 1
    items = list(zip(probe["items"], matched, kept, strict=True))
    lost = [item["item"] for item, _, home in items if item["expect"] == "kept" and not home]
    stale = [item["item"] for item, _, home in items if item["expect"] == "removed" and home]
    duplicates = [{"item": item["item"], "members": values} for item, values, _ in items if len(values) > 1]
    detail = probe.get("detail")
    found = None if detail is None else detail_matches(records, detail["forms"])
    return {"members_lost": len(lost), "lost_items": lost,
            "duplicate_members": len(duplicates), "duplicates": duplicates,
            "stale_members": len(stale), "stale_items": stale,
            "misfiled_members": misfiled,
            "unmapped": unmapped, "out_of_slot": out_of_slot, "scalars": scalars,
            "detail_retrievable": None if found is None else bool(found), "detail_matches": found}


def set_measure(results):
    """Totals over every probe; unmapped members are listed by probe for a person to judge."""
    return {"members_lost": sum(r["members_lost"] for r in results),
            "duplicate_members": sum(r["duplicate_members"] for r in results),
            "stale_members": sum(r["stale_members"] for r in results),
            "misfiled_members": sum(r["misfiled_members"] for r in results),
            "details_lost": sum(r["detail_retrievable"] is False for r in results),
            "unmapped": [{"probe": r["name"], **row} for r in results for row in r["unmapped"]],
            "probes": results}


def current_records(bank):
    listing = bank.get("/api/facts", limit=FACTS_LIMIT)
    if listing.get("truncated") is not False or not isinstance(listing.get("entries"), list):
        raise BenchError("the bank's fact listing was truncated or malformed; the set probe cannot "
                         "see every member")
    return listing["entries"]


def counting(tool, counters):
    """`tool`, adding every integer count of each dream result into `counters`.

    drain_dream keeps only the ladder's shared tallies; the member actions
    (member_added, member_confirmed, member_not_found, dropped_set_slot and the
    rest) are what tell a person why a probe lost a member. A held pass
    (`extractor_failed`) wrote nothing and its batch is pulled again, so it is
    not counted.
    """
    def call(name, **args):
        result = tool(name, **args)
        if name == "memory_dream" and result.get("extractor_failed") is not True:
            for key, value in result.items():
                if type(value) is int:
                    counters[key] = counters.get(key, 0) + value
        return result
    return call


def run_set_probe(bank, probe):
    for slot in probe["slots"]:
        key = {"entity": slot["entity"], "attribute": slot["attribute"]}
        for value in slot["seed"]:
            bank.tool("memory_set_add", **key, member=value)
        record = bank.tool("memory_fact_get", **key, verbose=True).get("record") or {}
        if sorted(m.get("value") for m in record.get("members", [])) != sorted(slot["seed"]):
            raise BenchError(f"the Rust bank did not admit the {probe['name']} seed members exactly")
    ingest(bank, probe["notes"])
    counters = {}
    tally = drain_dream(counting(bank.tool, counters), stored=len(probe["notes"]))
    return {"name": probe["name"], "case": probe["case"], "consolidation": tally,
            "dream_counters": counters, **score_set_probe(probe, current_records(bank))}


def report_set_probe(row):
    """A rung's probe totals for the report, with the count of unmapped members beside
    them: a lost member next to an unmapped one may be a wording the forms lack."""
    probe = row.get("set_probe") if isinstance(row.get("set_probe"), dict) else {}
    unmapped = probe.get("unmapped")
    return {**{key: probe.get(key) for key in SET_METRICS},
            "unmapped": len(unmapped) if isinstance(unmapped, list) else None}


def set_probes(open_bank, config, extractor):
    """Each probe in its own bank: seed the listed members, then dream the notes in one batch."""
    results = []
    for probe in SET_PROBES:
        with open_bank(config, extractor) as bank:
            results.append(run_set_probe(bank, probe))
    return set_measure(results)


def set_probe_scores(measured):
    """The probe's scoring fields: its totals and, per probe, `PROBE_SCORES`."""
    if not isinstance(measured, dict):
        return measured
    return {**{key: measured.get(key) for key in SET_METRICS},
            "probes": [{key: probe.get(key) for key in PROBE_SCORES} for probe in measured.get("probes", [])]}


def same_quality(cells):
    keys = ("contexts", "consolidation", "gold_recoverable", "stale_leak", "tokens_per_query")
    return all(all(first[key] == second[key] for key in keys)
               and set_probe_scores(first.get("set_probe")) == set_probe_scores(second.get("set_probe"))
               for first, second in zip(cells, cells[1:]))


def report(paths):
    rows = [read_json(path) for path in paths]
    if not rows or rows[0].get("rung") != CONTROL_NAME:
        raise BenchError("pass the raw control artifact first, then the measured rungs")
    control = rows[0]
    instrument = control.get("instrument", {})
    if instrument.get("daemon", {}).get("engine") != "rust" or instrument.get("policy") != POLICY:
        raise BenchError("the report requires a Rust ladder control")
    metrics = check_control(control, instrument)
    failures = {}
    results = []
    for row in rows[1:]:
        if (row.get("instrument") != instrument or row.get("control_sha256") != control["control_sha256"]
                or row.get("status") != "ok"):
            raise BenchError("ladder report requires completed rungs using one identical raw control")
        name = row["rung"]
        if name in failures or name == CONTROL_NAME:
            raise BenchError("record each compared rung with a distinct name")
        failures[name] = clears_ladder(row, metrics)
        cells = row.get("replicates", [row])
        results.append({"rung": name, **{key: row[key] for key in metrics}, "failed": failures[name],
                        "set_probe": report_set_probe(row),
                        "quarantined_per_cell": [cell.get("consolidation", {}).get("quarantined", 0)
                                                 for cell in cells]})
    return {"instrument": instrument, "control_sha256": control["control_sha256"],
            "control": metrics, "results": results,
            "first_viable_rung": next((item["rung"] for item in results if not item["failed"]), None)}


def build_parser():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--rung", help="naive-rag or an explicit extractor rung label")
    mode.add_argument("--abstain", metavar="RUNG", help="sweep the Rust raw confidence and cortex floors")
    mode.add_argument("--supersede", metavar="RUNG", help="sweep Rust slot-match thresholds")
    mode.add_argument("--report", type=Path, nargs="+", metavar="ARTIFACT")
    parser.add_argument("--control", type=Path, help="the pinned no-dream control for extractor runs")
    parser.add_argument("--out", type=Path, required=True, help="new output artifact")
    parser.add_argument("--replicates", type=int, default=1)
    parser.add_argument("--window", type=int, default=0)
    parser.add_argument("--system-prompt-file", help=argparse.SUPPRESS)
    parser.add_argument("--literal-gate", help=argparse.SUPPRESS)
    add_daemon_arguments(parser)
    add_endpoint_arguments(parser, "extractor")
    return parser


def main(argv=None):
    args = build_parser().parse_args(argv)
    try:
        if args.report:
            summary = report(args.report)
            record(args.out, summary)
            print(f"First viable rung: {summary['first_viable_rung'] or 'none'}")
            return 0
        name = args.rung or args.abstain or args.supersede
        if name in {"floor", "regex", "regex-floor"} or args.system_prompt_file or args.literal_gate:
            raise BenchError("use an explicit Rust extractor endpoint and the daemon's supported prompt policy; "
                             "the Python regex and local prompt or literal-gate overrides are unavailable")
        if args.replicates < 1 or args.window < 0:
            raise BenchError("provide a positive replicate count and a nonnegative facts window")
        if args.replicates > 1 and (not args.rung or args.rung == CONTROL_NAME):
            raise BenchError("replicates apply only to model rungs")
        setup = daemon_setup(args, output_is_file=True)
        control_config = bench_config(floor=0.3)
        instrument = {"policy": POLICY, "daemon": setup.provenance(), **instrument_inputs(),
                      "control_config": control_config}
        if args.rung == CONTROL_NAME:
            with setup.bank(control_config) as bank:
                ingest(bank, CORPUS)
                contexts, query_ms = read_contexts(bank, cortex=False)
            record(args.out, {**control_measurement(contexts, instrument), "query_ms": query_ms})
            return 0
        if args.control is None:
            raise BenchError("provide the frozen no-dream --control artifact")
        control = read_json(args.control)
        metrics = check_control(control, instrument)
        extractor = endpoint_args(args, "extractor")
        extractor.verify()
        operands = {"floor": 0.3, "known_facts_window": args.window}
        output = {"rung": name, "instrument": instrument, "extractor": extractor.provenance(),
                  "control_sha256": control["control_sha256"]}
        if args.abstain:
            output["abstention"] = abstention(setup.bank, extractor, operands)
        elif args.supersede:
            output["supersession"] = supersession(setup.bank, extractor, operands)
        else:
            config = bench_config(**operands)
            cells = [run_rung(setup.bank, config, extractor) for _ in range(args.replicates)]
            if not same_quality(cells):
                raise BenchError("ladder repeats disagreed on the frozen corpus")
            output.update({**cells[0], "config": config, "replicates": cells,
                           "failed_ladder_checks": clears_ladder(cells[0], metrics)})
        record(args.out, output)
    except (Exception, SystemExit) as exc:
        return report_incomplete("Rust extractor ladder", exc)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
