"""Replication + variance tooling over ``longmemeval_bench`` results.

The bench reports single runs as point estimates, but three runs of the
identical sonnet-5-v1 config (byte-identical contexts, temperature 0)
scored cortex 0.808/0.731/0.782 — judge-side noise wider than most
differences being decided. This module makes replication cheap and the
statistics honest:

    spawn    copy a judged JSONL, judge fields stripped, under -rN tags
    run      answer-phase every pending replicate (needs the Qwen endpoint)
    agg      aggregate replicates -> <base>.agg.json with mean +/- std
    compare  paired permutation test between two configs (by question_id)
    copy     strip-copy one file to a new tag (regression-gate fallback)
    gate-check  compare replicate means against the committed baseline
    baseline    (re)establish evals/results/regression_gate.baseline.json

The frozen launcher supplies its answer callback. Historical statistics
and naming helpers can be used without either engine or any model.

Spec: docs/superpowers/specs/2026-07-18-eval-hygiene-sprint-design.md
"""
from __future__ import annotations

import argparse
import json
import random
import re
import statistics
import subprocess
import sys
from datetime import datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))          # evals/
import embedder_stamp  # noqa: E402 — stdlib only, keeps this module light

RESULTS_DIR = Path(__file__).resolve().parent / "results"
ARMS = ("rag", "cortex", "hybrid")
# The per-arm fields the answer phase writes. Any key ending in one of
# these suffixes is a verdict for SOME arm, which is how strip_judged
# clears comparator arms it was never told about.
_JUDGE_SUFFIXES = ("response", "correct", "context_tokens",
                   # answerability_probe.py --judge writes this per arm;
                   # a rebuilt/replicated row must not carry a stale one.
                   "answerable_judge")
_REPLICA_SUFFIX = re.compile(r"-r\d+$")
# The Python q8_0 run on 27 July 2026 (n=7) had zero spread across server
# restarts, leaving the 0.03 floor as its margin. No Rust baseline exists yet.
BASELINE_FLOOR = 0.03
DEFAULT_BASELINE = RESULTS_DIR / "regression_gate.baseline.json"


# ── naming (mirrors longmemeval_bench.out_file — duplicated because that
#    module imports ladder_sweep/torch at module level) ────────────────────
def result_file(dataset: str, extractor: str, tag: str = "",
                results_dir: Path = RESULTS_DIR) -> Path:
    suffix = f"-{tag}" if tag else ""
    return results_dir / f"longmemeval-ku-{dataset}-{extractor}{suffix}.jsonl"


def replicate_tag(base_tag: str, i: int) -> str:
    return f"{base_tag}-r{i}" if base_tag else f"r{i}"


# ── row IO (mirrors the bench's tolerant JSONL semantics) ─────────────────
def load_rows(path: Path) -> list[dict]:
    if not path.exists():
        return []
    rows = []
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.strip():
            try:
                rows.append(json.loads(line))
            except ValueError:
                continue
    return rows


def write_rows(path: Path, rows: list[dict]) -> None:
    tmp = path.with_name(path.name + ".tmp")
    with tmp.open("w", encoding="utf-8") as f:
        for r in rows:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")
    tmp.replace(path)


def is_judged(row: dict) -> bool:
    return all(f"{arm}_correct" in row for arm in ARMS)


def row_arms(row: dict) -> tuple[str, ...]:
    """Every arm this row carries a verdict for, canonical three first.

    Runs may add comparator arms (refind, nomem — 2026-09-01) or serving
    variants (hybrid_ev, ...). Reading them off the row rather than a
    fixed tuple is what keeps a five-arm run from aggregating into a
    three-arm table that reads as if the extra arms never ran.
    """
    found = {k.removesuffix("_correct") for k in row if k.endswith("_correct")}
    return ARMS + tuple(sorted(found - set(ARMS)))


def judged_arms(rows: list[dict]) -> tuple[str, ...]:
    """The arms a set of rows can be aggregated or compared on, in report
    order: the canonical three, the derived cascade, then whatever extra
    arms EVERY judged row carries (an arm present in only some rows would
    silently average over a different question set)."""
    judged = [r for r in rows if is_judged(r)]
    if not judged:
        return ARMS + (CASCADE_ARM,)
    extra = set(row_arms(judged[0])) - set(ARMS)
    for row in judged[1:]:
        extra &= set(row_arms(row))
    return ARMS + (CASCADE_ARM,) + tuple(sorted(extra))


def is_judge_field(key: str) -> bool:
    """Is this row key one arm's verdict? The single rule every stripper
    uses (here and in rebuild_contexts.py), so no stripper can be taught
    about a new arm while another is not. Verified against all 236
    committed longmemeval-*.jsonl artifacts: every key with one of these
    suffixes is a per-arm verdict, and none of the lookalikes
    (answer_in_current_fact, gold_in_question, refind_top_k) matches."""
    return any(key.endswith(f"_{s}") for s in _JUDGE_SUFFIXES)


def strip_judged(rows: list[dict]) -> list[dict]:
    """Drop every arm's verdict, not just the canonical three: a stripped
    replicate that kept a comparator arm's judged fields would ship a
    stale verdict beside freshly answered ones."""
    return [{k: v for k, v in r.items() if not is_judge_field(k)}
            for r in rows]


def discover(dataset: str, extractor: str, tag: str = "",
             results_dir: Path = RESULTS_DIR) -> dict[str, Path]:
    """Replicate tag -> path: the base file plus strict ``-r<digits>``
    variants. ``arm1`` never matches ``arm1-baseline`` or ``arm1-gate``."""
    base = result_file(dataset, extractor, tag, results_dir)
    stem = base.name.removesuffix(".jsonl")
    found: dict[str, Path] = {}
    if base.exists():
        found[tag] = base
    for p in sorted(results_dir.glob(stem + "-r*.jsonl")):
        rest = p.name.removesuffix(".jsonl")[len(stem):]
        if _REPLICA_SUFFIX.fullmatch(rest):
            found[f"{tag}{rest}" if tag else rest[1:]] = p
    return found


# ── cascade (derived commit-gated arm) ────────────────────────────────────
# Never persisted to rows: computed from the rag + cortex arms every judged
# run already carries, so old artifacts report it retroactively.
CASCADE_ARM = "cascade"


def cortex_commits(row: dict) -> bool:
    """True when the cortex arm committed to an answer (did not abstain).

    The answer prompt's abstention string is exactly "I don't know"; match
    tolerantly (case, typographic apostrophe) since models vary the surface.
    """
    resp = str(row.get("cortex_response", "")).lower().replace("’", "'")
    return "don't know" not in resp


def cascade_correct(row: dict) -> bool:
    """Commit-gated cascade: serve the cortex answer when the cortex arm
    commits, fall back to the rag answer when it abstains. The gate uses
    only the response text — correctness is never consulted for routing."""
    arm = "cortex" if cortex_commits(row) else "rag"
    return bool(row[f"{arm}_correct"])


def cascade_context_tokens(row: dict) -> int:
    """The cascade always pays the cortex context; rag only on fallback."""
    tokens = int(row["cortex_context_tokens"])
    if not cortex_commits(row):
        tokens += int(row["rag_context_tokens"])
    return tokens


# ── statistics ────────────────────────────────────────────────────────────
def arm_correct(row: dict, arm: str) -> bool:
    if arm == CASCADE_ARM:
        return cascade_correct(row)
    return bool(row[f"{arm}_correct"])


def accuracy(rows: list[dict], arm: str) -> float | None:
    judged = [r for r in rows if is_judged(r)]
    if not judged:
        return None
    return sum(arm_correct(r, arm) for r in judged) / len(judged)


def aggregate(rows_by_tag: dict[str, list[dict]]) -> dict:
    judged = {t: rows for t, rows in rows_by_tag.items()
              if rows and all(is_judged(r) for r in rows)}
    tags = sorted(judged)
    out = {
        "n_replicates": len(tags),
        "replicates": tags,
        "n_questions": len(judged[tags[0]]) if tags else 0,
        "arms": {},
    }
    # Arms come off the rows (canonical three, cascade, then any
    # comparator/variant arm every replicate carries) so a five-arm run
    # cannot aggregate into a three-arm table.
    all_rows = [r for rows in judged.values() for r in rows]
    for arm in judged_arms(all_rows):
        accs = [round(accuracy(judged[t], arm), 4) for t in tags]
        out["arms"][arm] = {
            "accuracies": accs,
            "mean": statistics.fmean(accs) if accs else None,
            "std": statistics.stdev(accs) if len(accs) >= 2
            else None,
        }
    # Which embedder built the contexts these replicates judged. Absent for
    # rows written before stamping, so a legacy agg keeps its shape.
    # Replicates are copies of one file, so its row counts come from one
    # replicate; only replicates that disagree merge across all of them.
    per_replicate = [embedder_stamp.merge_rows(judged[t]) for t in tags]
    embedder = (per_replicate[0] if per_replicate and all(
        m == per_replicate[0] for m in per_replicate)
        else embedder_stamp.merge_rows(all_rows))
    if embedder:
        out[embedder_stamp.KEY] = embedder
    return out


def question_rates(rows_by_tag: dict[str, list[dict]],
                   arm: str) -> dict[str, float]:
    judged = {t: rows for t, rows in rows_by_tag.items()
              if rows and all(is_judged(r) for r in rows)}
    per_q: dict[str, list[bool]] = {}
    qid_sets = []
    for rows in judged.values():
        qid_sets.append({r["question_id"] for r in rows})
        for r in rows:
            per_q.setdefault(r["question_id"], []).append(
                arm_correct(r, arm))
    if len({frozenset(s) for s in qid_sets}) > 1:
        raise ValueError("question sets differ between replicates")
    return {q: statistics.fmean(v) for q, v in per_q.items()}


def paired_permutation(a_rates: dict[str, float], b_rates: dict[str, float],
                       n: int = 10000, seed: int = 0) -> dict:
    if set(a_rates) != set(b_rates):
        raise ValueError("question sets differ between configs")
    diffs = [a_rates[q] - b_rates[q] for q in sorted(a_rates)]
    observed = statistics.fmean(diffs)
    rng = random.Random(seed)
    hits = 0
    for _ in range(n):
        flipped = statistics.fmean(
            d if rng.random() < 0.5 else -d for d in diffs)
        if abs(flipped) >= abs(observed) - 1e-12:
            hits += 1
    return {"delta": round(observed, 4),
            "p_value": round((hits + 1) / (n + 1), 5),
            "n_questions": len(diffs)}


# ── regression gate ───────────────────────────────────────────────────────
def make_baseline(agg: dict, commit: str,
                  floor: float = BASELINE_FLOOR) -> dict:
    arms = {}
    for arm, a in agg["arms"].items():
        margin = max(floor, 2 * (a["std"] or 0.0))
        arms[arm] = {"mean": a["mean"], "std": a["std"],
                     "margin": round(margin, 4)}
    baseline = {"established_at": datetime.now().isoformat(timespec="seconds"),
                "commit": commit, "n_replicates": agg["n_replicates"],
                "arms": arms}
    # The precision the baseline was measured at, so a later gate-check on
    # a host that resolves cpu_dtype differently can say so.
    if agg.get(embedder_stamp.KEY):
        baseline[embedder_stamp.KEY] = agg[embedder_stamp.KEY]
    return baseline


def nondeterminism_warnings(agg: dict) -> list[str]:
    """Arms whose replicates disagreed — i.e. the judge server is not
    reproducible.

    Replicates re-judge byte-identical persisted contexts, so on the
    reproducible server config (stock llama-server + q8_0 KV, see
    evals/qwen_server.ps1) every replicate scores exactly the same and this
    returns []. A non-zero spread means the run used the TurboQuant fork,
    whose fused TBQ4_0 flash-attention KV flips ~7% of verdicts on identical
    input. That does not merely add noise: it inflates every baseline margin
    (`max(0.03, 2*std)`), so the gate quietly stops detecting the regressions
    it exists to catch. Loud is the point — averaging it away is what hid it
    for the ~2 weeks before 2026-07-27.
    """
    out = []
    for arm, a in agg.get("arms", {}).items():
        std = a.get("std")
        if std:                      # None (n=1, no spread measurable) or 0.0
            out.append(
                f"{arm}: replicates disagree (std {std:.4f}, "
                f"accuracies {a.get('accuracies')}) — judge server is not "
                f"reproducible; expected the q8_0 config, not turboq")
    return out


def embedder_warnings(a: dict, b: dict, a_label: str = "a",
                      b_label: str = "b") -> list[str]:
    """Why two aggs (or an agg and a baseline) embedded at different
    precisions, if they did.

    The embedder's cpu_dtype "auto" resolves to bf16 on a CPU with native
    bf16 and fp32 elsewhere, so the same command embeds differently on
    another host. Same spirit as ``nondeterminism_warnings``: a caveat on
    the verdict, never a failure — bf16 and fp32 scored every gate arm
    identically on 2026-09-23, evidence in
    evals/results/embedder-cpu-bf16-probe-20260923.json. A side with no
    stamp predates stamping and is unknown, never a mismatch.
    """
    return embedder_stamp.precision_warnings(
        a.get(embedder_stamp.KEY), b.get(embedder_stamp.KEY),
        a_label=a_label, b_label=b_label)


def gate_verdict(agg: dict, baseline: dict) -> list[str]:
    failures = []
    for arm, b in baseline["arms"].items():
        # A baseline inherits whatever arms its establishing run carried,
        # comparator arms included. A later run without one is a config
        # mismatch, and must say so rather than raising a KeyError that
        # reads like a regression.
        current = agg["arms"].get(arm)
        if current is None:
            failures.append(
                f"{arm}: baseline arm absent from this run (available: "
                f"{', '.join(agg['arms'])}) — re-establish the baseline")
            continue
        cur = current["mean"]
        if cur is None or cur < b["mean"] - b["margin"]:
            failures.append(
                f"{arm}: mean {cur} < baseline {b['mean']} - "
                f"margin {b['margin']}")
    return failures


# ── CLI ───────────────────────────────────────────────────────────────────
def cmd_run(args, run_one=None) -> int:
    found = discover(args.dataset, args.extractor, args.tag,
                     args.results_dir)
    if not found:
        sys.exit("no result files found")
    pending = [t for t, p in found.items()
               if any(not is_judged(r) for r in load_rows(p))]
    if not pending:
        print("nothing pending — all replicates judged")
        return 0
    print(f"pending replicates: {', '.join(pending)}")
    if args.dry_run:
        return 0
    if args.results_dir != RESULTS_DIR:
        sys.exit("run only operates on the real results dir "
                 "(the bench owns file placement)")
    if run_one is None:
        sys.exit("run has no bench driver since the frozen Python evals were "
                 "deleted; use evals/regression_gate.ps1 for Rust replicates")
    for t in pending:
        run_one(args.dataset, args.extractor, t)
    return 0


def _rates_for(args, extractor: str, tag: str, arm: str) -> tuple[dict[str, float], dict]:
    found = discover(args.dataset, extractor, tag, args.results_dir)
    rows_by_tag = {t: load_rows(p) for t, p in found.items()}
    judged = {t: rows for t, rows in rows_by_tag.items()
              if rows and all(is_judged(r) for r in rows)}
    if len(judged) < 2:
        sys.exit(f"{extractor}/{tag or '(untagged)'}: need >=2 judged "
                 f"replicates, have {len(judged)} — run spawn/run first")
    return question_rates(judged, arm), aggregate(judged)


def cmd_compare(args) -> int:
    b_extractor = args.b_extractor or args.extractor
    try:
        a_rates, a_agg = _rates_for(args, args.extractor, args.tag, args.arm)
        b_rates, b_agg = _rates_for(args, b_extractor, args.b_tag, args.arm)
        result = paired_permutation(a_rates, b_rates,
                                    n=args.permutations, seed=args.seed)
    except ValueError as e:
        sys.exit(f"compare: {e}")
    except KeyError:
        # --arm takes any judged arm (comparator arms included), so an
        # unknown one is caught here rather than by argparse. Name what IS
        # available: the alternative is a bare KeyError traceback.
        rows = load_rows(result_file(args.dataset, args.extractor, args.tag,
                                     args.results_dir))
        sys.exit(f"compare: no judged '{args.arm}' arm in these results "
                 f"(available: {', '.join(judged_arms(rows))})")
    result_a = f"{args.extractor}/{args.tag or '(untagged)'}"
    result_b = f"{b_extractor}/{args.b_tag or '(untagged)'}"
    result.update({
        "arm": args.arm,
        "a": result_a,
        "b": result_b,
        "a_mean": a_agg["arms"][args.arm]["mean"],
        "a_std": a_agg["arms"][args.arm]["std"],
        "b_mean": b_agg["arms"][args.arm]["mean"],
        "b_std": b_agg["arms"][args.arm]["std"],
        # The draw is what makes a permutation p-value reproducible; a
        # persisted artifact that omits it cannot be re-derived later.
        "permutations": args.permutations,
        "seed": args.seed,
        "a_embedder": a_agg.get(embedder_stamp.KEY, embedder_stamp.UNKNOWN),
        "b_embedder": b_agg.get(embedder_stamp.KEY, embedder_stamp.UNKNOWN),
        "embedder_warnings": embedder_warnings(a_agg, b_agg,
                                               a_label=result_a,
                                               b_label=result_b),
    })
    # stderr: stdout stays the one JSON document scripts and tests parse.
    for w in result["embedder_warnings"]:
        print(f"WARNING {w}", file=sys.stderr)
    if args.out:
        args.out.write_text(json.dumps(result, indent=2), encoding="utf-8")
    print(json.dumps(result))
    return 0


def cmd_gate_check(args) -> int:
    if not args.baseline.exists():
        print(f"no baseline at {args.baseline}\n"
              "the frozen Python gate that established it was deleted; the Rust\n"
              "gate is evals\\regression_gate.ps1 -Establish, whose baseline is\n"
              "evals/results/rust-quality/regression_gate.baseline.json")
        sys.exit(2)
    try:
        baseline = json.loads(args.baseline.read_text(encoding="utf-8"))
        baseline["arms"]
    except (ValueError, KeyError):
        print(f"invalid baseline file: {args.baseline}\n"
              "the frozen Python gate that established it was deleted; the Rust\n"
              "gate is evals\\regression_gate.ps1 -Establish, whose baseline is\n"
              "evals/results/rust-quality/regression_gate.baseline.json")
        sys.exit(2)
    found = discover(args.dataset, args.extractor, args.tag,
                     args.results_dir)
    agg = aggregate({t: load_rows(p) for t, p in found.items()})
    for w in nondeterminism_warnings(agg):
        print(f"WARNING {w}")
    print(embedder_stamp.summary_line(
        ("run", agg.get(embedder_stamp.KEY)),
        ("baseline", baseline.get(embedder_stamp.KEY))))
    for w in embedder_warnings(agg, baseline, a_label="run",
                               b_label="baseline"):
        print(f"WARNING {w}")
    failures = gate_verdict(agg, baseline)
    if failures:
        print("REGRESSION GATE: FAIL")
        for f in failures:
            print(f"  {f}")
        sys.exit(1)
    print(f"REGRESSION GATE: PASS ({agg['n_replicates']} replicates vs "
          f"baseline {baseline['commit']})")
    return 0


def cmd_baseline(args) -> int:
    found = discover(args.dataset, args.extractor, args.tag,
                     args.results_dir)
    agg = aggregate({t: load_rows(p) for t, p in found.items()})
    if agg["n_replicates"] < 1:
        sys.exit("no judged replicates to establish a baseline from")
    # A baseline measured on a nondeterministic server bakes that server's
    # spread into every future margin, so warn at the point the number is
    # frozen — not only when a later run is compared against it.
    for w in nondeterminism_warnings(agg):
        print(f"WARNING {w}")
    # A baseline whose own rows mix precisions freezes that mix into every
    # later comparison.
    for w in embedder_warnings(agg, {}, a_label="baseline run"):
        print(f"WARNING {w}")
    try:
        commit = subprocess.run(
            ["git", "rev-parse", "--short", "HEAD"], capture_output=True,
            text=True, check=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        commit = "unknown"
    baseline = make_baseline(agg, commit, floor=args.floor)
    args.out.write_text(json.dumps(baseline, indent=2), encoding="utf-8")
    print(f"baseline established at {args.out} (commit {commit}, "
          f"{agg['n_replicates']} replicates)")
    return 0


def _agg_path(base: Path) -> Path:
    # removesuffix, not with_suffix: extractor names contain dots.
    return base.with_name(base.name.removesuffix(".jsonl") + ".agg.json")


def _load_judged_source(args) -> list[dict]:
    src = result_file(args.dataset, args.extractor, args.tag,
                      args.results_dir)
    rows = load_rows(src)
    if not rows:
        sys.exit(f"source not found or empty: {src}")
    if not all(is_judged(r) for r in rows):
        sys.exit(f"source not fully judged: {src}")
    needed = ("contexts", "question_date")
    if any(k not in r for r in rows for k in needed):
        sys.exit(f"source predates context persistence (missing "
                 f"{'/'.join(needed)}) — cannot replicate: {src}")
    return rows


def cmd_spawn(args) -> int:
    rows = _load_judged_source(args)
    stripped = strip_judged(rows)
    for i in range(2, args.n + 2):
        dst = result_file(args.dataset, args.extractor,
                          replicate_tag(args.tag, i), args.results_dir)
        if dst.exists():
            print(f"exists, kept: {dst.name}")
            continue
        write_rows(dst, stripped)
        print(f"spawned: {dst.name}")
    return 0


def cmd_copy(args) -> int:
    rows = _load_judged_source(args)
    dst = result_file(args.dataset, args.extractor, args.to_tag,
                      args.results_dir)
    if dst.exists():
        sys.exit(f"refusing to overwrite: {dst}")
    write_rows(dst, strip_judged(rows))
    print(f"copied (stripped): {dst.name}")
    return 0


def cmd_agg(args) -> int:
    found = discover(args.dataset, args.extractor, args.tag,
                     args.results_dir)
    if not found:
        sys.exit("no result files found")
    agg = aggregate({t: load_rows(p) for t, p in found.items()})
    if agg["n_replicates"] == 0:
        sys.exit("no fully-judged replicates yet — run the answer phase "
                 "first (replicate.py run)")
    agg["source_files"] = [p.name for p in found.values()]
    base = result_file(args.dataset, args.extractor, args.tag,
                       args.results_dir)
    _agg_path(base).write_text(json.dumps(agg, indent=2), encoding="utf-8")
    label = f"{args.extractor}{f' [{args.tag}]' if args.tag else ''}"
    print(f"\n{args.dataset} / {label} — {agg['n_replicates']} replicates, "
          f"{agg['n_questions']} questions")
    print(f"{'arm':<10}{'mean':>8}{'std':>8}  accuracies")
    for arm, a in agg["arms"].items():
        std = f"{a['std']:.4f}" if a["std"] is not None else "-"
        print(f"{arm:<10}{a['mean']:>8.4f}{std:>8}  {a['accuracies']}")
    print(embedder_stamp.summary_line(("run", agg.get(embedder_stamp.KEY))))
    for w in embedder_warnings(agg, {}, a_label="run"):
        print(f"WARNING {w}")
    print(f"wrote {_agg_path(base).name}")
    return 0


def _common(p: argparse.ArgumentParser) -> None:
    p.add_argument("--dataset", default="oracle")
    p.add_argument("--extractor", required=True)
    p.add_argument("--tag", default="")
    p.add_argument("--results-dir", type=Path, default=RESULTS_DIR)


def main(argv: list[str] | None = None, *, run_one=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("spawn", help="create stripped replicate files")
    _common(p)
    p.add_argument("-n", type=int, default=4,
                   help="replicates to create beyond the original (r2..)")
    p.set_defaults(fn=cmd_spawn)

    p = sub.add_parser("copy", help="strip-copy the base file to a new tag")
    _common(p)
    p.add_argument("--to-tag", required=True)
    p.set_defaults(fn=cmd_copy)

    p = sub.add_parser("agg", help="aggregate replicates -> .agg.json")
    _common(p)
    p.set_defaults(fn=cmd_agg)

    p = sub.add_parser("run", help="answer-phase all pending replicates")
    _common(p)
    p.add_argument("--dry-run", action="store_true")
    p.set_defaults(fn=lambda args: cmd_run(args, run_one))

    p = sub.add_parser("compare", help="paired permutation test A vs B")
    _common(p)
    p.add_argument("--b-extractor", default=None)
    p.add_argument("--b-tag", default="")
    p.add_argument("--arm", default="cortex",
                   help="arm to compare: rag / cortex / hybrid / cascade, "
                        "or any comparator arm the rows carry (refind, "
                        "nomem, hybrid_*). Validated against the results.")
    p.add_argument("--permutations", type=int, default=10000)
    p.add_argument("--seed", type=int, default=0)
    # Any comparison whose p-value gets published needs an artifact behind
    # it — stdout is not evidence (tests/test_eval_evidence.py enforces it).
    p.add_argument("--out", type=Path, default=None,
                   help="also write the result JSON here")
    p.set_defaults(fn=cmd_compare)

    p = sub.add_parser("gate-check", help="replicate means vs baseline")
    _common(p)
    p.add_argument("--baseline", type=Path, default=DEFAULT_BASELINE)
    p.set_defaults(fn=cmd_gate_check)

    p = sub.add_parser("baseline", help="(re)establish the gate baseline")
    _common(p)
    p.add_argument("--out", type=Path, default=DEFAULT_BASELINE)
    p.add_argument("--floor", type=float, default=BASELINE_FLOOR)
    p.set_defaults(fn=cmd_baseline)

    args = ap.parse_args(argv)
    return args.fn(args)


if __name__ == "__main__":
    raise SystemExit(main())
