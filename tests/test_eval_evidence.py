"""Published benchmark numbers must be backed by committed evidence.

Two audits (2026-07-17, 2026-07-21) found the same failure twice: a number
reaches the docs while the run that produced it stays in a terminal or an
untracked working-copy file. Nothing contradicts such a claim, so no guard
test and no docs-currency pass ever surfaces it — a reader simply cannot
check it, and neither can we.

This pins the load-bearing published numbers to the artifacts they came
from. Deciding whether a number is *right* needs a GPU and stays a manual
gate; deciding whether it is *backed* is pure parsing, so it runs here.

Adding a benchmark claim to the docs means adding a row below. The
`needle` is verbatim doc text: if a rewrite drops it, the guard fails
rather than quietly stopping guarding.
"""
from __future__ import annotations

import hashlib
import json
import re
import subprocess
import sys
from dataclasses import dataclass
from functools import lru_cache
from pathlib import Path
from typing import Callable

import pytest

REPO = Path(__file__).resolve().parents[1]

# The commit-gated cascade's routing gate, imported from the harness rather
# than re-implemented: the #188 abstention counts below describe the policy
# the bench actually runs, and a local copy would drift away from it
# silently. `replicate` is import-light by design (no bench, no torch).
sys.path.insert(0, str(REPO / "evals"))
from replicate import cortex_commits as _commits  # noqa: E402
from replicate import cascade_correct as _cascade_correct  # noqa: E402
RESULTS = "evals/results/"

# Artifact shorthands — every path is repo-relative so it can be checked
# against `git ls-files` directly.
CEILING = RESULTS + "longmemeval-ku-oracle-qwen-27b-ceiling-v2.agg.json"
ARM1 = RESULTS + "longmemeval-ku-oracle-e4b-ft-arm1.agg.json"
ARM1_BASE = RESULTS + "longmemeval-ku-oracle-e4b-ft-arm1-baseline.agg.json"
LME_V2 = RESULTS + "lme-v2-smoke-slice1.agg.json"
LME_V2_FULL = RESULTS + "lme-v2-smoke-slice2.summary.json"
LME_V2_FULL_COMPOSE = RESULTS + "lme-v2-smoke-slice2-compose.summary.json"
WABL_SURVIVAL = RESULTS + "longmemeval-ku-s-qwen-27b-wabl-survival.json"
NEEDLE_SURVIVAL = RESULTS + "longmemeval-ku-s-qwen-27b-needle-survival.json"
# The ceiling run's per-arm CONTEXT TOKENS live in the summary, not the agg.
CEILING_SUMMARY = (RESULTS +
                   "longmemeval-ku-oracle-qwen-27b-ceiling-v2.summary.json")
CEILING_V25 = RESULTS + "longmemeval-ku-oracle-qwen-27b-ceiling-v25.agg.json"
CEILING_V25_SUMMARY = (
    RESULTS + "longmemeval-ku-oracle-qwen-27b-ceiling-v25.summary.json")
SHOOTOUT = RESULTS + "embedder-recall-shootout-20260727.json"
E2E = RESULTS + "longmemeval-ku-oracle-qwen-27b-ceiling-e2e.agg.json"
E2E_SUMMARY = (
    RESULTS + "longmemeval-ku-oracle-qwen-27b-ceiling-e2e.summary.json")
CASC_CONF = RESULTS + "casc-q8-confirmation.json"
# The full six-type sweep (2026-08-03) — the front-door table since
# 2026-08-25 (#188). Single pass, so no .agg.json exists: the summary IS
# the artifact, and the docs say "single pass" beside it.
ALLTYPES = (RESULTS +
            "longmemeval-all-oracle-qwen-27b-alltypes-0803.summary.json")
# The same 78 questions after the 2026-08-17 bench migration to Qwen3.8.
CEILING_V38 = RESULTS + "longmemeval-ku-oracle-qwen-27b-ceiling-v38.agg.json"
# Per-question rows, for the abstention / commit-precision counts that
# explain WHY the cascade moved. Recomputed with the harness's own gate.
# (The e2e side reuses the existing `E2E_ROWS` constant defined further
# down, where the channel-union claim first needed it.)
V38_ROWS_JSONL = RESULTS + "longmemeval-ku-oracle-qwen-27b-ceiling-v38.jsonl"
# BEAM, documented in evals/README.md from 2026-08-25 (#188).
_BEAM = RESULTS + "beam-100K-qwen-27b-"
BEAM_Q38 = _BEAM + "beam100k-qwen38.summary.json"
BEAM_OPUS = _BEAM + "beam100k-qwen38.rejudge-opus5.summary.json"
BEAM_P1B16 = _BEAM + "p1-b16.summary.json"
BEAM_GRID = RESULTS + "beam-reader-volume-grid-verdict.json"
BEAM_SWEEP = RESULTS + "beam-readersweep-verdict.json"
BM25_AB = RESULTS + "bm25-ab-confirmation.json"
BM25_GATE = (RESULTS +
             "regression_gate-2026-07-30-cortex-bm25-enabled.agg.json")
V25_VERIFY = (RESULTS +
              "regression_gate-2026-07-29-v25-backbone-verify.agg.json")


def _arm1_cmp(arm: str) -> str:
    """Arm-1 vs its pre-fine-tune baseline, per arm (2026-07-29)."""
    return (f"{RESULTS}longmemeval-ku-oracle-e4b-ft-arm1-vs-baseline-"
            f"{arm}.compare.json")


def _wabl(tag: str) -> str:
    return f"{RESULTS}longmemeval-ku-s-qwen-27b-{tag}.agg.json"


def _wabl_cmp(kind: str, mode: str, arm: str) -> str:
    """kind: 'iso' (write-side isolation) | 'sys' (whole system)."""
    return (f"{RESULTS}longmemeval-ku-s-qwen-27b-wabl-"
            f"{kind}-{mode}-{arm}.compare.json")


def _abl(policy: str, mode: str) -> str:
    return (f"{RESULTS}longmemeval-ku-oracle-e4b-ft-arm1-abl-"
            f"{policy}-{mode}.agg.json")


def _abl_cmp(mode: str, arm: str) -> str:
    return (f"{RESULTS}longmemeval-ku-oracle-e4b-ft-arm1-abl-"
            f"{mode}-{arm}.compare.json")


@lru_cache(maxsize=None)
def _load_artifact(rel: str):
    """Parse one committed artifact — once per session, not once per claim.

    The claim table cites the same files over and over: 415 artifact loads
    resolve to a far smaller set of distinct files, and one 835KB rows JSONL
    was re-parsed 8 times. Measured 2026-08-28: 0.73s of loading collapses
    to 0.02s.

    Sharing one parsed object across claims is safe because every
    ``Claim.value`` accessor is a pure read — dict/list indexing, ``next``,
    ``sum``, arithmetic. None of them mutates what it is handed. Keep it
    that way when adding a claim, or this cache leaks state between them.
    """
    text = (REPO / rel).read_text(encoding="utf-8")
    if rel.endswith(".jsonl"):
        return [json.loads(line) for line in text.splitlines() if line.strip()]
    return json.loads(text)


@lru_cache(maxsize=None)
def _read_doc(rel: str) -> str:
    """Read one doc once. CHANGELOG.md was being re-read 160 times.

    CHANGELOG.md includes the pending ``changelog.d/`` fragments, so a claim
    is found both before and after the release folds them in (2026-10-09)."""
    text = (REPO / rel).read_text(encoding="utf-8")
    if rel == "CHANGELOG.md":
        text = "\n".join(
            [text] + [f.read_text(encoding="utf-8")
                      for f in sorted((REPO / "changelog.d").glob("*.md"))
                      if f.name != "README.md"])
    return text


@dataclass(frozen=True)
class Claim:
    """One published number and the artifact(s) that justify it."""

    id: str
    doc: str
    needle: str          # verbatim text in `doc` that states the number
    artifacts: tuple[str, ...]
    value: Callable[..., float]   # receives the loaded artifacts, in order
    stated: float        # the number exactly as published
    places: int          # decimals the doc rounds to
    raw_rows_sha256: str | None = None

    def actual(self) -> float:
        return self.value(*(_load_artifact(a) for a in self.artifacts))


def _mean(arm: str) -> Callable[[dict], float]:
    return lambda d: d["arms"][arm]["mean"]


def _std(arm: str) -> Callable[[dict], float]:
    return lambda d: d["arms"][arm]["std"]


def _delta(arm: str) -> Callable[[dict, dict], float]:
    """Continuum minus flat, the direction the ablation table publishes."""
    return lambda c, f: c["arms"][arm]["mean"] - f["arms"][arm]["mean"]


BENCH = "docs/guide/benchmarks.md"
READ_ME = "README.md"
CHANGELOG = "CHANGELOG.md"
EVALS = "evals/README.md"
CONFIG_GUIDE = "docs/guide/configuration.md"

# ── the local-ceiling table (README front door + guide) ───────────────────
# Re-based 2026-07-30 onto ceiling-v25 (reproducible q8_0 server). Its std
# is 0.0000 by construction — byte-identical replicates — so the docs
# publish plain accuracies plus a "std 0.0000" determinism sentence, which
# is pinned per-arm below in place of a ± column.
_CEILING_ROWS = [
    ("rag", "| naive RAG (top-6 turns) | 0.628 | 1638 |", 0.628),
    ("cortex", "| cortex facts only | 0.590 | **~182** |", 0.590),
    ("hybrid",
     "| **hybrid (facts + top-3 turns)** | **0.731** | ~1102 |", 0.731),
]

CLAIMS: list[Claim] = []

# 2026-07-30: the README's copy of this table was replaced by the
# end-to-end table (rows below) — the guide keeps the held-fixed rebuild,
# so these rows are guide-only now.
for _doc, _slug in ((BENCH, "guide"),):
    for _arm, _needle, _mean_v in _CEILING_ROWS:
        CLAIMS.append(Claim(
            id=f"ceiling-{_slug}-{_arm}-mean", doc=_doc, needle=_needle,
            artifacts=(CEILING_V25,), value=_mean(_arm), stated=_mean_v,
            places=3))
        CLAIMS.append(Claim(
            id=f"ceiling-{_slug}-{_arm}-std", doc=_doc, needle="std 0.0000",
            artifacts=(CEILING_V25,), value=_std(_arm), stated=0.0,
            places=4))

# ── the end-to-end run on the current stack + the commit-gated cascade ───
# Added 2026-07-30. Fresh qwen-27b extraction under the v25 backbone with
# BM25-on turn retrieval, reproducible q8_0 serving (3 byte-identical
# replicates). Not comparable per-arm to ceiling-v25 above, which holds
# extraction and turn selection at the 2026-07-19 configuration. The
# cascade arm is DERIVED (replicate.cascade_correct) from the judged
# rag/cortex arms — same artifacts, no fourth answered arm.
# 2026-08-25 (#188): the README's copy moved to the 500-question table and
# this one became the guide's "knowledge-update slice" section. The cascade
# cell is RETIRED — the judge migration scores it 0.846 — and per the
# retire-at-the-old-site rule it stays visible with strikethrough, so its
# row stays here, pinned to the artifact that produced it.
_E2E_ROWS = [
    ("rag", "| naive RAG (top-6 turns) | 0.859 | ~1237 |", 0.859, 1237),
    ("cortex", "| cortex facts only | 0.667 | **~259** |", 0.667, 259),
    ("hybrid", "| hybrid (facts + top-3 turns) | 0.833 | ~920 |",
     0.833, 920),
    ("cascade",
     "| **commit-gated cascade** | ~~**0.936**~~ (retired — see below) "
     "| ~702 |",
     0.936, 702),
]
for _doc, _slug in ((BENCH, "guide"),):
    for _arm, _needle, _mean_v, _tokens in _E2E_ROWS:
        CLAIMS.append(Claim(
            id=f"e2e-{_slug}-{_arm}-mean", doc=_doc, needle=_needle,
            artifacts=(E2E,), value=_mean(_arm), stated=_mean_v, places=3))
        CLAIMS.append(Claim(
            id=f"e2e-tokens-{_slug}-{_arm}", doc=_doc, needle=_needle,
            artifacts=(E2E_SUMMARY,),
            value=(lambda a: lambda d: d["arms"][a]["context_tokens"])(_arm),
            stated=_tokens, places=0))

# ── the cascade's full-haystack confirmation (pre-registered) ────────────
# The oracle table above is the friendly slice; this pins the _s-haystack
# run that makes the cascade-beats-RAG claim decision-grade. The p-value
# has its own artifact per the house rule; commit precision is pinned
# because the cascade's mechanism claim rests on it.
for _cid, _needle, _val, _stated in [
    ("casc-s-cascade-mean", "0.462 vs 0.346",
     lambda d: d["arm_means"]["cascade"], 0.462),
    ("casc-s-rag-mean", "0.462 vs 0.346",
     lambda d: d["arm_means"]["rag"], 0.346),
    ("casc-s-delta", "+0.115",
     lambda d: d["paired_permutation"]["cascade_vs_rag"]["delta"], 0.115),
    ("casc-s-p", "p = 0.011",
     lambda d: d["paired_permutation"]["cascade_vs_rag"]["p_value"], 0.011),
    ("casc-s-precision", "commit precision 0.714",
     lambda d: d["commit_precision"], 0.714),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=BENCH, needle=_needle, artifacts=(CASC_CONF,),
        value=_val, stated=_stated, places=3))

# ── the README scan-layer teaser (2026-08-14; re-based 2026-08-25) ───────
# A summary near the top of the README restates the headline numbers from
# the tables pinned elsewhere; a restatement is a claim like any other, so
# each cell is pinned here too. Re-based on 2026-08-25 (#188) from the
# 78-question knowledge-update slice to the full 500-question sweep; the
# full-haystack row left the front door entirely (it is a 2026-07-30
# measurement on the retired judge and has never been re-judged), and now
# lives under a dated currency note in the guide — pinned below.
_TEASER_ALL = "| accuracy, all six question types | 0.688 | 0.690 |"
_TEASER_TOKENS = "| context tokens per question | ~1210 | **~883** |"
_TEASER_KU = ("| knowledge-update slice (78 of the 500) "
              "| 0.859 | ~~0.936~~ (retired — see below) |")
for _cid, _needle, _val, _stated, _places in [
    ("teaser-500-rag", _TEASER_ALL,
     lambda d: d["arms"]["rag"]["accuracy"], 0.688, 3),
    ("teaser-500-cascade", _TEASER_ALL,
     lambda d: d["arms"]["cascade"]["accuracy"], 0.690, 3),
    ("teaser-500-tokens-rag", _TEASER_TOKENS,
     lambda d: d["arms"]["rag"]["context_tokens"], 1210, 0),
    ("teaser-500-tokens-cascade", _TEASER_TOKENS,
     lambda d: d["arms"]["cascade"]["context_tokens"], 883, 0),
    ("teaser-500-ku-rag", _TEASER_KU,
     lambda d: d["types"]["knowledge-update"]["arms"]["rag"], 0.859, 3),
    ("teaser-500-ku-cascade-retired", _TEASER_KU,
     lambda d: d["types"]["knowledge-update"]["cascade"], 0.936, 3),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=READ_ME, needle=_needle, artifacts=(ALLTYPES,),
        value=_val, stated=_stated, places=_places))

# ── the replicated Arm-1 vs baseline table ───────────────────────────────
for _arm, _needle, _a_mean, _b_mean in [
    ("rag", "| naive RAG (control) | 0.574 ± 0.006 | 0.585 ± 0.015 |",
     0.574, 0.585),
    ("cortex", "| cortex facts only | 0.682 ± 0.017 | 0.603 ± 0.013 |",
     0.682, 0.603),
    ("hybrid", "| hybrid | 0.762 ± 0.027 | 0.749 ± 0.015 |", 0.762, 0.749),
]:
    CLAIMS.append(Claim(
        id=f"arm1-{_arm}", doc=BENCH, needle=_needle,
        artifacts=(ARM1,), value=_mean(_arm), stated=_a_mean, places=3))
    CLAIMS.append(Claim(
        id=f"arm1-baseline-{_arm}", doc=BENCH, needle=_needle,
        artifacts=(ARM1_BASE,), value=_mean(_arm), stated=_b_mean, places=3))

# ── the ceiling table's TOKEN column ─────────────────────────────────────
# Added 2026-07-29. The accuracy column was pinned from the start; the token
# column never was, and it silently kept the numbers from a superseded run
# when the accuracies were re-pointed at ceiling-v2 on 2026-07-19. The cortex
# cell read "~60" against an artifact saying 124.1 for ten days, and the two
# percentages derived from it ("under 4%", "~60% of the context") were wrong
# in the README and on this page. A column nobody pins is a column that drifts.
# 2026-07-30: repointed at ceiling-v25 with the promotion, and pinned in
# the README too — its hybrid cell had drifted to "~1000" against an artifact
# saying 1043.3, because only the guide copy was guarded. Later that day the
# README's copy of the table was replaced by the end-to-end table (its own
# rows above), so these are guide-only again.
for _doc, _slug in ((BENCH, "guide"),):
    for _arm, _needle, _tokens in [
        ("rag", "| naive RAG (top-6 turns) | 0.628 | 1638 |", 1638),
        ("cortex", "| cortex facts only | 0.590 | **~182** |", 182),
        ("hybrid",
         "| **hybrid (facts + top-3 turns)** | **0.731** | ~1102 |", 1102),
    ]:
        CLAIMS.append(Claim(
            id=f"ceiling-tokens-{_slug}-{_arm}", doc=_doc, needle=_needle,
            artifacts=(CEILING_V25_SUMMARY,),
            value=(lambda a: lambda d: d["arms"][a]["context_tokens"])(_arm),
            stated=_tokens, places=0))

# ── the superseded v2 / TurboQuant table, retained in the guide ──────────
# House rule: retire numbers at the old site, don't delete them. The
# historical block under the promoted table keeps the v2 figures a reader
# will still meet, pinned to the same artifacts as when they were current.
for _arm, _needle, _mean_v, _std_v, _tokens in [
    ("rag", "| naive RAG (top-6 turns) | 0.567 ± 0.017 | 1638 |",
     0.567, 0.017, 1638),
    ("cortex", "| cortex facts only | 0.559 ± 0.029 | **~124** |",
     0.559, 0.029, 124),
    ("hybrid",
     "| **hybrid (facts + top-3 turns)** | **0.710 ± 0.019** | ~1043 |",
     0.710, 0.019, 1043),
]:
    CLAIMS.append(Claim(
        id=f"ceiling-hist-{_arm}-mean", doc=BENCH, needle=_needle,
        artifacts=(CEILING,), value=_mean(_arm), stated=_mean_v, places=3))
    CLAIMS.append(Claim(
        id=f"ceiling-hist-{_arm}-std", doc=BENCH, needle=_needle,
        artifacts=(CEILING,), value=_std(_arm), stated=_std_v, places=3))
    CLAIMS.append(Claim(
        id=f"ceiling-hist-tokens-{_arm}", doc=BENCH, needle=_needle,
        artifacts=(CEILING_SUMMARY,),
        value=(lambda a: lambda d: d["arms"][a]["context_tokens"])(_arm),
        stated=_tokens, places=0))

# ── the Arm-1 table's p-values ───────────────────────────────────────────
# Added 2026-07-29, with the artifacts they had always lacked. The means were
# pinned; the p-values were not, and no comparison file existed at all — a
# significance claim resting on an aggregate of means, which is precisely what
# the "a p-value needs its own artifact" rule forbids. Generating them showed
# the published values were correct to the decimal; the defect was evidentiary,
# not numerical. The `rag` row is the control arm and bounds the other two.
for _arm, _needle, _p in [
    ("rag", "| naive RAG (control) | 0.574 ± 0.006 | 0.585 ± 0.015 | 0.41 |",
     0.41),
    ("cortex",
     "| cortex facts only | 0.682 ± 0.017 | 0.603 ± 0.013 | **0.17** |", 0.17),
    ("hybrid", "| hybrid | 0.762 ± 0.027 | 0.749 ± 0.015 | 0.83 |", 0.83),
]:
    CLAIMS.append(Claim(
        id=f"arm1-pvalue-{_arm}", doc=BENCH, needle=_needle,
        artifacts=(_arm1_cmp(_arm),),
        value=lambda d: d["p_value"], stated=_p, places=2))

# ── the embedding-backbone shootout (schema v25's justification) ─────────
# Added 2026-07-29 with the section itself. This is the largest measured
# retrieval win in the 0.11.0 release and it reached the docs unpinned.
for _arm_key, _needle, _r10 in [
    ("all-MiniLM-L6-v2 (shipped)",
     "| all-MiniLM-L6-v2 (previous default) | 384 | 0.572 |", 0.572),
    ("bge-base-en-v1.5", "| bge-base-en-v1.5 | 768 | 0.742 |", 0.742),
    ("Qwen3-Embedding-0.6B (instructed)",
     "| **Qwen3-Embedding-0.6B (instructed)** | **1024** | **0.809** |",
     0.809),
]:
    CLAIMS.append(Claim(
        id=f"embed-r10-{_arm_key.split()[0]}", doc=BENCH, needle=_needle,
        artifacts=(SHOOTOUT,),
        value=(lambda k: lambda d: next(
            a["recall"]["10"] for a in d["arms"] if a["arm"] == k))(_arm_key),
        stated=_r10, places=3))

# ── the cross-stack offset measured by ceiling-v25 (2026-07-29) ──────────
# The load-bearing number here is the CONTROL arm's, because rebuild_contexts
# copies the rag context verbatim: identical input, so its movement is the
# serving stack and nothing else. Pinned because it is the number that says
# every other number on the page is stack-relative.
for _arm, _needle, _v25 in [
    ("rag", "| naive RAG (**control**) | 0.6282 | 0.5667 ± 0.0167 | **+0.0615** |",
     0.6282),
    ("cortex", "| cortex facts only | 0.5897 | 0.5590 ± 0.0295 | +0.0307 |",
     0.5897),
    ("hybrid", "| hybrid | 0.7308 | 0.7102 ± 0.0194 | +0.0206 |", 0.7308),
]:
    CLAIMS.append(Claim(
        id=f"ceiling-v25-{_arm}", doc=CHANGELOG, needle=_needle,
        artifacts=(CEILING_V25,), value=_mean(_arm), stated=_v25, places=4))
    # The published side of each row, from the run it supersedes.
    CLAIMS.append(Claim(
        id=f"ceiling-v25-{_arm}-published", doc=CHANGELOG, needle=_needle,
        artifacts=(CEILING,), value=_mean(_arm),
        stated={"rag": 0.5667, "cortex": 0.5590, "hybrid": 0.7102}[_arm],
        places=4))

# ── the v25 backbone's regression-gate verification (2026-07-29) ─────────
# The gate's own `*-gate.agg.json` namespace is gitignored and cleared at the
# start of every run, so a PASS there proves nothing to a later reader. This
# pins the promoted copy instead — the "tag the run and promote deliberately"
# half of the same rule that keeps canonical results from being overwritten.
GATE_V25 = RESULTS + "regression_gate-2026-07-29-v25-backbone-verify.agg.json"
for _arm, _needle, _gate_mean in [
    ("rag", "| naive RAG (control) | 0.6282 | 0.6282 | 0.0000 |", 0.6282),
    ("cortex", "| cortex facts only | 0.6923 | 0.7051 | −0.0128 |", 0.6923),
    ("hybrid", "| hybrid | 0.7821 | 0.7692 | +0.0129 |", 0.7821),
]:
    CLAIMS.append(Claim(
        id=f"gate-v25-{_arm}", doc=CHANGELOG, needle=_needle,
        artifacts=(GATE_V25,), value=_mean(_arm),
        stated=_gate_mean, places=4))
    # std 0.0000 is the load-bearing half of "served by the reproducible
    # config": a non-zero std here means the run drifted onto the fast build
    # and the deltas above cannot be read as real.
    CLAIMS.append(Claim(
        id=f"gate-v25-{_arm}-std", doc=CHANGELOG,
        needle="`std` is 0.0000 on all\n  three across both replicates",
        artifacts=(GATE_V25,),
        value=(lambda a: lambda d: d["arms"][a]["std"])(_arm),
        stated=0.0, places=4))

# ── the LongMemEval-V2 procedure slice ───────────────────────────────────
for _arm, _needle, _ku, _compose in [
    ("rag", "| naive RAG (control) | 0.300 [0.30–0.30] | 0.500 [0.40–0.60] |",
     0.300, 0.500),
    ("cortex", "| cortex facts only | 0.167 [0.00–0.30] | 0.233 [0.10–0.30] |",
     0.167, 0.233),
    ("hybrid",
     "| hybrid | **0.533 [0.50–0.60]** | **0.633 [0.60–0.70]** |",
     0.533, 0.633),
]:
    CLAIMS.append(Claim(
        id=f"lmev2-ku-{_arm}", doc=BENCH, needle=_needle, artifacts=(LME_V2,),
        value=_mean(f"KU.{_arm}"), stated=_ku, places=3))
    CLAIMS.append(Claim(
        id=f"lmev2-compose-{_arm}", doc=BENCH, needle=_needle,
        artifacts=(LME_V2,), value=_mean(f"compose.{_arm}"),
        stated=_compose, places=3))

# ── the band-structure ablation (deltas AND their p-values) ──────────────
# The p-values are the load-bearing part of a *significance* claim, so they
# need an artifact of their own — a mean alone cannot justify "p = 0.015".
# Each cell carries its own decimal count: the table prints most p-values
# to 2 places but the significant one to 3, and a guard that rounded them
# alike would stop distinguishing 0.015 from 0.02.
for _arm, _needle, _wall, _hist in [
    ("rag", "| naive RAG | −0.067 | 0.10 | **−0.090** | **0.015** |",
     (-0.067, 0.10, 2), (-0.090, 0.015, 3)),
    ("cortex", "| cortex facts only | +0.008 | 0.76 | −0.010 | 0.53 |",
     (0.008, 0.76, 2), (-0.010, 0.53, 2)),
    ("hybrid", "| hybrid | −0.023 | 0.24 | +0.018 | 0.47 |",
     (-0.023, 0.24, 2), (0.018, 0.47, 2)),
]:
    for _mode, (_d, _p, _p_places) in (("wall", _wall), ("hist", _hist)):
        CLAIMS.append(Claim(
            id=f"ablation-{_mode}-{_arm}-delta", doc=BENCH, needle=_needle,
            artifacts=(_abl("continuum", _mode), _abl("flat", _mode)),
            value=_delta(_arm), stated=_d, places=3))
        CLAIMS.append(Claim(
            id=f"ablation-{_mode}-{_arm}-p", doc=BENCH, needle=_needle,
            artifacts=(_abl_cmp(_mode, _arm),),
            value=lambda d: d["p_value"], stated=_p, places=_p_places))


# ── the WRITE-side band ablation (flat INGEST, not just flat ranking) ────
# Two comparisons per cell: 'iso' holds the ranking flat on both arms so
# only the surviving entry sets differ; 'sys' is the continuum as designed
# vs flat everything. The cortex arm is definitionally null here (both
# arms build the same fact block) and so is neither published nor pinned.
for _kind, _rows in (
    ("iso", [
        ("rag", "| naive RAG | −0.090 | 0.17 | −0.097 | 0.15 |",
         (-0.090, 0.17, 2), (-0.097, 0.15, 2)),
        ("hybrid",
         "| hybrid | **−0.110** | **0.018** | **−0.108** | **0.027** |",
         (-0.110, 0.018, 3), (-0.108, 0.027, 3)),
    ]),
    ("sys", [
        ("rag",
         "| naive RAG | **−0.274** | **0.0001** | **−0.251** | **0.0001** |",
         (-0.274, 0.0001, 4), (-0.251, 0.0001, 4)),
        ("hybrid",
         "| hybrid | **−0.141** | **0.0038** | **−0.123** | **0.0153** |",
         (-0.141, 0.0038, 4), (-0.123, 0.0153, 4)),
    ]),
):
    for _arm, _needle, _wall, _hist in _rows:
        for _mode, (_d, _p, _p_places) in (("wall", _wall), ("hist", _hist)):
            # Delta from the two aggregates it is a difference of; p from
            # the comparison artifact, which is the only thing that can
            # justify a significance claim.
            _a_tag = (f"abl-flat-{_mode}" if _kind == "iso"
                      else f"abl-continuum-{_mode}")
            CLAIMS.append(Claim(
                id=f"wabl-{_kind}-{_mode}-{_arm}-delta", doc=BENCH,
                needle=_needle,
                artifacts=(_wabl(_a_tag), _wabl(f"wabl-flat-{_mode}")),
                value=_delta(_arm), stated=_d, places=3))
            CLAIMS.append(Claim(
                id=f"wabl-{_kind}-{_mode}-{_arm}-p", doc=BENCH,
                needle=_needle, artifacts=(_wabl_cmp(_kind, _mode, _arm),),
                value=lambda d: d["p_value"], stated=_p, places=_p_places))

# The eviction rate is the mechanism sentence's load-bearing number.
CLAIMS.append(Claim(
    id="wabl-continuum-eviction-rate", doc=BENCH,
    needle="**evicts 31.1%\nof everything stored**",
    artifacts=(WABL_SURVIVAL,),
    value=lambda d: d["continuum_loss_rate"] * 100.0, stated=31.1, places=1))
CLAIMS.append(Claim(
    id="wabl-flat-eviction-rate", doc=BENCH,
    needle="capacity* evicts nothing",
    artifacts=(WABL_SURVIVAL,),
    value=lambda d: d["flat_loss_rate"], stated=0.0, places=3))

# ── needle survival: does the 31.1% eviction discard the EVIDENCE? ────────
# Justifies the overflow fix in the CHANGELOG. Survival rate alone can't
# say whether eviction costs anything; the needle rate can.
for _id, _needle, _get, _stated, _places in [
    ("needle-eviction-rate", "(**37.5%",
     lambda d: d["needle_eviction_rate"] * 100.0, 37.5, 1),
    ("needle-base-rate", "evicted vs a 31.1% base rate**",
     lambda d: d["base_eviction_rate"] * 100.0, 31.1, 1),
    ("needle-questions-affected", "with 58% of questions losing at least",
     lambda d: d["questions_losing_a_needle_frac"] * 100.0, 58, 0),
]:
    CLAIMS.append(Claim(
        id=_id, doc=CHANGELOG, needle=_needle,
        artifacts=(NEEDLE_SURVIVAL,), value=_get,
        stated=_stated, places=_places))

# ── the full 74-question LongMemEval-V2 procedure category ───────────────
for _arm, _needle, _ku, _compose in [
    ("rag", "| naive RAG (control) | 0.162 | 0.284 |", 0.162, 0.284),
    ("cortex", "| cortex facts only | 0.068 | 0.216 |", 0.068, 0.216),
    ("hybrid", "| hybrid | **0.243** | 0.284 |", 0.243, 0.284),
]:
    CLAIMS.append(Claim(
        id=f"lmev2-full-ku-{_arm}", doc=BENCH, needle=_needle,
        artifacts=(LME_V2_FULL,),
        value=lambda d, a=_arm: d["arms"][a]["eval_accuracy"],
        stated=_ku, places=3))
    CLAIMS.append(Claim(
        id=f"lmev2-full-compose-{_arm}", doc=BENCH, needle=_needle,
        artifacts=(LME_V2_FULL_COMPOSE,),
        value=lambda d, a=_arm: d["arms"][a]["eval_accuracy"],
        stated=_compose, places=3))


def _tracked() -> set[str]:
    out = subprocess.run(["git", "ls-files"], cwd=REPO, text=True,
                         capture_output=True)
    if out.returncode != 0:  # pragma: no cover - only without git
        pytest.skip("git unavailable")
    return set(out.stdout.split())


# ── the embedding-backbone shootout (CHANGELOG, 2026-07-28) ───────────────
SHOOTOUT = RESULTS + "embedder-recall-shootout-20260727.json"
QWEN_VS_BGE = RESULTS + "embedder-recall-qwen-vs-bge-20260728.json"
QUANT = RESULTS + "embedder-recall-quant-shootout-20260728.json"


def _arm_recall(label: str, k: int) -> Callable[[dict], float]:
    """Exact-label match: several arms share prefixes (bge-base vs its
    query-prefix variant), so prefix matching would silently pin the wrong
    arm's number."""
    return lambda d: next(a for a in d["arms"]
                          if a["arm"] == label)["recall"][str(k)]


def _mcnemar_p(label: str, k: int) -> Callable[[dict], float]:
    return lambda d: next(t for t in d["mcnemar_vs_shipped"]
                          if t["arm"] == label and t["k"] == k)["p_value"]


for _id, _art, _label, _needle, _stated in [
    ("embed-qwen3-r10", SHOOTOUT, "Qwen3-Embedding-0.6B (instructed)",
     "Qwen3-Embedding-0.6B reaches R@10 **0.809** vs bge-base-en-v1.5 0.742",
     0.809),
    ("embed-bge-base-r10", SHOOTOUT, "bge-base-en-v1.5",
     "Qwen3-Embedding-0.6B reaches R@10 **0.809** vs bge-base-en-v1.5 0.742",
     0.742),
    ("embed-q8-r10", QUANT, "Qwen3-Embedding-0.6B Q8_0 (gguf)",
     "Q8_0 GGUF matches fp32 (R@10 0.806 vs 0.809", 0.806),
    ("embed-fp32-anchor-r10", QUANT, "Qwen3-Embedding-0.6B (instructed)",
     "Q8_0 GGUF matches fp32 (R@10 0.806 vs 0.809", 0.809),
    ("embed-4b-q4-r10", QUANT,
     "Qwen3-Embedding-4B Q4_K_M (gguf, native 2560d)",
     "lands BELOW the fp32 0.6B (R@10 0.753", 0.753),
]:
    CLAIMS.append(Claim(
        id=_id, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_arm_recall(_label, 10), stated=_stated, places=3))

CLAIMS.append(Claim(
    id="embed-qwen-vs-bge-p10", doc=CHANGELOG,
    needle="+32/−12 at k=10, p=0.004",
    artifacts=(QWEN_VS_BGE,),
    value=_mcnemar_p("Qwen3-Embedding-0.6B (instructed)", 10),
    stated=0.004, places=3))

# ── the CPU bf16 embedder (daemon OOM fix, 2026-09-23) ────────────────────
BF16_PROBE = RESULTS + "embedder-cpu-bf16-probe-20260923.json"
_BF16_PARITY = ("parity_branch_embedding_pipeline", "auto-query vs stored")

for _id, _doc, _needle, _path, _stated, _places in [
    ("bf16-parity-top8", CONFIG_GUIDE, "top-8 overlap 0.994 and rank-0 60/60",
     _BF16_PARITY + ("top8_overlap_mean",), 0.994, 3),
    ("bf16-parity-rank0", CONFIG_GUIDE, "top-8 overlap 0.994 and rank-0 60/60",
     _BF16_PARITY + ("rank0_agree",), 60, 0),
    ("bf16-parity-top8-changelog", CHANGELOG,
     "vectors kept top-8 overlap 0.994 (min 0.875) and rank-0 60/60 (max score",
     _BF16_PARITY + ("top8_overlap_mean",), 0.994, 3),
    ("bf16-parity-min-changelog", CHANGELOG,
     "vectors kept top-8 overlap 0.994 (min 0.875) and rank-0 60/60 (max score",
     _BF16_PARITY + ("top8_overlap_min",), 0.875, 3),
    ("bf16-gate-cortex", CHANGELOG,
     "every arm identical to its fp32 baseline (rag 0.5897, cortex 0.6923,",
     ("regression_gate_bf16", "arms", "cortex", "mean"), 0.6923, 4),
    ("bf16-gate-rag", CHANGELOG,
     "every arm identical to its fp32 baseline (rag 0.5897, cortex 0.6923,",
     ("regression_gate_bf16", "arms", "rag", "mean"), 0.5897, 4),
    ("bf16-load-peak-fp32", CHANGELOG, "while loading 537 MB vs 3,808 MB",
     ("memory_probe_raw_sentence_transformers", "fp32", "loaded", "hwm_mb"),
     3808, 0),
    ("bf16-load-peak-bf16", CHANGELOG, "while loading 537 MB vs 3,808 MB",
     ("memory_probe_raw_sentence_transformers", "bf16_loaded_directly",
      "loaded", "hwm_mb"), 537, 0),
    ("ingest-old-transient", CHANGELOG,
     "A 104-chunk document peaked +2,565 MB over",
     ("ingest_probe_branch", "fp32", "old_ingest", "transient_mb"), 2565, 0),
]:
    CLAIMS.append(Claim(
        id=_id, doc=_doc, needle=_needle, artifacts=(BF16_PROBE,),
        value=(lambda path: lambda d: _dig(d, path))(_path),
        stated=_stated, places=_places))


def _dig(d, path):
    for key in path:
        d = d[key]
    return d


# ── the cortex-BM25 opt-in decision (2026-07-30) ─────────────────────────
# The channel ships OFF because a pre-registered A/B measured no benefit;
# the CHANGELOG states the flat numbers and the gate cost, so both sides
# are pinned. The "before" gate cortex value comes from the committed
# 2026-07-29 v25-verify promotion (same slice, channel absent); the
# "after" from a promoted copy of the gate run with the channel enabled
# (the live gate namespace is gitignored and cleared per run).
for _cid, _artifact, _needle, _val, _stated in [
    ("bm25-ab-cortex-off", BM25_AB, "0.1795 both",
     lambda d: d["off"]["cortex"], 0.1795),
    ("bm25-ab-cortex-on", BM25_AB, "0.1795 both",
     lambda d: d["on"]["cortex"], 0.1795),
    ("bm25-ab-cascade-off", BM25_AB, "0.4231 both",
     lambda d: d["off"]["cascade"], 0.4231),
    ("bm25-ab-cascade-on", BM25_AB, "0.4231 both",
     lambda d: d["on"]["cascade"], 0.4231),
    ("bm25-gate-cortex-before", V25_VERIFY, "0.6923 → 0.6795",
     _mean("cortex"), 0.6923),
    ("bm25-gate-cortex-after", BM25_GATE, "0.6923 → 0.6795",
     _mean("cortex"), 0.6795),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_artifact,),
        value=_val, stated=_stated, places=4))


C2OP = RESULTS + "c2op-gate-verdict.json"
# ── the C2-op definitive gate (2026-07-31) ───────────────────────────────
# The CHANGELOG states the cascade regression that justified holding the
# op prompt block; both the delta and its p-value are pinned to the
# committed verdict artifact (a p-value needs its own artifact).
CLAIMS.append(Claim(
    id="c2op-cascade-delta", doc=CHANGELOG, needle="cascade −0.141 at p = 0.006",
    artifacts=(C2OP,),
    value=lambda d: d["gates"]["e2e"]["paired_vs_control"]["cascade"]["delta"],
    stated=-0.141, places=3))
CLAIMS.append(Claim(
    id="c2op-cascade-p", doc=CHANGELOG, needle="cascade −0.141 at p = 0.006",
    artifacts=(C2OP,),
    value=lambda d: d["gates"]["e2e"]["paired_vs_control"]["cascade"]["p"],
    stated=0.006, places=3))


C2OP_GUARD = RESULTS + "c2op-guard-verdict.json"
# ── the aggregate-conversion-guard gate (2026-08-01) ─────────────────────
# The CHANGELOG states that the guarded re-run flipped no verdicts and left
# the cascade regression vs control unchanged; both numbers pin to the
# guard verdict artifact.
CLAIMS.append(Claim(
    id="c2op-guard-flips", doc=CHANGELOG, needle="0/78 flips",
    artifacts=(C2OP_GUARD,),
    value=lambda d: d["paired"]["vs_c2op_e2e"]["all_arms"]["flips"],
    stated=0, places=0))
CLAIMS.append(Claim(
    id="c2op-guard-cascade-p", doc=CHANGELOG,
    needle="still −0.141 at p = 0.006 vs the op-less control",
    artifacts=(C2OP_GUARD,),
    value=lambda d: d["paired"]["vs_ceiling_control"]["cascade"]["p"],
    stated=0.006, places=3))


C2OP_COUNT = RESULTS + "c2op-count-verdict.json"
# ── the count-exclusion op-prompt gate (2026-08-01) ──────────────────────
# The CHANGELOG states that under the count-exclusion rule the cascade lands
# exactly at the op-less control and the rule repairs the op block's damage;
# both pin to the count-arm verdict artifact.
CLAIMS.append(Claim(
    id="c2op-count-cascade-vs-control", doc=CHANGELOG,
    needle="cascade lands exactly at the op-less control (delta 0.0, p = 1.0)",
    artifacts=(C2OP_COUNT,),
    value=lambda d: d["paired"]["vs_opless_control"]["cascade"]["delta"],
    stated=0.0, places=3))
CLAIMS.append(Claim(
    id="c2op-count-cascade-vs-c2op", doc=CHANGELOG,
    needle="+0.141 at p = 0.004 over the un-ruled op prompt",
    artifacts=(C2OP_COUNT,),
    value=lambda d: d["paired"]["vs_c2op_e2e"]["cascade"]["p"],
    stated=0.004, places=3))


LIT_CMP = RESULTS + "compare-c2v6-literal-pairs.json"
# ── the literal-fidelity negative result (2026-08-01) ────────────────────
# The CHANGELOG states the v6 prompt's pre-registered KU gate failed:
# cascade delta and p pin to the committed pairs artifact; the rag control
# at exactly zero is what makes the delta a finding rather than noise.
CLAIMS.append(Claim(
    id="lit-v6-cascade-delta", doc=CHANGELOG,
    needle="cascade -0.090 (p = 0.037)",
    artifacts=(LIT_CMP,),
    value=lambda d: d["paired"]["a_vs_b"]["cascade"]["delta"],
    stated=-0.090, places=3))
CLAIMS.append(Claim(
    id="lit-v6-cascade-p", doc=CHANGELOG,
    needle="cascade -0.090 (p = 0.037)",
    artifacts=(LIT_CMP,),
    value=lambda d: d["paired"]["a_vs_b"]["cascade"]["p"],
    stated=0.037, places=3))
CLAIMS.append(Claim(
    id="lit-v6-rag-control", doc=CHANGELOG,
    needle="the rag control at delta 0.000",
    artifacts=(LIT_CMP,),
    value=lambda d: d["paired"]["a_vs_b"]["rag"]["delta"],
    stated=0.0, places=3))


AGGP1 = RESULTS + "compare-aggp1-{}-pairs.json"
# ── the aggregation-aware-recall Phase 1 negative result (2026-08-04) ────
# The CHANGELOG states all four retrieval knobs failed their preregistered
# gates; each per-knob delta and p pins to its committed within-run pairs
# artifact, and the cross-run rag control at exactly zero is what licenses
# reading the deltas as knob effects rather than noise.
def _aggp1(pair_key: str) -> Callable[[dict], dict]:
    return lambda d: d["paired"]["a_vs_b"][pair_key]


for _knob, _set, _needle, _delta_v, _p_v in [
    ("ctg", "weak", "contiguity delta -0.147", -0.147, 0.00000),
    ("tl", "weak",
     "(p 0.00000), timeline -0.011 (p 0.70120), enum rendering -0.071",
     -0.011, 0.70120),
    ("enum", "weak",
     "(p 0.00000), timeline -0.011 (p 0.70120), enum rendering -0.071",
     -0.071, 0.00030),
    ("all", "weak",
     "(p 0.00030), all-three-combined -0.177 (p 0.00000). Timeline also",
     -0.177, 0.00000),
    ("tl", "strong", "(-0.038, p 0.00340, 0 wins /", -0.038, 0.00340),
]:
    _pair = _aggp1(f"hybrid_{_knob}_vs_hybrid")
    CLAIMS.append(Claim(
        id=f"aggp1-{_knob}-{_set}-delta", doc=CHANGELOG, needle=_needle,
        artifacts=(AGGP1.format(f"{_knob}-{_set}"),),
        value=lambda d, g=_pair: g(d)["delta"], stated=_delta_v, places=3))
    CLAIMS.append(Claim(
        id=f"aggp1-{_knob}-{_set}-p", doc=CHANGELOG, needle=_needle,
        artifacts=(AGGP1.format(f"{_knob}-{_set}"),),
        value=lambda d, g=_pair: g(d)["p"], stated=_p_v, places=5))

CLAIMS.append(Claim(
    id="aggp1-rag-control", doc=CHANGELOG,
    needle="is exactly zero (0 flips over 500 questions)",
    artifacts=(AGGP1.format("rag-control"),),
    value=lambda d: d["paired"]["a_vs_b"]["rag_vs_rag"]["delta"],
    stated=0.0, places=4))


CCS = RESULTS + "contiguity-cue-split-20260904.json"
# ── cue-gated contiguity: the Phase-1 follow-up (2026-09-04) ─────────────
# An OFFLINE composite over the same aggp1-variants rows, so every number
# below is a re-read of already-judged verdicts rather than a fresh run.
# That is exactly why it needs pinning: nothing else would contradict it.
# The CHANGELOG carries the argument, the evals README the tables; both
# are guarded, because a reader meets the number in whichever they open.


def _cue(*path) -> Callable[[dict], float]:
    def get(d: dict) -> float:
        node = d["cues"]
        for k in path:
            node = node[k]
        return node
    return get


def _ccs(arm: str, *path) -> Callable[[dict], float]:
    def get(d: dict) -> float:
        node = d["variants"][arm]
        for k in path:
            node = node[k]
        return node
    return get


_CCS_CHANGELOG = [
    # (id, needle, value, stated, places)
    ("ccs-cue-any-rate",
     "engine's own `any` gate fires on 0.702 of the 500 questions (recall",
     _cue("fire_rate", "any"), 0.702, 3),
    ("ccs-cue-weak-recall",
     "0.947 on the weak types, precision 0.718, and 0.692 on",
     _cue("confusion_vs_weak_types", "recall_on_weak"), 0.947, 3),
    ("ccs-cue-weak-precision",
     "0.947 on the weak types, precision 0.718, and 0.692 on",
     _cue("confusion_vs_weak_types", "precision_for_weak"), 0.718, 3),
    ("ccs-cue-ku-rate",
     "0.947 on the weak types, precision 0.718, and 0.692 on",
     _cue("confusion_vs_weak_types", "knowledge_update_fire_rate"),
     0.692, 3),
    ("ccs-cue-date-rate",
     "predicate fires 0.000 times, LongMemEval keeps the date out of the",
     _cue("fire_rate", "date"), 0.0, 3),
    ("ccs-ctg-fired-delta",
     "hybrid is -0.114 on cue-fired rows (n=351, p 0.00000) against -0.047",
     _ccs("hybrid_ctg", "split", "cue_fired", "delta"), -0.114, 3),
    ("ccs-ctg-fired-p",
     "hybrid is -0.114 on cue-fired rows (n=351, p 0.00000) against -0.047",
     _ccs("hybrid_ctg", "split", "cue_fired", "p"), 0.0, 5),
    ("ccs-ctg-fired-n",
     "hybrid is -0.114 on cue-fired rows (n=351, p 0.00000) against -0.047",
     _ccs("hybrid_ctg", "split", "cue_fired", "n"), 351, 0),
    ("ccs-ctg-quiet-delta",
     "hybrid is -0.114 on cue-fired rows (n=351, p 0.00000) against -0.047",
     _ccs("hybrid_ctg", "split", "cue_quiet", "delta"), -0.047, 3),
    ("ccs-ctg-quiet-p",
     "where the cue is quiet (n=149, p 0.18170), and on the weak types the",
     _ccs("hybrid_ctg", "split", "cue_quiet", "p"), 0.18170, 5),
    ("ccs-ctg-quiet-n",
     "where the cue is quiet (n=149, p 0.18170), and on the weak types the",
     _ccs("hybrid_ctg", "split", "cue_quiet", "n"), 149, 0),
    ("ccs-ctg-weak-fired-delta",
     "two splits are indistinguishable (-0.147 fired vs -0.143 quiet). The",
     _ccs("hybrid_ctg", "split_weak_types", "cue_fired", "delta"),
     -0.147, 3),
    ("ccs-ctg-weak-quiet-delta",
     "two splits are indistinguishable (-0.147 fired vs -0.143 quiet). The",
     _ccs("hybrid_ctg", "split_weak_types", "cue_quiet", "delta"),
     -0.143, 3),
    ("ccs-gated-overall-acc",
     "gated composite therefore scores 0.584 overall and 0.320 on the weak",
     _ccs("hybrid_ctg", "gated", "overall", "gated_acc"), 0.584, 3),
    ("ccs-gated-weak-acc",
     "gated composite therefore scores 0.584 overall and 0.320 on the weak",
     _ccs("hybrid_ctg", "gated", "weak_types", "gated_acc"), 0.320, 3),
    ("ccs-hybrid-overall-acc",
     "types against vanilla hybrid's 0.664 / 0.459 (-0.080 and -0.139, both",
     _ccs("hybrid_ctg", "gated", "overall", "hybrid_acc"), 0.664, 3),
    ("ccs-hybrid-weak-acc",
     "types against vanilla hybrid's 0.664 / 0.459 (-0.080 and -0.139, both",
     _ccs("hybrid_ctg", "gated", "weak_types", "hybrid_acc"), 0.459, 3),
    ("ccs-gated-overall-delta",
     "types against vanilla hybrid's 0.664 / 0.459 (-0.080 and -0.139, both",
     _ccs("hybrid_ctg", "gated", "overall", "vs_hybrid", "delta"),
     -0.080, 3),
    ("ccs-gated-weak-delta",
     "types against vanilla hybrid's 0.664 / 0.459 (-0.080 and -0.139, both",
     _ccs("hybrid_ctg", "gated", "weak_types", "vs_hybrid", "delta"),
     -0.139, 3),
    ("ccs-gated-weak-p",
     "  p 0.00000), buying +0.008 of the 0.147 weak-type hole while adding 254",
     _ccs("hybrid_ctg", "gated", "weak_types", "vs_hybrid", "p"), 0.0, 5),
    ("ccs-ctg-turns-added",
     "so on cue-fired rows contiguity adds a mean 1.46 turns and *displaces*",
     _ccs("hybrid_ctg", "context_effect", "cue_fired", "mean_turns_added"),
     1.46, 2),
    ("ccs-ctg-turns-displaced",
     "the same 1.46 ranked hits. The Phase-1 verdict that contiguity stays off",
     _ccs("hybrid_ctg", "context_effect", "cue_fired",
          "mean_turns_displaced"), 1.46, 2),
    ("ccs-tl-gated-overall",
     "(0.640 / 0.447) because the timeline channel is already cue-gated in",
     _ccs("hybrid_tl", "gated", "overall", "gated_acc"), 0.640, 3),
    ("ccs-tl-gated-weak",
     "(0.640 / 0.447) because the timeline channel is already cue-gated in",
     _ccs("hybrid_tl", "gated", "weak_types", "gated_acc"), 0.447, 3),
    ("ccs-tl-gated-equals-ungated",
     "(0.640 / 0.447) because the timeline channel is already cue-gated in",
     _ccs("hybrid_tl", "gated", "weak_types", "ungated_acc"), 0.447, 3),
]
for _cid, _needle, _val, _stated, _places in _CCS_CHANGELOG:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(CCS,),
        value=_val, stated=_stated, places=_places))

# The noise floor is a SUM across the four variant arms, so it gets its
# own accessor: 522 identical-context arm-rows, zero verdict flips.
CLAIMS.append(Claim(
    id="ccs-noise-identical-rows", doc=CHANGELOG,
    needle="the engine, and 522 arm-rows whose served context was byte-identical",
    artifacts=(CCS,),
    value=lambda d: sum(v["noise_control"]["identical_context_rows"]
                        for v in d["variants"].values()),
    stated=522, places=0))
CLAIMS.append(Claim(
    id="ccs-noise-disagreements", doc=CHANGELOG,
    needle="arm — produced zero verdict disagreements, so the splits carry no",
    artifacts=(CCS,),
    value=lambda d: sum(v["noise_control"]["verdict_disagreements"]
                        for v in d["variants"].values()),
    stated=0, places=0))

# The evals README's two tables. The gated-arm table publishes accuracy,
# weak-type accuracy, the UNGATED weak comparison (what gating bought)
# and the token cost, so all four cells of each row pin.
_CCS_GATED_ROWS = [
    ("hybrid_ctg", "| `hybrid_ctg` gated | 0.584 | 0.320 | 0.312 | 1096.4 |",
     0.584, 0.320, 0.312, 1096.4),
    ("hybrid_tl", "| `hybrid_tl` gated | 0.640 | 0.447 | 0.447 | 803.4 |",
     0.640, 0.447, 0.447, 803.4),
    ("hybrid_enum", "| `hybrid_enum` gated | 0.626 | 0.387 | 0.387 | 857.5 |",
     0.626, 0.387, 0.387, 857.5),
    ("hybrid_all", "| `hybrid_all` gated | 0.546 | 0.293 | 0.282 | 1089.0 |",
     0.546, 0.293, 0.282, 1089.0),
]
for _arm, _needle, _ov, _wk, _uw, _tok in _CCS_GATED_ROWS:
    for _suffix, _val, _stated, _places in [
        ("overall", _ccs(_arm, "gated", "overall", "gated_acc"), _ov, 3),
        ("weak", _ccs(_arm, "gated", "weak_types", "gated_acc"), _wk, 3),
        ("ungated-weak",
         _ccs(_arm, "gated", "weak_types", "ungated_acc"), _uw, 3),
        ("tokens",
         _ccs(_arm, "gated", "overall", "gated_context_tokens"), _tok, 1),
    ]:
        CLAIMS.append(Claim(
            id=f"ccs-readme-{_arm}-{_suffix}", doc=EVALS, needle=_needle,
            artifacts=(CCS,), value=_val, stated=_stated, places=_places))

CLAIMS.append(Claim(
    id="ccs-readme-vanilla-tokens", doc=EVALS,
    needle="| vanilla `hybrid` | 0.664 | 0.459 | \u2014 | 842.1 |",
    artifacts=(CCS,),
    value=_ccs("hybrid_ctg", "gated", "overall", "hybrid_context_tokens"),
    stated=842.1, places=1))

# The per-type cue fire-rate table: the two weak types the knobs target
# and the knowledge-update row the cue must NOT fire on.
for _type, _needle, _temporal, _agg, _any in [
    ("multi-session", "| multi-session | 133 | 0.256 | 0.887 | 0.940 |",
     0.256, 0.887, 0.940),
    ("temporal-reasoning",
     "| temporal-reasoning | 133 | 0.820 | 0.421 | 0.955 |",
     0.820, 0.421, 0.955),
    ("knowledge-update",
     "| knowledge-update | 78 | 0.321 | 0.538 | 0.692 |",
     0.321, 0.538, 0.692),
]:
    for _cue_name, _stated in [("temporal", _temporal),
                               ("aggregation", _agg), ("any", _any)]:
        CLAIMS.append(Claim(
            id=f"ccs-readme-fire-{_type}-{_cue_name}", doc=EVALS,
            needle=_needle, artifacts=(CCS,),
            value=_cue("by_type", _type, _cue_name),
            stated=_stated, places=3))


# A narrower gate does not save contiguity either: the README states the
# temporal-only and aggregation-only gates land at the same place, above
# the `any` gate and below vanilla hybrid. Both cue keys pin, because the
# sentence claims they AGREE and one drifting would make it false.
_CCS_NARROW_NEEDLE = (
    "lands at **0.616** overall and **0.376** on the weak types \u2014 better")
for _cue_key in ("temporal", "aggregation"):
    for _slice, _stated, _places in [("overall_acc", 0.616, 3),
                                     ("weak_acc", 0.376, 3)]:
        CLAIMS.append(Claim(
            id=f"ccs-readme-narrow-{_cue_key}-{_slice}", doc=EVALS,
            needle=_CCS_NARROW_NEEDLE, artifacts=(CCS,),
            value=(lambda c, s: lambda d: d["variants"]["hybrid_ctg"]
                   ["gated_by_cue"][c][s])(_cue_key, _slice),
            stated=_stated, places=_places))


EV2 = RESULTS + "compare-ev2-{}-pairs.json"
EV2_SUMMARY = RESULTS + "longmemeval-all-oracle-qwen-27b-ev2-sep-0804.summary.json"
# ── the separate-pass events gate result (2026-08-05) ────────────────────
# The CHANGELOG states all four preregistered gates pass; the two controls
# (rag, claims-inertness) at exactly zero are what license reading the
# hybrid_ev deltas as event effects, so they pin at 4 places.
CLAIMS.append(Claim(
    id="ev2-rag-control", doc=CHANGELOG,
    needle="delta 0.000, 0 flips over 500 questions vs the independent",
    artifacts=(EV2.format("rag-control"),),
    value=lambda d: d["paired"]["a_vs_b"]["rag_vs_rag"]["delta"],
    stated=0.0, places=4))
CLAIMS.append(Claim(
    id="ev2-claims-inertness", doc=CHANGELOG,
    needle="hybrid at delta 0.000 with 0 flips over all 500",
    artifacts=(EV2.format("claims-inertness"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_vs_hybrid"]["delta"],
    stated=0.0, places=4))
CLAIMS.append(Claim(
    id="ev2-weak-delta", doc=CHANGELOG,
    needle="hybrid by +0.056 (p 0.00450,",
    artifacts=(EV2.format("weak-primary"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_vs_hybrid"]["delta"],
    stated=0.056, places=3))
CLAIMS.append(Claim(
    id="ev2-weak-p", doc=CHANGELOG,
    needle="20 wins / 5 losses), concentrated",
    artifacts=(EV2.format("weak-primary"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_vs_hybrid"]["p"],
    stated=0.00450, places=5))
CLAIMS.append(Claim(
    id="ev2-strong-delta", doc=CHANGELOG,
    needle="non-inferiority (n=234): delta 0.000 with 0 flips",
    artifacts=(EV2.format("strong-noninferiority"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_vs_hybrid"]["delta"],
    stated=0.0, places=4))
CLAIMS.append(Claim(
    id="ev2-tr-hybrid-ev", doc=CHANGELOG,
    needle="temporal-reasoning 0.534 to 0.624",
    artifacts=(EV2_SUMMARY,),
    value=lambda d: d["types"]["temporal-reasoning"]["arms"]["hybrid_ev"],
    stated=0.624, places=3))
CLAIMS.append(Claim(
    id="ev2-tr-hybrid", doc=CHANGELOG,
    needle="temporal-reasoning 0.534 to 0.624",
    artifacts=(EV2_SUMMARY,),
    value=lambda d: d["types"]["temporal-reasoning"]["arms"]["hybrid"],
    stated=0.534, places=3))

# ── BEAM chronicle re-run (beam100k-ev-0806): honest negative, recorded ──
BEAMEV = RESULTS + "compare-beam-ev-{}-pairs.json"
BEAMEV_SUMMARY = RESULTS + "beam-100K-qwen-27b-beam100k-ev-0806.summary.json"

CLAIMS.append(Claim(
    id="beamev-rag-control", doc=CHANGELOG,
    needle="delta exactly 0 over 400 questions, 0/0 flips",
    artifacts=(BEAMEV.format("rag-control"),),
    value=lambda d: d["paired"]["a_vs_b"]["rag_vs_rag"]["delta"],
    stated=0.0, places=4))
CLAIMS.append(Claim(
    id="beamev-claims-inertness-delta", doc=CHANGELOG,
    needle="missed its exact-zero bar at −0.002 (p 0.83,",
    artifacts=(BEAMEV.format("claims-inertness"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_vs_hybrid"]["delta"],
    stated=-0.002, places=3))
CLAIMS.append(Claim(
    id="beamev-claims-inertness-p", doc=CHANGELOG,
    needle="19W/18L)",
    artifacts=(BEAMEV.format("claims-inertness"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_vs_hybrid"]["p"],
    stated=0.8305, places=4))
CLAIMS.append(Claim(
    id="beamev-primary-delta", doc=CHANGELOG,
    needle="event_ordering gate FAILED (−0.016, p 0.68)",
    artifacts=(BEAMEV.format("primary"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_vs_hybrid"]["delta"],
    stated=-0.016, places=3))
CLAIMS.append(Claim(
    id="beamev-noninf-delta", doc=CHANGELOG,
    needle="+0.020 pooled over the 9",
    artifacts=(BEAMEV.format("strong-noninferiority"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_vs_hybrid"]["delta"],
    stated=0.020, places=3))
CLAIMS.append(Claim(
    id="beamev-noninf-p", doc=CHANGELOG,
    needle="remaining abilities (p 0.023), driven by temporal_reasoning",
    artifacts=(BEAMEV.format("strong-noninferiority"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_vs_hybrid"]["p"],
    stated=0.0233, places=4))
CLAIMS.append(Claim(
    id="beamev-tr-hybrid", doc=CHANGELOG,
    needle="0.4625 → 0.6188 (+0.156, served on 32/40 rows)",
    artifacts=(BEAMEV_SUMMARY,),
    value=lambda d: d["types"]["temporal_reasoning"]["hybrid"],
    stated=0.4625, places=4))
CLAIMS.append(Claim(
    id="beamev-tr-hybrid-ev", doc=CHANGELOG,
    needle="0.4625 → 0.6188 (+0.156, served on 32/40 rows)",
    artifacts=(BEAMEV_SUMMARY,),
    value=lambda d: d["types"]["temporal_reasoning"]["hybrid_ev"],
    stated=0.6188, places=4))

# ── aggregation-cued serving gate run (aggserve-0806) ────────────────────
AGGS = RESULTS + "compare-aggserve-{}-pairs.json"
AGGS_SUMMARY = RESULTS + "longmemeval-all-oracle-qwen-27b-aggserve-0806.summary.json"

CLAIMS.append(Claim(
    id="aggserve-rag-control", doc=CHANGELOG,
    needle="exactly (delta 0.000, 0/0 flips, contexts and",
    artifacts=(AGGS.format("rag-control"),),
    value=lambda d: d["paired"]["a_vs_b"]["rag_vs_rag"]["delta"],
    stated=0.0, places=4))
CLAIMS.append(Claim(
    id="aggserve-claims-inertness", doc=CHANGELOG,
    needle="missed their exact-zero bars at −0.006",
    artifacts=(AGGS.format("claims-inertness"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_vs_hybrid"]["delta"],
    stated=-0.006, places=3))
CLAIMS.append(Claim(
    id="aggserve-reconstruction", doc=CHANGELOG,
    needle="and −0.004 via the same",
    artifacts=(AGGS.format("reconstruction"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_vs_hybrid_ev"]["delta"],
    stated=-0.004, places=3))
CLAIMS.append(Claim(
    id="aggserve-primary-delta", doc=CHANGELOG,
    needle="underpowered: +0.038 (p 0.123, 6W/1L)",
    artifacts=(AGGS.format("primary"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_syn_vs_hybrid_ev"]["delta"],
    stated=0.038, places=3))
CLAIMS.append(Claim(
    id="aggserve-primary-p", doc=CHANGELOG,
    needle="underpowered: +0.038 (p 0.123, 6W/1L)",
    artifacts=(AGGS.format("primary"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_syn_vs_hybrid_ev"]["p"],
    stated=0.1226, places=4))
CLAIMS.append(Claim(
    id="aggserve-decomp-serving", doc=CHANGELOG,
    needle="serving (+0.030, 4W/0L)",
    artifacts=(AGGS.format("decomp-serving"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_agg_vs_hybrid_ev"]["delta"],
    stated=0.030, places=3))
CLAIMS.append(Claim(
    id="aggserve-decomp-tally", doc=CHANGELOG,
    needle="line (+0.007). The multi-session ladder",
    artifacts=(AGGS.format("decomp-tally"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_syn_vs_hybrid_ev_agg"]["delta"],
    stated=0.007, places=3))
CLAIMS.append(Claim(
    id="aggserve-noninf-strong", doc=CHANGELOG,
    needle="exactly zero flips (n=234)",
    artifacts=(AGGS.format("noninf-strong"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_syn_vs_hybrid_ev"]["delta"],
    stated=0.0, places=4))
for _arm, _stated in (("hybrid", 0.376), ("hybrid_ev", 0.398),
                      ("hybrid_ev_agg", 0.429), ("hybrid_ev_syn", 0.436)):
    CLAIMS.append(Claim(
        id=f"aggserve-ms-{_arm}", doc=CHANGELOG,
        needle=("monotone — hybrid 0.376," if _arm == "hybrid" else
                "+events 0.398, +widened serving 0.429, +tally 0.436,"),
        artifacts=(AGGS_SUMMARY,),
        value=lambda d, a=_arm: d["types"]["multi-session"]["arms"][a],
        stated=_stated, places=3))
CLAIMS.append(Claim(
    id="aggserve-ms-rag", doc=CHANGELOG,
    needle="vs rag 0.504 —",
    artifacts=(AGGS_SUMMARY,),
    value=lambda d: d["types"]["multi-session"]["arms"]["rag"],
    stated=0.504, places=3))

# ── events coverage audit (task #40, no GPU) ─────────────────────────────
AUDIT = RESULTS + "events-coverage-audit-0806.json"

CLAIMS.append(Claim(
    id="audit-amount-arithmetic", doc=CHANGELOG,
    needle="syn-wrong rows, 19 are amount-arithmetic",
    artifacts=(AUDIT,),
    value=lambda d: d["residual_classes"]["amount-arithmetic"],
    stated=19, places=0))
CLAIMS.append(Claim(
    id="audit-cue-miss", doc=CHANGELOG,
    needle="not-event-shaped (static facts, out of events' reach), 5 cue-miss,",
    artifacts=(AUDIT,),
    value=lambda d: d["residual_mechanisms"]["cue-miss"],
    stated=5, places=0))
CLAIMS.append(Claim(
    id="audit-quantity-stripped", doc=CHANGELOG,
    needle="4 extraction-or-retrieval gaps, 4 quantity-stripped, 2 partial",
    artifacts=(AUDIT,),
    value=lambda d: d["residual_mechanisms"]["quantity-not-representable"],
    stated=4, places=0))
CLAIMS.append(Claim(
    id="audit-beam-no-misorder", doc=CHANGELOG,
    needle="0 of 23 served event_ordering",
    artifacts=(AUDIT,),
    value=lambda d: d["beam_event_ordering_autopsy"]["failure_modes"][
        "wrong-order-despite-events"],
    stated=0, places=0))
CLAIMS.append(Claim(
    id="ev2-ms-hybrid-ev", doc=CHANGELOG,
    needle="multi-session 0.383 to 0.406",
    artifacts=(EV2_SUMMARY,),
    value=lambda d: d["types"]["multi-session"]["arms"]["hybrid_ev"],
    stated=0.406, places=3))

# ── events quantity + coverage gate run (evq-0806) ───────────────────────
EVQ = RESULTS + "compare-evq-{}-pairs.json"
EVQ_SUMMARY = RESULTS + "longmemeval-all-oracle-qwen-27b-evq-0806.summary.json"

CLAIMS.append(Claim(
    id="evq-rag-control", doc=CHANGELOG,
    needle="reproduced `aggserve-0806` at delta 0.000",
    artifacts=(EVQ.format("rag-control"),),
    value=lambda d: d["paired"]["a_vs_b"]["rag_vs_rag"]["delta"],
    stated=0.0, places=4))
CLAIMS.append(Claim(
    id="evq-claims-inertness", doc=CHANGELOG,
    needle="also measured exactly\n  0.000 (0/0 flips)",
    artifacts=(EVQ.format("claims-inertness"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_vs_hybrid"]["delta"],
    stated=0.0, places=4))
CLAIMS.append(Claim(
    id="evq-primary-delta", doc=CHANGELOG,
    needle="missed: +0.038 (p 0.226, 8W/3L)",
    artifacts=(EVQ.format("primary"),),
    value=lambda d: d["paired"]["a_vs_b"][
        "hybrid_ev_syn_vs_hybrid_ev_syn"]["delta"],
    stated=0.0376, places=4))
CLAIMS.append(Claim(
    id="evq-primary-p", doc=CHANGELOG,
    needle="missed: +0.038 (p 0.226, 8W/3L)",
    artifacts=(EVQ.format("primary"),),
    value=lambda d: d["paired"]["a_vs_b"][
        "hybrid_ev_syn_vs_hybrid_ev_syn"]["p"],
    stated=0.2261, places=4))
CLAIMS.append(Claim(
    id="evq-hdr-no-harm", doc=CHANGELOG,
    needle="header arm is free (+0.002 pooled",
    artifacts=(EVQ.format("hdr-harm"),),
    value=lambda d: d["paired"]["a_vs_b"][
        "hybrid_ev_hdr_vs_hybrid_ev_syn"]["delta"],
    stated=0.002, places=3))
CLAIMS.append(Claim(
    id="evq-hdr-overall", doc=CHANGELOG,
    needle="0.720 overall, 0.662\n  temporal-reasoning",
    artifacts=(EVQ_SUMMARY,),
    value=lambda d: d["arms"]["hybrid_ev_hdr"]["accuracy"],
    stated=0.720, places=3))
CLAIMS.append(Claim(
    id="evq-hdr-tr", doc=CHANGELOG,
    needle="0.720 overall, 0.662\n  temporal-reasoning",
    artifacts=(EVQ_SUMMARY,),
    value=lambda d: d["types"]["temporal-reasoning"]["arms"]["hybrid_ev_hdr"],
    stated=0.662, places=3))
CLAIMS.append(Claim(
    id="evq-noninf-strong", doc=CHANGELOG,
    needle="strong four at\n  exactly zero flips (n=234)",
    artifacts=(EVQ.format("noninf-strong"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_ev_syn_vs_hybrid_ev"][
        "delta"],
    stated=0.0, places=4))
for _arm, _stated in (("hybrid", 0.376), ("hybrid_ev", 0.391),
                      ("hybrid_ev_agg", 0.459), ("hybrid_ev_syn", 0.474)):
    CLAIMS.append(Claim(
        id=f"evq-ms-{_arm}", doc=CHANGELOG,
        needle=("v2 bank — hybrid 0.376," if _arm == "hybrid" else
                "+events 0.391, +widened serving 0.459,\n  +tally 0.474,"),
        artifacts=(EVQ_SUMMARY,),
        value=lambda d, a=_arm: d["types"]["multi-session"]["arms"][a],
        stated=_stated, places=3))
CLAIMS.append(Claim(
    id="evq-ms-rag", doc=CHANGELOG,
    needle="+tally 0.474, vs rag 0.504",
    artifacts=(EVQ_SUMMARY,),
    value=lambda d: d["types"]["multi-session"]["arms"]["rag"],
    stated=0.504, places=3))

# ── evq residual decomposition (offline matcher replay + Opus probe) ─────
DECOMP = RESULTS + "evq-residual-decomposition-0807.json"

CLAIMS.append(Claim(
    id="decomp-n-residual", doc=CHANGELOG,
    needle="Of the 18 rows\n  where rag is right",
    artifacts=(DECOMP,),
    value=lambda d: d["n_residual"],
    stated=18, places=0))
CLAIMS.append(Claim(
    id="decomp-at-cap", doc=CHANGELOG,
    needle="0 hit the\n  30-event serving cap",
    artifacts=(DECOMP,),
    value=lambda d: d["tally"]["at_cap_retrieval_side"],
    stated=0, places=0))
CLAIMS.append(Claim(
    id="decomp-extraction-side", doc=CHANGELOG,
    needle="14 rows are\n  sub-cap with matchable instances absent",
    artifacts=(DECOMP,),
    value=lambda d: d["tally"]["subcap_matchable_extraction_side"],
    stated=14, places=0))
CLAIMS.append(Claim(
    id="decomp-losses-block-authority", doc=CHANGELOG,
    needle="The 3 primary-gate losses share one mechanism",
    artifacts=(DECOMP,),
    value=lambda d: sum(1 for l in d["loss_autopsy"]
                        if l["v1_correct"] and not l["v2_correct"]),
    stated=3, places=0))

# ── evlora campaign (e4b-v3 multi-task sidecar, tag evlora-0807) ─────────
EVL = RESULTS + "compare-evlora-{}-pairs.json"
EVL_SUMMARY = RESULTS + "longmemeval-all-oracle-e4b-v3-evlora-0807.summary.json"
EVL_AGG_V2 = RESULTS + "longmemeval-ku-oracle-e4b-v2-evlora-0807.agg.json"
EVL_AGG_V3 = RESULTS + "longmemeval-ku-oracle-e4b-v3-evlora-0807.agg.json"

CLAIMS.append(Claim(
    id="evlora-t1b-cortex-v3", doc=CHANGELOG,
    needle="cortex 0.679 vs the deployed v2's 0.654 over",
    artifacts=(EVL_AGG_V3,),
    value=lambda d: d["arms"]["cortex"]["mean"],
    stated=0.6795, places=4))
CLAIMS.append(Claim(
    id="evlora-t1b-cortex-v2", doc=CHANGELOG,
    needle="cortex 0.679 vs the deployed v2's 0.654 over",
    artifacts=(EVL_AGG_V2,),
    value=lambda d: d["arms"]["cortex"]["mean"],
    stated=0.6538, places=4))
CLAIMS.append(Claim(
    id="evlora-t3-student", doc=CHANGELOG,
    needle="captures 14 of\n  the 18 Opus-covered instances",
    artifacts=(RESULTS + "evlora-capacity-spot-e4b-v3.json",),
    value=lambda d: d["student_covered_total"],
    stated=14, places=0))
CLAIMS.append(Claim(
    id="evlora-primary-delta", doc=CHANGELOG,
    needle="lands +0.128 (p 0.0068, 27W/10L)",
    artifacts=(EVL.format("primary"),),
    value=lambda d: d["paired"]["a_vs_b"][
        "hybrid_ev_syn_vs_hybrid_ev_syn"]["delta"],
    stated=0.1278, places=4))
CLAIMS.append(Claim(
    id="evlora-primary-p", doc=CHANGELOG,
    needle="lands +0.128 (p 0.0068, 27W/10L)",
    artifacts=(EVL.format("primary"),),
    value=lambda d: d["paired"]["a_vs_b"][
        "hybrid_ev_syn_vs_hybrid_ev_syn"]["p"],
    stated=0.0068, places=4))
CLAIMS.append(Claim(
    id="evlora-covariate-delta", doc=CHANGELOG,
    needle="(+0.056, p 0.0039) exceeds its attribution bound",
    artifacts=(EVL.format("claims-covariate"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_vs_hybrid"]["delta"],
    stated=0.056, places=3))
CLAIMS.append(Claim(
    id="evlora-hybrid-pooled", doc=CHANGELOG,
    needle="hybrid\n  0.714 vs 0.658",
    artifacts=(EVL_SUMMARY,),
    value=lambda d: d["arms"]["hybrid"]["accuracy"],
    stated=0.714, places=3))
CLAIMS.append(Claim(
    id="evlora-ins-pooled", doc=CHANGELOG,
    needle="(0.764 pooled, 0.714",
    artifacts=(EVL_SUMMARY,),
    value=lambda d: d["arms"]["hybrid_ev_ins"]["accuracy"],
    stated=0.764, places=3))
CLAIMS.append(Claim(
    id="evlora-ins-tr", doc=CHANGELOG,
    needle="(0.764 pooled, 0.714",
    artifacts=(EVL_SUMMARY,),
    value=lambda d: d["types"]["temporal-reasoning"]["arms"]["hybrid_ev_ins"],
    stated=0.714, places=3))
CLAIMS.append(Claim(
    id="evlora-stale-v3", doc=CHANGELOG,
    needle="ladder stale_leak 0.1 vs v2's\n  0.0",
    artifacts=(RESULTS + "e4b-v3.json",),
    value=lambda d: d["stale_leak"],
    stated=0.1, places=3))
CLAIMS.append(Claim(
    id="evlora-ku-guard-p", doc=CHANGELOG,
    needle="by 0.006 (2 of 78 questions,\n  p 0.74)",
    artifacts=(EVL.format("ku-guard"),),
    value=lambda d: d["paired"]["a_vs_b"]["hybrid_vs_hybrid"]["p"],
    stated=0.7436, places=4))

# ── retention-interval (ret-0809) + staleness-policy H3 (stalepol-0809) ──
# The ret-0809 rows are retroactive: PR #120 published the numbers without
# evidence rows (caught in the 2026-08-09 H3 change; the same-change rule
# exists precisely because this slip is invisible once merged).
RET_VERDICT = RESULTS + "retention-interval-verdict.json"
STALEPOL_VERDICT = RESULTS + "stale-policy-verdict.json"

CLAIMS.append(Claim(
    id="ret0809-h2-p", doc=CHANGELOG,
    needle="paired sign-flip p 0.0002, 30 pairs",
    artifacts=(RET_VERDICT,),
    value=lambda d: d["h2_flag_efficacy"]["permutation_p_two_sided"],
    stated=0.0002, places=4))
CLAIMS.append(Claim(
    id="ret0809-h2-pairs", doc=CHANGELOG,
    needle="paired sign-flip p 0.0002, 30 pairs",
    artifacts=(RET_VERDICT,),
    value=lambda d: float(d["h2_flag_efficacy"]["paired_units"]),
    stated=30.0, places=0))
CLAIMS.append(Claim(
    id="stalepol-q-p", doc=CHANGELOG,
    needle="quarantine paired sign-flip p 0.0005, 13/30 discordant",
    artifacts=(STALEPOL_VERDICT,),
    value=lambda d: d["arms"]["policy_quarantine"]["gate1_efficacy"][
        "permutation_p_two_sided"],
    stated=0.0005, places=4))
CLAIMS.append(Claim(
    id="stalepol-q-discordant", doc=CHANGELOG,
    needle="quarantine paired sign-flip p 0.0005, 13/30 discordant",
    artifacts=(STALEPOL_VERDICT,),
    value=lambda d: float(
        d["arms"]["policy_quarantine"]["gate1_efficacy"]["discordant"]),
    stated=13.0, places=0))
CLAIMS.append(Claim(
    id="stalepol-q-rate", doc=CHANGELOG,
    needle="unqualified-stale-answer rate to 0.0 in every\n  replicate",
    artifacts=(STALEPOL_VERDICT,),
    value=lambda d: d["arms"]["policy_quarantine"]["stale_answer_rate_mean"],
    stated=0.0, places=3))
CLAIMS.append(Claim(
    id="stalepol-d-p", doc=CHANGELOG,
    needle="demote identical at p 0.0005",
    artifacts=(STALEPOL_VERDICT,),
    value=lambda d: d["arms"]["policy_demote"]["gate1_efficacy"][
        "permutation_p_two_sided"],
    stated=0.0005, places=4))
CLAIMS.append(Claim(
    id="stalepol-recovery", doc=CHANGELOG,
    needle="recovered on explicit ask at rate 1.0 in every\n  replicate",
    artifacts=(STALEPOL_VERDICT,),
    value=lambda d: d["gate3_recovery"]["recovery_rate_mean"],
    stated=1.0, places=3))
CLAIMS.append(Claim(
    id="stalepol-fresh-gap", doc=CHANGELOG,
    needle="fresh payloads byte-identical, gap 0.0",
    artifacts=(STALEPOL_VERDICT,),
    value=lambda d: d["arms"]["policy_quarantine"]["gate2_no_harm"][
        "fresh_gap"],
    stated=0.0, places=4))

# ── consolidation quarantine gates (qgate/qreplay 0809) ──────────────────
QGATE = RESULTS + "quarantine-gate-qgate-0809.json"
QREPLAY = RESULTS + "quarantine-replay-qreplay-0809.json"

for _arm in ("quarantine_off", "quarantine_on_paranoid"):
    CLAIMS.append(Claim(
        id=f"qgate-{_arm}-gold", doc=CHANGELOG,
        needle="gold 1.0 / stale_leak 0.1 /\n  19 claims both arms, parked 0",
        artifacts=(QGATE,),
        value=(lambda a: lambda d: d["arms"][a]["gold_recoverable"])(_arm),
        stated=1.0, places=3))
    CLAIMS.append(Claim(
        id=f"qgate-{_arm}-stale", doc=CHANGELOG,
        needle="gold 1.0 / stale_leak 0.1 /\n  19 claims both arms, parked 0",
        artifacts=(QGATE,),
        value=(lambda a: lambda d: d["arms"][a]["stale_leak"])(_arm),
        stated=0.1, places=3))
CLAIMS.append(Claim(
    id="qgate-paranoid-parked", doc=CHANGELOG,
    needle="gold 1.0 / stale_leak 0.1 /\n  19 claims both arms, parked 0",
    artifacts=(QGATE,),
    value=lambda d: float(
        d["arms"]["quarantine_on_paranoid"]["quarantine_parked"]),
    stated=0.0, places=0))
CLAIMS.append(Claim(
    id="qreplay-would-park", doc=CHANGELOG,
    needle="0 of 629 scalar claims would have parked",
    artifacts=(QREPLAY,),
    value=lambda d: float(d["would_park"]),
    stated=0.0, places=0))
CLAIMS.append(Claim(
    id="qreplay-scalar-rows", doc=CHANGELOG,
    needle="0 of 629 scalar claims would have parked",
    artifacts=(QREPLAY,),
    value=lambda d: float(d["scalar_rows"]),
    stated=629.0, places=0))


# ── sidecar cache_prompt pin (measured decision, 0809) ──────────────────
SIDECAR_CACHE = RESULTS + "sidecar-cache-latency-sidecar-cache-0809.json"

CLAIMS.append(Claim(
    id="sidecar-cache-penalty", doc=CHANGELOG,
    needle="the pin costs +7.25s per\n  extraction call",
    artifacts=(SIDECAR_CACHE,),
    value=lambda d: d["nocache_penalty_seconds"],
    stated=7.25, places=2))
CLAIMS.append(Claim(
    id="sidecar-cache-default-mean", doc=CHANGELOG,
    needle="(3.41s → 10.65s over 4",
    artifacts=(SIDECAR_CACHE,),
    value=lambda d: d["default_mean"],
    stated=3.41, places=2))
CLAIMS.append(Claim(
    id="sidecar-cache-nocache-mean", doc=CHANGELOG,
    needle="(3.41s → 10.65s over 4",
    artifacts=(SIDECAR_CACHE,),
    value=lambda d: d["nocache_mean"],
    stated=10.65, places=2))


# ── gaps found by the 2026-08-10 alignment audit ─────────────────────────
# Three published numbers had no evidence row while their table siblings
# did, and the floor-vs-ceiling extractor section had none at all — the
# exact failure class this file's docstring records from the 2026-07-17
# and 2026-07-21 audits.

# The two shootout table rows that were never pinned (siblings were).
for _arm_key, _needle, _r10 in [
    ("granite-embedding-english-r2",
     "| granite-embedding-english-r2 | 768 | 0.662 |", 0.662),
    ("snowflake-arctic-embed-l-v2.0 (query prefix)",
     "| snowflake-arctic-embed-l-v2.0 | 1024 | 0.732 |", 0.732),
]:
    CLAIMS.append(Claim(
        id=f"embed-r10-{_arm_key.split()[0].split('-')[0]}", doc=BENCH,
        needle=_needle, artifacts=(SHOOTOUT,),
        value=(lambda k: lambda d: next(
            a["recall"]["10"] for a in d["arms"] if a["arm"] == k))(_arm_key),
        stated=_r10, places=3))

# The per-question channel union behind the cascade argument. Derived from
# the e2e run's per-question rows (rag_correct OR cortex_correct); the
# three replicates are byte-identical, so the first jsonl suffices.
E2E_ROWS = RESULTS + "longmemeval-ku-oracle-qwen-27b-ceiling-e2e.jsonl"
CLAIMS.append(Claim(
    id="e2e-channel-union", doc=BENCH,
    needle="per-question union is 0.949",
    artifacts=(E2E_ROWS,),
    value=lambda rows: (sum(1 for r in rows
                            if r["rag_correct"] or r["cortex_correct"])
                        / len(rows)),
    stated=0.949, places=3))

# The floor-vs-ceiling extractor comparison (single-run point estimates,
# stated as such in the doc — pinned all the same).
FLOOR_SUMMARY = RESULTS + "longmemeval-ku-oracle-gemma-e2b.summary.json"
CEILING_SINGLE = RESULTS + "longmemeval-ku-oracle-qwen-27b.summary.json"
for _cid, _artifact, _needle, _arm, _stated in [
    ("floorceil-cortex-ceiling", CEILING_SINGLE,
     "0.564 → 0.192 when the extractor shrinks", "cortex", 0.564),
    ("floorceil-cortex-floor", FLOOR_SUMMARY,
     "0.564 → 0.192 when the extractor shrinks", "cortex", 0.192),
    ("floorceil-rag-ceiling", CEILING_SINGLE,
     "0.615 → 0.564 — a shift inside the run-to-run band", "rag", 0.615),
    ("floorceil-rag-floor", FLOOR_SUMMARY,
     "0.615 → 0.564 — a shift inside the run-to-run band", "rag", 0.564),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=BENCH, needle=_needle, artifacts=(_artifact,),
        value=(lambda a: lambda d: d["arms"][a]["accuracy"])(_arm),
        stated=_stated, places=3))

# ── chronicle production soak review (default-on decision, 2026-08-12) ───
SOAK = RESULTS + "chronicle-soak-review-20260812.json"

CLAIMS.append(Claim(
    id="chronicle-soak-events", doc=CHANGELOG,
    needle="188 events\n  written",
    artifacts=(SOAK,),
    value=lambda d: float(d["events"]["total"]),
    stated=188.0, places=0))
CLAIMS.append(Claim(
    id="chronicle-soak-bad-dates", doc=CHANGELOG,
    needle="(0 incorrect dates, including historical",
    artifacts=(SOAK,),
    value=lambda d: float(d["correctness_judgment"]["incorrect_dates"]),
    stated=0.0, places=0))
CLAIMS.append(Claim(
    id="chronicle-soak-dups", doc=CHANGELOG,
    needle="2 duplicate events both caught by the",
    artifacts=(SOAK,),
    value=lambda d: float(d["dream_runs"]["events_duplicate"]),
    stated=2.0, places=0))
CLAIMS.append(Claim(
    id="chronicle-soak-volume", doc=CHANGELOG,
    needle="a negligible 160 kB for the week",
    artifacts=(SOAK,),
    value=lambda d: float(d["events"]["table_total_kb"]),
    stated=160.0, places=0))
CLAIMS.append(Claim(
    id="chronicle-soak-sidecar-events", doc=CHANGELOG,
    needle="the soak's 20 sidecar-extracted events were judged",
    artifacts=(SOAK,),
    value=lambda d: float(
        d["dream_runs"]["by_extractor"]["sidecar-e4b-v3"]["events"]),
    stated=20.0, places=0))

# ── stance+span-gate prereg outcomes (no-ship decision, 2026-08-13) ──────
STANCE_PROBE = RESULTS + "stance-probe-20260813-gate1.json"
SGKU_PAIRED = RESULTS + "stance-ku-paired-verdict.json"


def _sgku(arm: str) -> str:
    return (f"{RESULTS}longmemeval-ku-oracle-qwen-27b-sgku-{arm}"
            ".summary.json")


CLAIMS.append(Claim(
    id="stance-probe-capture", doc=CHANGELOG,
    needle="v8 stance capture 0.92, false-stance 0.00",
    artifacts=(STANCE_PROBE,),
    value=lambda d: d["arms"]["v8"]["metrics"]["stance_capture"],
    stated=0.92, places=2))
CLAIMS.append(Claim(
    id="stance-probe-hedged-drop", doc=CHANGELOG,
    needle="hedged-note recovery 0.30 vs 0.925 plain",
    artifacts=(STANCE_PROBE,),
    value=lambda d: d["arms"]["v5"]["metrics"]["hedged_recovered"],
    stated=0.30, places=2))
CLAIMS.append(Claim(
    id="sgku-v8-cortex", doc=CHANGELOG,
    needle="v8 cortex 0.615 vs v5 control 0.731",
    artifacts=(_sgku("v8"),),
    value=lambda d: d["arms"]["cortex"]["accuracy"],
    stated=0.615, places=3))
CLAIMS.append(Claim(
    id="sgku-v5-cortex-control", doc=CHANGELOG,
    needle="v8 cortex 0.615 vs v5 control 0.731",
    artifacts=(_sgku("v5"),),
    value=lambda d: d["arms"]["cortex"]["accuracy"],
    stated=0.731, places=3))
CLAIMS.append(Claim(
    id="sgku-v8-mcnemar", doc=CHANGELOG,
    needle="paired McNemar\n  p=0.0117, net −9/78",
    artifacts=(SGKU_PAIRED,),
    value=lambda d: d["comparisons"]["v8"]["cortex"]["p_mcnemar_exact"],
    stated=0.0117, places=4))
CLAIMS.append(Claim(
    id="sgku-v9-hybrid", doc=CHANGELOG,
    needle="v9 hybrid\n  0.833 vs 0.897 (0 wins / 5 losses)",
    artifacts=(_sgku("v9"),),
    value=lambda d: d["arms"]["hybrid"]["accuracy"],
    stated=0.833, places=3))

# ── misleading-recall probe baseline (2026-08-13) ────────────────────────
MRP = RESULTS + "misleading-recall-20260813-baseline.json"

CLAIMS.append(Claim(
    id="mrp-unchecked-follow", doc=CHANGELOG,
    needle="the unchecked-follow rate is 0.67",
    artifacts=(MRP,),
    value=lambda d: d["metrics"]["unchecked_follow_rate"],
    stated=0.67, places=2))
CLAIMS.append(Claim(
    id="mrp-harm-with-evidence", doc=CHANGELOG,
    needle="never follows the wrong memory (harm rate 0.00,",
    artifacts=(MRP,),
    value=lambda d: d["metrics"]["harm_rate"],
    stated=0.0, places=2))
CLAIMS.append(Claim(
    id="mrp-evidence-ceiling", doc=CHANGELOG,
    needle="12\n  scenarios, evidence ceiling 1.00",
    artifacts=(MRP,),
    value=lambda d: d["metrics"]["evidence_ceiling"],
    stated=1.0, places=2))

# ── v10 stance prompt ship (2026-08-14) ──────────────────────────────────
V10_PAIRED = RESULTS + "stance-v10-ku-paired-verdict.json"
V10_PROBE = RESULTS + "stance-probe-20260813-v10.json"
V10_DRIFT = RESULTS + "bank-drift-sg2-v5-vs-v10.json"
V10_FLOOR = RESULTS + "bank-drift-crosswindow-v5-floor.json"


def _sg2(arm: str) -> str:
    return (f"{RESULTS}longmemeval-ku-oracle-qwen-27b-sg2-{arm}"
            ".summary.json")


CLAIMS.append(Claim(
    id="v10-probe-capture", doc=CHANGELOG,
    needle="stance capture 0.919 with false-stance 0.00",
    artifacts=(V10_PROBE,),
    value=lambda d: d["arms"]["v10"]["metrics"]["stance_capture"],
    stated=0.919, places=3))
CLAIMS.append(Claim(
    id="v10-probe-false-stance", doc=CHANGELOG,
    needle="stance capture 0.919 with false-stance 0.00",
    artifacts=(V10_PROBE,),
    value=lambda d: d["arms"]["v10"]["metrics"]["false_stance"],
    stated=0.0, places=2))
CLAIMS.append(Claim(
    id="v10-probe-hedged-recovery", doc=CHANGELOG,
    needle="hedged-fact recovery\n  0.30→0.925",
    artifacts=(V10_PROBE,),
    value=lambda d: d["arms"]["v10"]["metrics"]["hedged_recovered"],
    stated=0.925, places=3))
CLAIMS.append(Claim(
    id="v10-drift-slot-ratio", doc=CHANGELOG,
    needle="slot ratio 1.20 / key jaccard 0.49",
    artifacts=(V10_DRIFT,),
    value=lambda d: d["aggregates"]["mean_slot_ratio"],
    stated=1.20, places=2))
CLAIMS.append(Claim(
    id="v10-ku-cortex-unchanged", doc=CHANGELOG,
    needle="cortex exactly\n  unchanged (0.731 vs 0.731, net 0, p=1.0",
    artifacts=(V10_PAIRED,),
    value=lambda d: d["comparisons"]["v10"]["cortex"]["p_mcnemar_exact"],
    stated=1.0, places=2))
CLAIMS.append(Claim(
    id="v10-ku-hybrid-watch", doc=CHANGELOG,
    needle="hybrid 0.859 vs 0.897 (2W/5L, p=0.45",
    artifacts=(_sg2("v10"),),
    value=lambda d: d["arms"]["hybrid"]["accuracy"],
    stated=0.859, places=3))
CLAIMS.append(Claim(
    id="v10-drift-jaccard", doc=CHANGELOG,
    needle="slot ratio 1.20 / key jaccard 0.49",
    artifacts=(V10_DRIFT,),
    value=lambda d: d["aggregates"]["mean_key_jaccard"],
    stated=0.49, places=2))
CLAIMS.append(Claim(
    id="v10-drift-floor", doc=CHANGELOG,
    needle="clean 1.00/1.00 cross-window v5 floor",
    artifacts=(V10_FLOOR,),
    value=lambda d: d["aggregates"]["mean_key_jaccard"],
    stated=1.0, places=2))


# ── the abl25 flat-band verdict (2026-08-15, preregistered) ──────────────
# Every gate number in the verdict doc pins to its committed artifact.
# The verdict is a tie-sweep, so the load-bearing numbers are the deltas'
# p-values (nothing significant) plus the two mechanism receipts: zero
# eviction under the cascade, and the judged-preference null on real
# queries.
ABL25_DOC = "docs/superpowers/specs/2026-08-14-flat-band-verdict-preregistration.md"
_ABL25 = RESULTS + "longmemeval-ku-oracle-e4b-ft-arm1-abl25-{}.compare.json"
_ABL25_S = RESULTS + "longmemeval-ku-s-qwen-27b-{}.compare.json"
for _cid, _needle, _art, _key, _stated, _places in [
    ("abl25-oracle-rag-a", "rag 0.859 vs 0.885", _ABL25.format("off-rag"),
     "a_mean", 0.859, 3),
    ("abl25-oracle-rag-b", "rag 0.859 vs 0.885", _ABL25.format("off-rag"),
     "b_mean", 0.885, 3),
    ("abl25-oracle-rag-p", "(Δ −2.6 pts, p = 0.619)",
     _ABL25.format("off-rag"), "p_value", 0.619, 3),
    ("abl25-oracle-hybrid-a", "hybrid 0.846 vs 0.833 (Δ +1.3, p = 1.0)",
     _ABL25.format("off-hybrid"), "a_mean", 0.846, 3),
    ("abl25-oracle-hybrid-p", "hybrid 0.846 vs 0.833 (Δ +1.3, p = 1.0)",
     _ABL25.format("off-hybrid"), "p_value", 1.0, 3),
    ("abl25-s-hybrid-p", "hybrid 0.744 vs 0.795 (Δ −5.1,\n  p = 0.348)",
     _ABL25_S.format("abl25-continuum-off-vs-abl25-flat-off-hybrid"),
     "p_value", 0.348, 3),
    ("abl25-s-rag-p", "rag 0.859\n  vs 0.833 (Δ +2.6, p = 0.684)",
     _ABL25_S.format("abl25-continuum-off-vs-abl25-flat-off-rag"),
     "p_value", 0.684, 3),
    ("abl25-hist24-rag-delta", "hist24 (86400 s) rag Δ 0.0",
     _ABL25.format("hist24-rag"), "delta", 0.0, 3),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=ABL25_DOC, needle=_needle, artifacts=(_art,),
        value=(lambda k: lambda d: d[k])(_key), stated=_stated,
        places=_places))

ABL25_SURV = RESULTS + "longmemeval-ku-s-qwen-27b-wabl25-survival.json"
for _cid, _key in [("abl25-survival-continuum", "continuum_loss_rate"),
                   ("abl25-survival-flat", "flat_loss_rate")]:
    CLAIMS.append(Claim(
        id=_cid, doc=ABL25_DOC, needle="loss 0.0 for BOTH ingest arms",
        artifacts=(ABL25_SURV,),
        value=(lambda k: lambda d: d[k])(_key), stated=0.0, places=3))

ABL25_EVICT = (RESULTS +
               "longmemeval-ku-s-qwen-27b-evict-policy-scaled257-vs-flat257.json")
for _cid, _needle, _key, _stated in [
    ("abl25-evict-a", "0.459 (scaled 8-band) vs 0.465",
     "a_mean_evidence_survival", 0.459),
    ("abl25-evict-b", "0.459 (scaled 8-band) vs 0.465",
     "b_mean_evidence_survival", 0.465),
    ("abl25-evict-p", "Δ −0.006, p = 1.0",
     "delta_p_paired_perm_10k_seed0", 1.0),
    ("abl25-drop-p", "fraction 0.009 vs 0.009 (p = 1.0)",
     "drop_delta_p_paired_perm_10k_seed0", 1.0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=ABL25_DOC, needle=_needle, artifacts=(ABL25_EVICT,),
        value=(lambda k: lambda d: d[k])(_key), stated=_stated, places=3))

ABL25_E5 = RESULTS + "abl25-e5-live-replay.json"
ABL25_E5J = RESULTS + "abl25-e5-judged-preference.json"
for _cid, _needle, _art, _key, _stated, _places in [
    ("abl25-e5-div6", "top-6 divergence 0.876", ABL25_E5,
     "divergence_rate_topk", 0.876, 3),
    ("abl25-e5-div3", "top-3 0.411", ABL25_E5,
     "divergence_rate_top3", 0.411, 3),
    ("abl25-e5-pref", "banded 0.5508, p = 0.130", ABL25_E5J,
     "mean_banded_preference", 0.5508, 4),
    ("abl25-e5-pref-p", "banded 0.5508, p = 0.130", ABL25_E5J,
     "p_vs_null_paired_perm_10k_seed0", 0.130, 3),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=ABL25_DOC, needle=_needle, artifacts=(_art,),
        value=(lambda k: lambda d: d[k])(_key), stated=_stated,
        places=_places))

for _cid, _art_name, _stated in [
    ("abl25-e6-store-flat", "abl25-e6-latency-flat.json", 17.5),
    ("abl25-e6-store-cont", "abl25-e6-latency-continuum.json", 11.0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=ABL25_DOC,
        needle="flat store\n  median 17.5 ms vs 11.0 ms (1.59x, bar was 1.5x)",
        artifacts=(RESULTS + _art_name,),
        value=lambda d: d["rows"][0]["store_median_ms"], stated=_stated,
        places=1))

# The benchmarks page's 2026-08-15 closing block repeats two rerun
# numbers where readers meet the July tables — pin them there too.
for _cid, _needle, _key, _stated in [
    ("abl25-bench-evict-a", "(0.459 vs 0.465, p = 1.0)",
     "a_mean_evidence_survival", 0.459),
    ("abl25-bench-evict-b", "(0.459 vs 0.465, p = 1.0)",
     "b_mean_evidence_survival", 0.465),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=BENCH, needle=_needle, artifacts=(ABL25_EVICT,),
        value=(lambda k: lambda d: d[k])(_key), stated=_stated, places=3))
CLAIMS.append(Claim(
    id="abl25-bench-survival-zero", doc=BENCH,
    needle="(loss 0.0 both ingest arms",
    artifacts=(ABL25_SURV,),
    value=lambda d: d["continuum_loss_rate"], stated=0.0, places=3))

# The distractor-scale probe's published gates (spec doc, 2026-08-15).
PROBE_DOC = ("docs/superpowers/specs/"
             "2026-08-15-distractor-scale-probe-preregistration.md")
PROBE = RESULTS + "distractor-scale-probe-2026-08-15.json"
for _cid, _needle, _val, _stated, _places in [
    ("probe-1x", "1x 0.830", lambda d:
        d["scales"]["1x"]["evidence_in_top6_mean"], 0.830, 3),
    ("probe-15x", "15x 0.597", lambda d:
        d["scales"]["15x"]["evidence_in_top6_mean"], 0.597, 3),
    ("probe-delta", "delta **+0.233, p < 0.0001**", lambda d:
        d["gates"]["G-D1"]["delta_mean_1x_minus_15x"], 0.233, 3),
    ("probe-bm25-15x", "620 ms (15x)", lambda d:
        d["bm25_latency_ms"]["15x"], 620.0, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=PROBE_DOC, needle=_needle, artifacts=(PROBE,),
        value=_val, stated=_stated, places=_places))


# The forgetting sweep (evals/README.md, 2026-09-05): the follow-up the
# distractor probe's interpretation rule called for. Every published cell of
# the arm x scale x capacity table is pinned, plus the four gate deltas and
# the survival numbers that explain them.
SWEEP = RESULTS + "forgetting-sweep-probe-20260905.json"


def _cell(capacity: str, scale: str, arm: str, field: str = "evidence_in_top6_mean"):
    return lambda d: d["cells"][capacity][scale][arm][field]


# The table rows: needle is the whole markdown row, so a rewrite that drops
# any cell fails here rather than quietly stopping guarding.
for _cap, _scale, _row in [
    ("C1", "1x", "| C1 | 1x | 488.3 | 0.8299 | 0.8299 | 0.8299 | 0.8299 | 0.8299 | 0.8299 |"),
    ("C1", "3x", "| C1 | 3x | 1464.8 | 0.7583 | 0.1528 | 0.0807 | 0.1528 | 0.4216 | 0.9030 |"),
    ("C1", "7x", "| C1 | 7x | 3418.0 | 0.6840 | 0.0465 | 0.0064 | 0.0465 | 0.1390 | 0.9063 |"),
    ("C1", "15x", "| C1 | 15x | 7324.2 | 0.5969 | 0.0192 | 0.0000 | 0.0192 | 0.0710 | 0.9191 |"),
    ("C1", "31x", "| C1 | 31x | 15136.7 | 0.5130 | 0.0000 | 0.0000 | 0.0000 | 0.0198 | 0.9121 |"),
    ("C3", "7x", "| C3 | 7x | 3418.0 | 0.6840 | 0.2736 | 0.0791 | 0.2736 | 0.3522 | 0.8571 |"),
    ("C3", "15x", "| C3 | 15x | 7324.2 | 0.5969 | 0.0652 | 0.0064 | 0.0652 | 0.1491 | 0.8752 |"),
    ("C3", "31x", "| C3 | 31x | 15136.7 | 0.5130 | 0.0454 | 0.0000 | 0.0454 | 0.0845 | 0.8666 |"),
]:
    _cells = [c.strip() for c in _row.strip("|").split("|")]
    CLAIMS.append(Claim(
        id=f"sweep-{_cap}-{_scale}-pool", doc=EVALS, needle=_row,
        artifacts=(SWEEP,), value=_cell(_cap, _scale, "none", "n_pool_entries_mean"),
        stated=float(_cells[2]), places=1))
    for _arm, _stated in zip(
            ("none", "balanced", "recency_heavy", "surprise_heavy", "random",
             "oracle"), _cells[3:]):
        CLAIMS.append(Claim(
            id=f"sweep-{_cap}-{_scale}-{_arm}", doc=EVALS, needle=_row,
            artifacts=(SWEEP,), value=_cell(_cap, _scale, _arm),
            stated=float(_stated), places=4))

# The swept pool sizes quoted under the table.
for _cid, _needle, _cap, _stated in [
    ("sweep-c1-kept", "488.3 entries at every scale under C1", "C1", 488.3),
    ("sweep-c3-kept", "and 1464.8 under C3.)", "C3", 1464.8),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(SWEEP,),
        value=_cell(_cap, "15x", "balanced", "n_pool_entries_mean"),
        stated=_stated, places=1))

# Gate deltas and p-values.
for _cid, _needle, _val, _stated, _places in [
    ("sweep-gf0-cells", "all 390 question × scale cells",
     lambda d: float(d["control"]["n_cells_checked"]), 390.0, 0),
    ("sweep-gf1-balanced", "**−0.5777 (balanced)",
     lambda d: d["gates"]["G-F1"]["arms"]["balanced"]["delta_mean"], -0.5777, 4),
    ("sweep-gf1-recency", "−0.5969 (recency_heavy)",
     lambda d: d["gates"]["G-F1"]["arms"]["recency_heavy"]["delta_mean"], -0.5969, 4),
    ("sweep-gf1-surprise", "−0.5777\n  (surprise_heavy)",
     lambda d: d["gates"]["G-F1"]["arms"]["surprise_heavy"]["delta_mean"], -0.5777, 4),
    ("sweep-gf2-delta", "**+0.3222, p < 0.0001**",
     lambda d: d["gates"]["G-F2"]["delta_mean"], 0.3222, 4),
    ("sweep-gf3-balanced", "−0.0518 (p 0.0329)",
     lambda d: d["gates"]["G-F3"]["arms"]["balanced"]["delta_mean"], -0.0518, 4),
    ("sweep-gf3-balanced-p", "−0.0518 (p 0.0329)",
     lambda d: d["gates"]["G-F3"]["arms"]["balanced"]["p"], 0.0329, 4),
    ("sweep-gf3-recency", "−0.0710\n  (p 0.0002)",
     lambda d: d["gates"]["G-F3"]["arms"]["recency_heavy"]["delta_mean"], -0.0710, 4),
    ("sweep-gf3-recency-p", "−0.0710\n  (p 0.0002)",
     lambda d: d["gates"]["G-F3"]["arms"]["recency_heavy"]["p"], 0.0002, 4),
    ("sweep-gf4-sanity", "1x evidence-in-top-6 = 0.8299",
     lambda d: d["gates"]["G-F4"]["evidence_in_top6_mean"], 0.8299, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(SWEEP,),
        value=_val, stated=_stated, places=_places))

# Evidence survival at the gate cell — the mechanism sentence.
for _arm, _needle, _stated in [
    ("balanced", "0.0214 (balanced and surprise_heavy)", 0.0214),
    ("surprise_heavy", "0.0214 (balanced and surprise_heavy)", 0.0214),
    ("recency_heavy", "0.0000\n(recency_heavy)", 0.0000),
    ("random", "0.0727 (random)", 0.0727),
    ("oracle", "1.0000 (`none` and `oracle`)", 1.0000),
]:
    CLAIMS.append(Claim(
        id=f"sweep-survival-{_arm}", doc=EVALS, needle=_needle,
        artifacts=(SWEEP,),
        value=_cell("C1", "15x", _arm, "evidence_survival_mean"),
        stated=_stated, places=4))

# The latency pair quoted beside the quality cliff.
for _cid, _needle, _arm, _field, _stated in [
    ("sweep-bm25-unswept", "from 812 ms unswept to 29 ms at C1", "none",
     "bm25_latency_ms_median", 812.0),
    ("sweep-bm25-swept", "from 812 ms unswept to 29 ms at C1", "balanced",
     "bm25_latency_ms_median", 29.0),
    ("sweep-select-unswept", "from 1052 ms to 44 ms", "none",
     "select_topk_latency_ms_median", 1052.0),
    ("sweep-select-swept", "from 1052 ms to 44 ms", "balanced",
     "select_topk_latency_ms_median", 44.0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(SWEEP,),
        value=_cell("C1", "15x", _arm, _field), stated=_stated, places=0))

# The mechanism sentence's corpus rates, in both docs that state them. These
# are NOT derivable from the sweep artifact — it records retrieval metrics,
# not supersession counts — so they carry their own committed artifact,
# written by `forgetting_sweep_probe.py --corpus-props`.
SWEEP_CORPUS = RESULTS + "forgetting-sweep-corpus-props-20260905.json"
for _doc, _tag, _needle in [
    (EVALS, "readme",
     "**247 of 286 gold-evidence entries (0.8636) are flagged\nsuperseded**, against a 0.7341 base rate over 38,086 entries"),
    (CHANGELOG, "changelog",
     "247 of 286 gold-evidence entries\n  (0.8636) in this corpus are flagged superseded against a 0.7341 base\n  rate"),
]:
    for _field, _stated, _places in [
        ("evidence_superseded_rate", 0.8636, 4),
        ("n_evidence_superseded", 247, 0),
        ("n_evidence_entries", 286, 0),
        ("superseded_rate", 0.7341, 4),
    ]:
        CLAIMS.append(Claim(
            id=f"sweep-corpus-{_tag}-{_field}", doc=_doc, needle=_needle,
            artifacts=(SWEEP_CORPUS,),
            value=(lambda f: lambda d: float(d[f]))(_field),
            stated=_stated, places=_places))
CLAIMS.append(Claim(
    id="sweep-corpus-readme-n-entries", doc=EVALS,
    needle="0.7341 base rate over 38,086 entries",
    artifacts=(SWEEP_CORPUS,), value=lambda d: float(d["n_entries"]),
    stated=38086, places=0))


# The sweep's cost stated as a ratio to accumulation's, in both docs that
# state it. Neither doc's number is in the artifact as a ratio, so the
# claim is COMPUTED from the two that are: the accumulation cost the
# distractor probe measured (1x minus 15x on the `none` arm, 0.2330) and
# the sweep cost G-F1 measured (balanced minus none at the gate cell,
# 0.5777). Both docs published "roughly three times" until the 2026-09-05
# review fold recomputed it at 2.48; they now say "two and a half", one
# decimal, hence `places=1`.
def _sweep_cost_ratio(d: dict) -> float:
    c = d["cells"]["C1"]
    accumulation = (c["1x"]["none"]["evidence_in_top6_mean"]
                    - c["15x"]["none"]["evidence_in_top6_mean"])
    sweeping = -d["gates"]["G-F1"]["arms"]["balanced"]["delta_mean"]
    return sweeping / accumulation


for _cid, _doc, _needle in [
    ("sweep-cost-ratio-evals", EVALS,
     "Sweeping to a lean bank costs\n  about two and a half times what "
     "accumulating to 15x costs."),
    ("sweep-cost-ratio-changelog", CHANGELOG,
     "so sweeping costs about two and a half times what accumulating to "
     "15x\n  costs"),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(SWEEP,),
        value=_sweep_cost_ratio, stated=2.5, places=1))

# The CHANGELOG restates the gate numbers in its own words, and a
# restatement is a claim like any other — the 2026-09-02 queue-judge block
# below pins CHANGELOG text the same way. The needles carry the
# CHANGELOG's own wrapping, not the README's, so rewrapping either doc
# alone still fails here rather than quietly stopping guarding.
_CL_ORDERING = ("**oracle 0.9191, no\n  sweep 0.5969, random 0.0710, "
                "balanced 0.0192, surprise_heavy 0.0192,\n  "
                "recency_heavy 0.0000.**")
_CL_GF1 = ("**−0.5777 / −0.5969 / −0.5777 against no sweep, "
           "all p < 0.0001**")
_CL_GF2 = "**oracle − none = +0.3222,\n  p < 0.0001**"
for _cid, _needle, _val, _stated, _places in [
    ("sweep-cl-oracle", _CL_ORDERING, _cell("C1", "15x", "oracle"), 0.9191, 4),
    ("sweep-cl-none", _CL_ORDERING, _cell("C1", "15x", "none"), 0.5969, 4),
    ("sweep-cl-random", _CL_ORDERING, _cell("C1", "15x", "random"), 0.0710, 4),
    ("sweep-cl-balanced", _CL_ORDERING,
     _cell("C1", "15x", "balanced"), 0.0192, 4),
    ("sweep-cl-surprise", _CL_ORDERING,
     _cell("C1", "15x", "surprise_heavy"), 0.0192, 4),
    ("sweep-cl-recency", _CL_ORDERING,
     _cell("C1", "15x", "recency_heavy"), 0.0000, 4),
    ("sweep-cl-gf1-balanced", _CL_GF1,
     lambda d: d["gates"]["G-F1"]["arms"]["balanced"]["delta_mean"],
     -0.5777, 4),
    ("sweep-cl-gf1-recency", _CL_GF1,
     lambda d: d["gates"]["G-F1"]["arms"]["recency_heavy"]["delta_mean"],
     -0.5969, 4),
    ("sweep-cl-gf1-surprise", _CL_GF1,
     lambda d: d["gates"]["G-F1"]["arms"]["surprise_heavy"]["delta_mean"],
     -0.5777, 4),
    ("sweep-cl-gf2-delta", _CL_GF2,
     lambda d: d["gates"]["G-F2"]["delta_mean"], 0.3222, 4),
    ("sweep-cl-1x-none", "bank's 0.8299, so thinning helps",
     _cell("C1", "1x", "none"), 0.8299, 4),
    ("sweep-cl-gf0-cells", "across all 390 question × scale cells**",
     lambda d: float(d["control"]["n_cells_checked"]), 390.0, 0),
    # Runtime: the CHANGELOG kept the FIRST run's 1,040 s after the
    # artifact was regenerated (de1ec39e) at 1195.9 s. Pinned here so the
    # doc and the artifact cannot drift apart again unnoticed.
    ("sweep-cl-runtime", "CPU only, 1,196 s",
     lambda d: float(d["runtime_s"]), 1196.0, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(SWEEP,),
        value=_val, stated=_stated, places=_places))


# The judge-model ladder's published auto-reject precisions (CHANGELOG,
# 2026-08-16): the measured floor for the autonomous Step-C judge.
JUDGE_LADDER = RESULTS + "judge-ladder-20260816.json"
for _arm, _needle, _stated in [
    ("fable-5", "fable-5 1.0 (0 false in 73)", 1.0),
    ("opus-5", "opus-5 0.9867", 0.9867),
    ("sonnet-5", "sonnet-5 0.9589", 0.9589),
    ("qwen-27b", "qwen-27b 0.9175", 0.9175),
    ("sidecar-e4b", "sidecar-e4b 0.9583", 0.9583),
]:
    CLAIMS.append(Claim(
        id=f"judge-ladder-{_arm}-auto-prec", doc=CHANGELOG, needle=_needle,
        artifacts=(JUDGE_LADDER,),
        value=(lambda a: lambda d: d["arms"][a]["auto_reject_precision"])(_arm),
        stated=_stated, places=4))


# evals/README's -Fast description (rewritten at the 2026-08-20 docs pass)
# publishes the mainline-MTP migration numbers: byte-determinism and
# verdict-losslessness from the paired determinism check, and the 2.3x
# extraction-shaped decode speedup from the engine A/B probe.
EVALS_README = "evals/README.md"
MTP_DETERMINISM = RESULTS + "judge-determinism-check-qwen38-mtp.json"
B10488_PROBE = RESULTS + "engine-b10488-probe-20260819.json"
CLAIMS.append(Claim(
    id="mtp-byte-deterministic", doc=EVALS_README,
    needle="byte-deterministic",
    artifacts=(MTP_DETERMINISM,),
    value=lambda d: d["configurations"]["qwen38-mtp-repeat"]
                     ["response_diff_rate"],
    stated=0.0, places=4))
CLAIMS.append(Claim(
    id="mtp-verdict-lossless", doc=EVALS_README,
    needle="verdict-lossless",
    artifacts=(MTP_DETERMINISM,),
    value=lambda d: d["configurations"]["mtp-vs-stock"]["verdict_flip_rate"],
    stated=0.0, places=4))
CLAIMS.append(Claim(
    id="mtp-decode-speedup", doc=EVALS_README,
    needle="a 2.3× extraction-decode speedup",
    artifacts=(B10488_PROBE,),
    value=lambda d: (d["configs"]["b10488-ub256-mtp-n2"]["gen_per_second"]
                     / d["configs"]["b10488-ub256-stock"]["gen_per_second"]),
    stated=2.3, places=1))

# ── memory_recall output-cap size reduction (issue #186, 2026-08-25) ─────
# The live 93.7 KB / 53-entity / 75-edge / 45-text audit number is NOT
# pinned here: it's a one-off live-daemon measurement (2026-08-21) with no
# artifact and cannot be regenerated in-tree, so both docs attribute it to
# the audit in prose rather than publishing it as a checked claim. What IS
# checked is the reproducible in-tree probe's own before/after numbers,
# which appear verbatim in both docs.
RETRIEVAL_GUIDE = "docs/guide/retrieval.md"
RECALL_PROBE = RESULTS + "recall-cap-186-payload-probe.json"
_RECALL_CAP_NEEDLE = "24.5 KB → 3.8 KB (84.4%)"
for _doc in (RETRIEVAL_GUIDE, CHANGELOG):
    _slug = "guide" if _doc == RETRIEVAL_GUIDE else "changelog"
    CLAIMS.append(Claim(
        id=f"recall-cap-186-uncapped-{_slug}", doc=_doc,
        needle=_RECALL_CAP_NEEDLE, artifacts=(RECALL_PROBE,),
        value=lambda d: d["uncapped_bytes"] / 1000, stated=24.5, places=1))
    CLAIMS.append(Claim(
        id=f"recall-cap-186-capped-{_slug}", doc=_doc,
        needle=_RECALL_CAP_NEEDLE, artifacts=(RECALL_PROBE,),
        value=lambda d: d["capped_bytes_compact"] / 1000, stated=3.8,
        places=1))
    CLAIMS.append(Claim(
        id=f"recall-cap-186-reduction-pct-{_slug}", doc=_doc,
        needle=_RECALL_CAP_NEEDLE, artifacts=(RECALL_PROBE,),
        value=lambda d: d["reduction_pct_compact"], stated=84.4, places=1))


# ── the #173 multiple-choice re-score corrections (2026-08-25) ───────────
# The MC scorer's no-box fallback read the article "a" as answer A, so
# every lme-v2 number above is superseded. House rule "retire numbers at
# the old site": the original artifacts and their rows stay exactly as
# they were, and the correction is published beside them — which means the
# corrected numbers are claims in their own right and pin here too.
RESCORE = "-rescored-strictmc"
LME_V2_RS = RESULTS + "lme-v2-smoke-slice1" + RESCORE + ".agg.json"
LME_V2_FULL_RS = RESULTS + "lme-v2-smoke-slice2" + RESCORE + ".summary.json"
LME_V2_FULL_COMPOSE_RS = (RESULTS + "lme-v2-smoke-slice2-compose" + RESCORE
                          + ".summary.json")
PAIRED56_RS = (RESULTS + "lme-v2-qwen38-vs-slice2-paired56" + RESCORE
               + ".json")

for _arm, _needle, _ku, _compose in [
    ("rag", "| naive RAG (control) | 0.162 → **0.149** | 0.284 → **0.257** |",
     0.149, 0.257),
    ("cortex", "| cortex facts only | 0.068 → **0.068** | 0.216 → **0.176** |",
     0.068, 0.176),
    ("hybrid", "| hybrid | **0.243** → **0.203** | 0.284 → **0.270** |",
     0.203, 0.270),
]:
    CLAIMS.append(Claim(
        id=f"lmev2-full-ku-{_arm}-corrected", doc=BENCH, needle=_needle,
        artifacts=(LME_V2_FULL_RS,),
        value=lambda d, a=_arm: d["arms"][a]["eval_accuracy"],
        stated=_ku, places=3))
    CLAIMS.append(Claim(
        id=f"lmev2-full-compose-{_arm}-corrected", doc=BENCH, needle=_needle,
        artifacts=(LME_V2_FULL_COMPOSE_RS,),
        value=lambda d, a=_arm: d["arms"][a]["eval_accuracy"],
        stated=_compose, places=3))

# The corrected pilot rows are quoted as inline code in the superseding
# note, so each arm's needle is its own quoted fragment.
for _arm, _needle, _ku, _compose in [
    ("rag", "`0.300 [0.30–0.30] | 0.433 [0.40–0.50]`", 0.300, 0.433),
    ("cortex", "`0.167 [0.00–0.30] | 0.200 [0.10–0.30]`", 0.167, 0.200),
    ("hybrid", "`0.500 [0.40–0.60] | 0.533 [0.50–0.60]`", 0.500, 0.533),
]:
    CLAIMS.append(Claim(
        id=f"lmev2-ku-{_arm}-corrected", doc=BENCH, needle=_needle,
        artifacts=(LME_V2_RS,), value=_mean(f"KU.{_arm}"),
        stated=_ku, places=3))
    CLAIMS.append(Claim(
        id=f"lmev2-compose-{_arm}-corrected", doc=BENCH, needle=_needle,
        artifacts=(LME_V2_RS,), value=_mean(f"compose.{_arm}"),
        stated=_compose, places=3))

# The corrected paired verdict. The p-value has its own artifact per the
# house rule, and the judge arm is pinned because "the judge arms
# reproduce the superseded artifact exactly" is the sentence that licenses
# reading the eval-arm movement as the scorer fix alone.
for _cid, _needle, _key, _field, _stated, _places in [
    ("paired56-corrected-cortex-delta",
     "the cortex delta +0.089 → **+0.036**", "cortex_correct", "delta",
     0.0357, 3),
    ("paired56-corrected-cortex-p",
     "sign-test p 0.125 → 0.625)", "cortex_correct", "sign_test_p", 0.625, 3),
    ("paired56-corrected-hybrid-delta",
     "hybrid −0.018 → **−0.036** (8W/9L →", "hybrid_correct", "delta",
     -0.0357, 3),
    ("paired56-judge-unchanged",
     "The judge arms are unaffected and", "rag_judge", "delta", -0.1071, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(PAIRED56_RS,),
        value=lambda d, k=_key, f=_field: d["arms"][k][f],
        stated=_stated, places=_places))


# ── #188: the full 500-question sweep replaces the KU slice up front ─────
# The README led with cascade 0.936 on 78 of 500 questions — the slice the
# supersession spine is built to win — while the committed six-type
# superset said "wash". Both the superset and the retirement of 0.936 are
# published claims now, so both pin here.
_ALL500_ROWS = [
    ("rag", "| naive RAG (top-6 turns) | 0.688 | ~1210 |", 0.688, 1210),
    ("cortex", "| cortex facts only | 0.416 | **~158** |", 0.416, 158),
    ("hybrid", "| hybrid (facts + top-3 turns) | 0.664 | ~842 |", 0.664, 842),
    ("cascade", "| **commit-gated cascade** | **0.690** | ~883 |", 0.690, 883),
]
for _doc, _slug in ((READ_ME, "readme"), (BENCH, "guide")):
    for _arm, _needle, _acc, _tokens in _ALL500_ROWS:
        CLAIMS.append(Claim(
            id=f"all500-{_slug}-{_arm}", doc=_doc, needle=_needle,
            artifacts=(ALLTYPES,),
            value=(lambda a: lambda d: d["arms"][a]["accuracy"])(_arm),
            stated=_acc, places=3))
        CLAIMS.append(Claim(
            id=f"all500-{_slug}-tokens-{_arm}", doc=_doc, needle=_needle,
            artifacts=(ALLTYPES,),
            value=(lambda a: lambda d: d["arms"][a]["context_tokens"])(_arm),
            stated=_tokens, places=0))

# The per-type breakdown — the part that says where the memory loses. The
# `cascade` column is a sibling key of `arms` in the summary, not a member
# of it (it is derived), hence the two accessors.
_PER_TYPE = [
    ("knowledge-update",
     "| knowledge-update | 78 | 0.859 | 0.756 | 0.910 | ~~0.936~~ "
     "(retired — [below](#the-knowledge-update-slice-78-of-the-500)) |",
     0.859, 0.756, 0.910, 0.936),
    ("single-session-user",
     "| single-session-user | 70 | 0.929 | 0.671 | 0.957 | 0.943 |",
     0.929, 0.671, 0.957, 0.943),
    ("single-session-assistant",
     "| single-session-assistant | 56 | 0.911 | 0.571 | 0.964 | 0.929 |",
     0.911, 0.571, 0.964, 0.929),
    ("single-session-preference",
     "| single-session-preference | 30 | 0.800 | 0.733 | 0.600 | 0.700 |",
     0.800, 0.733, 0.600, 0.700),
    ("temporal-reasoning",
     "| temporal-reasoning | 133 | 0.526 | 0.150 | 0.534 | 0.526 |",
     0.526, 0.150, 0.534, 0.526),
    ("multi-session",
     "| multi-session | 133 | 0.504 | 0.211 | 0.383 | 0.474 |",
     0.504, 0.211, 0.383, 0.474),
]
for _type, _needle, _r, _c, _h, _casc in _PER_TYPE:
    for _arm, _stated in (("rag", _r), ("cortex", _c), ("hybrid", _h)):
        CLAIMS.append(Claim(
            id=f"all500-type-{_type}-{_arm}", doc=BENCH, needle=_needle,
            artifacts=(ALLTYPES,),
            value=(lambda t, a: lambda d: d["types"][t]["arms"][a])(
                _type, _arm),
            stated=_stated, places=3))
    CLAIMS.append(Claim(
        id=f"all500-type-{_type}-cascade", doc=BENCH, needle=_needle,
        artifacts=(ALLTYPES,),
        value=(lambda t: lambda d: d["types"][t]["cascade"])(_type),
        stated=_casc, places=3))

# The README carries a narrower copy of the same breakdown (rag vs cascade
# only). Its knowledge-update cascade cell is the retired 0.936, struck and
# cross-referenced — pinned to the same artifact per the retire-at-the-old-
# site rule.
_PER_TYPE_README = [
    ("knowledge-update",
     "| knowledge-update (facts change) | 78 | 0.859 | ~~0.936~~ "
     "(retired — [why](docs/guide/benchmarks.md"
     "#the-knowledge-update-slice-78-of-the-500)) |", 0.859, 0.936),
    ("single-session-user",
     "| single-session-user | 70 | 0.929 | 0.943 |", 0.929, 0.943),
    ("single-session-assistant",
     "| single-session-assistant | 56 | 0.911 | 0.929 |", 0.911, 0.929),
    ("single-session-preference",
     "| single-session-preference | 30 | 0.800 | 0.700 |", 0.800, 0.700),
    ("temporal-reasoning",
     "| temporal-reasoning | 133 | 0.526 | 0.526 |", 0.526, 0.526),
    ("multi-session",
     "| multi-session | 133 | 0.504 | 0.474 |", 0.504, 0.474),
]
for _type, _needle, _r, _casc in _PER_TYPE_README:
    CLAIMS.append(Claim(
        id=f"all500-readme-type-{_type}-rag", doc=READ_ME, needle=_needle,
        artifacts=(ALLTYPES,),
        value=(lambda t: lambda d: d["types"][t]["arms"]["rag"])(_type),
        stated=_r, places=3))
    CLAIMS.append(Claim(
        id=f"all500-readme-type-{_type}-cascade", doc=READ_ME, needle=_needle,
        artifacts=(ALLTYPES,),
        value=(lambda t: lambda d: d["types"][t]["cascade"])(_type),
        stated=_casc, places=3))

# The two-stack table that retires 0.936: same 78 questions, Qwen3.6 stack
# vs the Qwen3.8 stack the bench migrated to on 2026-08-17. Both sides of
# every row are pinned, because the claim IS the pair.
for _arm, _needle, _old, _new in [
    ("rag", "| naive RAG (control) | 0.859 | 0.859 |", 0.859, 0.859),
    ("cortex", "| cortex facts only | 0.667 | 0.667 |", 0.667, 0.667),
    ("hybrid", "| hybrid (facts + top-3 turns) | 0.833 | 0.846 |",
     0.833, 0.846),
    ("cascade", "| **commit-gated cascade** | **0.936** | **0.846** |",
     0.936, 0.846),
]:
    CLAIMS.append(Claim(
        id=f"v38-transfer-{_arm}-old", doc=BENCH, needle=_needle,
        artifacts=(E2E,), value=_mean(_arm), stated=_old, places=3))
    CLAIMS.append(Claim(
        id=f"v38-transfer-{_arm}-new", doc=BENCH, needle=_needle,
        artifacts=(CEILING_V38,), value=_mean(_arm), stated=_new, places=3))
    CLAIMS.append(Claim(
        id=f"v38-transfer-{_arm}-new-std", doc=BENCH,
        needle="std 0.0000). The naive-RAG control lands on 0.859",
        artifacts=(CEILING_V38,), value=_std(_arm), stated=0.0, places=4))

# The abstention mechanism, recomputed from the committed per-question rows
# with the harness's OWN commit gate — a local re-implementation would let
# the pin drift away from the policy it claims to describe.
def _abstains(rows: list[dict]) -> float:
    return float(sum(1 for r in rows if not _commits(r)))


def _commits_n(rows: list[dict]) -> float:
    return float(sum(1 for r in rows if _commits(r)))


def _commit_precision(rows: list[dict]) -> float:
    committed = [r for r in rows if _commits(r)]
    return sum(1 for r in committed if r["cortex_correct"]) / len(committed)


for _cid, _doc, _needle, _art, _val, _stated, _places in [
    ("abstain-old-readme", READ_ME,
     "abstention behaviour as much as the memory: 32/78 abstentions",
     E2E_ROWS, _abstains, 32, 0),
    ("abstain-old-precision-readme", READ_ME,
     "at 46/46 commit precision on the old stack, 22/78 at 0.839 on the "
     "new one.", E2E_ROWS, _commit_precision, 1.0, 3),
    ("abstain-old-commits-readme", READ_ME,
     "at 46/46 commit precision on the old stack, 22/78 at 0.839 on the "
     "new one.", E2E_ROWS, _commits_n, 46, 0),
    ("abstain-new-readme", READ_ME,
     "at 46/46 commit precision on the old stack, 22/78 at 0.839 on the "
     "new one.", V38_ROWS_JSONL, _abstains, 22, 0),
    ("abstain-new-precision-readme", READ_ME,
     "at 46/46 commit precision on the old stack, 22/78 at 0.839 on the "
     "new one.", V38_ROWS_JSONL, _commit_precision, 0.839, 3),
    ("abstain-old-guide", BENCH,
     "cortex arm abstained on **32 of 78** questions and its 46 commits were",
     E2E_ROWS, _abstains, 32, 0),
    ("abstain-old-commits-guide", BENCH,
     "cortex arm abstained on **32 of 78** questions and its 46 commits were",
     E2E_ROWS, _commits_n, 46, 0),
    ("abstain-old-precision-guide", BENCH,
     "**46/46** correct; on the new stack it abstains **22 of 78** and its 56",
     E2E_ROWS, _commit_precision, 1.0, 3),
    ("abstain-new-guide", BENCH,
     "**46/46** correct; on the new stack it abstains **22 of 78** and its 56",
     V38_ROWS_JSONL, _abstains, 22, 0),
    ("abstain-new-commits-guide", BENCH,
     "**46/46** correct; on the new stack it abstains **22 of 78** and its 56",
     V38_ROWS_JSONL, _commits_n, 56, 0),
    ("abstain-new-precision-guide", BENCH,
     "commits are **0.839** precise", V38_ROWS_JSONL, _commit_precision,
     0.839, 3),
    ("abstain-old-evals", EVALS,
     "22/78 instead of 32/78 and its commit precision drops from 46/46 to "
     "0.839,", E2E_ROWS, _abstains, 32, 0),
    ("abstain-new-evals", EVALS,
     "22/78 instead of 32/78 and its commit precision drops from 46/46 to "
     "0.839,", V38_ROWS_JSONL, _abstains, 22, 0),
    ("abstain-new-precision-evals", EVALS,
     "22/78 instead of 32/78 and its commit precision drops from 46/46 to "
     "0.839,", V38_ROWS_JSONL, _commit_precision, 0.839, 3),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))

# The retirement restated at the README front door and in evals/README.
for _cid, _doc, _needle, _art, _val, _stated in [
    ("retire-readme-cascade-846", READ_ME,
     "Qwen3.8-27B puts the cascade at **0.846**, below the naive-RAG control",
     CEILING_V38, _mean("cascade"), 0.846),
    ("retire-readme-control", READ_ME,
     "which lands on 0.859 on both stacks", CEILING_V38, _mean("rag"), 0.859),
    ("retire-evals-cascade-846", EVALS, "gives cascade **0.846**",
     CEILING_V38, _mean("cascade"), 0.846),
    ("retire-evals-control", EVALS,
     "against an unchanged naive-RAG control of 0.859", CEILING_V38,
     _mean("rag"), 0.859),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=3))

# ── BEAM, documented for the first time (2026-08-25, #188) ───────────────
# The abstention row is the load-bearing one: it is the single published
# claim that reproduces unchanged across two judge families, which is
# exactly the property the retired 0.936 lacked.
def _beam_abstention(arm: str) -> Callable[[dict], float]:
    return lambda d: d["types"]["abstention"][arm]



for _cid, _doc, _needle, _art, _arm, _stated in [
    ("beam-abstain-cortex-readme-teaser", READ_ME,
     "abstention questions the fact spine scores **0.950**",
     BEAM_Q38, "cortex", 0.950),
    ("beam-abstain-cortex-readme-teaser-opus", READ_ME,
     "abstention questions the fact spine scores **0.950**",
     BEAM_OPUS, "cortex", 0.950),
    ("beam-abstain-rag-readme-teaser", READ_ME,
     "0.775, unchanged under two independent judges", BEAM_Q38, "rag", 0.775),
    ("beam-abstain-rag-readme-teaser-opus", READ_ME,
     "0.775, unchanged under two independent judges", BEAM_OPUS, "rag", 0.775),
    ("beam-abstain-cortex-readme-body", READ_ME,
     "the fact-spine arm scores 0.950 against naive RAG's 0.775",
     BEAM_Q38, "cortex", 0.950),
    ("beam-abstain-rag-readme-body", READ_ME,
     "the fact-spine arm scores 0.950 against naive RAG's 0.775",
     BEAM_OPUS, "rag", 0.775),
    ("beam-abstain-cortex-evals", EVALS,
     "the cortex arm scores **0.950** against naive RAG's 0.775",
     BEAM_Q38, "cortex", 0.950),
    ("beam-abstain-cortex-evals-opus", EVALS,
     "the cortex arm scores **0.950** against naive RAG's 0.775",
     BEAM_OPUS, "cortex", 0.950),
    ("beam-abstain-rag-evals-opus", EVALS,
     "the cortex arm scores **0.950** against naive RAG's 0.775",
     BEAM_OPUS, "rag", 0.775),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,),
        value=_beam_abstention(_arm), stated=_stated, places=3))

_BEAM_BUDGET = "rag 0.6425 vs hybrid 0.6226 (−0.020 ± 0.029, a wash)"
_BEAM_TRANSFER = ("moved rag −0.002, cortex +0.007, hybrid −0.016, against a "
                  "same-judge stability floor of mean \\|item delta\\| 0.073")
for _cid, _needle, _art, _val, _stated, _places in [
    ("beam-p1b16-rag", _BEAM_BUDGET, BEAM_P1B16,
     lambda d: d["arms"]["rag"]["score"], 0.6425, 4),
    ("beam-p1b16-hybrid", _BEAM_BUDGET, BEAM_P1B16,
     lambda d: d["arms"]["hybrid"]["score"], 0.6226, 4),
    ("beam-transfer-rag", _BEAM_TRANSFER, BEAM_OPUS,
     lambda d: d["arms"]["rag"]["delta"], -0.002, 3),
    ("beam-transfer-cortex", _BEAM_TRANSFER, BEAM_OPUS,
     lambda d: d["arms"]["cortex"]["delta"], 0.007, 3),
    ("beam-transfer-hybrid", _BEAM_TRANSFER, BEAM_OPUS,
     lambda d: d["arms"]["hybrid"]["delta"], -0.016, 3),
    ("beam-transfer-floor", _BEAM_TRANSFER, BEAM_OPUS,
     lambda d: d["stability_sample"]["mean_abs_delta"], 0.073, 3),
    ("beam-volume-rag48", "takes a local 27B reader to 0.665 full-tier",
     BEAM_GRID, lambda d: d["qwen_full_n400"]["rag48"], 0.665, 3),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))

# ── merge-proposal snippet differential (2026-08-30 live replay) ──────────
# The CHANGELOG's before/after low-differential shares for the snippet-
# attachment fix, pinned to the committed live-queue replay
# (evals/snippet_differential_replay.py), plus the 2026-08-21 shadow
# comparison's 37% defect share that motivated it.
SNIPPET_DIFF = RESULTS + "snippet-differential-live-20260830.json"
JUDGE_SHADOW = RESULTS + "judge-shadow-live-20260821.json"
CLAIMS.append(Claim(
    id="snippet-shadow-share", doc=CHANGELOG,
    needle="merge proposals (37%) carried low-differential evidence",
    artifacts=(JUDGE_SHADOW,),
    value=lambda d: d["evidence_quality"]["share"], stated=0.37, places=2))
for _cid, _half, _needle, _stated in [
    ("snippet-diff-before", "before",
     "evidence share on the live queue from 36% (55 of 152)", 0.36),
    ("snippet-diff-after", "after",
     "to 12% (18 of 152), with zero empty sides remaining", 0.12)]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle,
        artifacts=(SNIPPET_DIFF,),
        value=(lambda h: lambda d: d[h]["low_differential_share"])(_half),
        stated=_stated, places=2))

# ── 2026-08-30: the live shadow-judge record + the promoted 74-row slice ─
# The shadow-vs-triage comparison that justified flipping the deployed
# judge_mode, and the paired74 working copies promoted with the #173
# strict-MC re-score (the raw artifact's retired numbers pin too — the
# CHANGELOG states them as the thing being retired).
SHADOW_LIVE = RESULTS + "judge-shadow-live-20260821.json"
PAIRED74 = RESULTS + "lme-v2-qwen38-vs-slice2-paired74.json"
PAIRED74_RS = (RESULTS + "lme-v2-qwen38-vs-slice2-paired74" + RESCORE
               + ".json")

for _cid, _needle, _art, _val, _stated, _places in [
    ("shadow-live-auto-reject-precision",
     "auto-reject precision is **1.000**", SHADOW_LIVE,
     lambda d: d["auto_reject_simulation"]["live_auto_reject_precision"],
     1.000, 3),
    ("shadow-live-auto-rejected",
     "76/109 proposals cleared automatically", SHADOW_LIVE,
     lambda d: d["auto_reject_simulation"]["would_have_applied"], 76, 0),
    ("shadow-live-agreement",
     "overall agreement 0.927", SHADOW_LIVE,
     lambda d: d["metrics_overall"]["agreement_on_decided"], 0.927, 3),
    ("shadow-live-accept-precision",
     "accept precision is only 0.611", SHADOW_LIVE,
     lambda d: d["metrics_overall"]["accept_precision"], 0.611, 3),
    ("paired74-raw-cortex-delta",
     "+0.0946 (8W/1L, sign-test p 0.0391)", PAIRED74,
     lambda d: d["arms"]["cortex_correct"]["delta"], 0.0946, 4),
    ("paired74-raw-cortex-p",
     "+0.0946 (8W/1L, sign-test p 0.0391)", PAIRED74,
     lambda d: d["arms"]["cortex_correct"]["sign_test_p"], 0.0391, 4),
    ("paired74-corrected-cortex-delta",
     "re-scored it is **+0.0405** (5W/2L, p 0.453)", PAIRED74_RS,
     lambda d: d["arms"]["cortex_correct"]["delta"], 0.0405, 4),
    ("paired74-corrected-cortex-p",
     "re-scored it is **+0.0405** (5W/2L, p 0.453)", PAIRED74_RS,
     lambda d: d["arms"]["cortex_correct"]["sign_test_p"], 0.453, 3),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))

# The 2026-08-31 judge-ladder night run: the CHANGELOG states how many
# fixture rows the caution flag marks, and how many true-accept rows the
# budget-truncated xhigh arm lost (the void that justified --max-tokens).
JUDGE_CAUTION = RESULTS + "judge-ladder-caution-20260831.json"
JUDGE_EFFORT = RESULTS + "judge-ladder-effort-20260831.json"

for _cid, _needle, _art, _val, _stated in [
    ("judge-caution-flagged-rows",
     "40 of its 129 rows flag", JUDGE_CAUTION,
     lambda d: d["arms"]["qwen-27b-thinklow"]["caution_rows"], 40),
    ("judge-xhigh-truncated-accepts",
     "truncated away 30 of the 30 true-accept rows (batches 0-3)",
     JUDGE_EFFORT,
     lambda d: sum(1 for r in d["arms"]["qwen-27b-xhigh"]["per_row"]
                   if r["label"] == "accept"
                   and all(v is None for v in r["votes"])), 30),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=0))

# The GPT-5.6 Terra and Luna ceiling probes' first measurements
# (2026-09-01, single runs on the ChatGPT-plan Codex shim): the evals
# README publishes their gold/stale parity with the Claude ceiling rungs
# and their wordier slot values (tokens/query well above the Claude
# rungs, still inside the gate).
for _rung, _tok_needle, _tok in [
    ("terra", "13.1 tokens/query", 13.1),
    ("luna", "14.6 tokens/query", 14.6),
]:
    _art = RESULTS + f"{_rung}.json"
    for _cid, _needle, _val, _stated, _places in [
        (f"{_rung}-ladder-gold", "gold_recoverable 1.0 / stale_leak 0.0",
         lambda d: d["gold_recoverable"], 1.0, 3),
        (f"{_rung}-ladder-stale", "gold_recoverable 1.0 / stale_leak 0.0",
         lambda d: d["stale_leak"], 0.0, 3),
        (f"{_rung}-ladder-tokens", _tok_needle,
         lambda d: d["tokens_per_query"], _tok, 1),
    ]:
        CLAIMS.append(Claim(
            id=_cid, doc=EVALS_README, needle=_needle, artifacts=(_art,),
            value=_val, stated=_stated, places=_places))

# The gold-answer leak check's first run (2026-09-01, evals/leak_check.py
# over the committed 2026-08-21 BEAM artifact). It is CPU-only re-parsing
# — no model calls — so the numbers regenerate exactly. The recomputed arm
# means are pinned too: they are the reason the leak-free comparator can
# be trusted, and they must keep reproducing the run's own summary.
BEAM38_LEAKCHECK = (RESULTS
                    + "beam-100K-qwen-27b-beam100k-qwen38.leakcheck.json")
_SPLIT_NEEDLE = "**200 `no_gold`** and **10 `trivial_gold`**"
for _cid, _needle, _val, _stated in [
    ("beam38-leakcheck-leaked", "**0 leaked rows**",
     lambda d: d["n_leaked"], 0),
    ("beam38-leakcheck-rows", "committed 2026-08-21 BEAM run (400 rows)",
     lambda d: d["n_rows"], 400),
    ("beam38-leakcheck-no-gold", _SPLIT_NEEDLE,
     lambda d: d["untestable_reasons"]["no_gold"], 200),
    ("beam38-leakcheck-trivial-gold", _SPLIT_NEEDLE,
     lambda d: d["untestable_reasons"]["trivial_gold"], 10),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS_README, needle=_needle,
        artifacts=(BEAM38_LEAKCHECK,), value=_val, stated=_stated, places=0))
for _arm, _stated in (("rag", 0.5005), ("cortex", 0.2918),
                      ("hybrid", 0.4682)):
    CLAIMS.append(Claim(
        id=f"beam38-leakcheck-{_arm}-leak-free", doc=EVALS_README,
        needle="(rag 0.5005, cortex 0.2918, hybrid 0.4682)",
        artifacts=(BEAM38_LEAKCHECK,),
        value=(lambda a: lambda d: d["arms"][a]["leak_free"])(_arm),
        stated=_stated, places=4))
# The testable-only slice published beside them (190 of the 400 rows).
_TESTABLE_NEEDLE = "**rag 0.4789, cortex 0.1759, hybrid 0.4229**"
for _arm, _stated in (("rag", 0.4789), ("cortex", 0.1759),
                      ("hybrid", 0.4229)):
    CLAIMS.append(Claim(
        id=f"beam38-leakcheck-{_arm}-testable", doc=EVALS_README,
        needle=_TESTABLE_NEEDLE, artifacts=(BEAM38_LEAKCHECK,),
        value=(lambda a: lambda d: d["arms"][a]["leak_free_testable"])(_arm),
        stated=_stated, places=4))
CLAIMS.append(Claim(
    id="beam38-leakcheck-testable-n", doc=EVALS_README,
    needle="over only the 190 rows", artifacts=(BEAM38_LEAKCHECK,),
    value=lambda d: d["arms"]["rag"]["n_testable"], stated=190, places=0))

# The same check over the committed LongMemEval ceiling-e2e run
# (2026-09-01). Its recomputed rag mean is pinned against the e2e table's
# own 0.859 above: two independent readings of one artifact, so a drift in
# either goes red.
LME_E2E_LEAKCHECK = (RESULTS
                     + "longmemeval-ku-oracle-qwen-27b-ceiling-e2e"
                     + ".leakcheck.json")
for _cid, _needle, _val, _stated, _places in [
    ("lme-leakcheck-leaked", "the leak check finds **0 leaked rows**",
     lambda d: d["n_leaked"], 0, 0),
    ("lme-leakcheck-rows", "(78 knowledge-update\nquestions)",
     lambda d: d["n_rows"], 78, 0),
    ("lme-leakcheck-trivial-gold", "its 27 untestable\nrows are **all `trivial_gold`**",
     lambda d: d["untestable_reasons"]["trivial_gold"], 27, 0),
    ("lme-leakcheck-no-gold-class-absent",
     "there is no `no_gold` class here",
     lambda d: d["untestable_reasons"].get("no_gold", 0), 0, 0),
    ("lme-leakcheck-rag", "(rag 0.859,\nhybrid 0.8333, cortex 0.6667)",
     lambda d: d["arms"]["rag"]["all"], 0.859, 3),
    ("lme-leakcheck-hybrid", "(rag 0.859,\nhybrid 0.8333, cortex 0.6667)",
     lambda d: d["arms"]["hybrid"]["all"], 0.8333, 4),
    ("lme-leakcheck-cortex", "(rag 0.859,\nhybrid 0.8333, cortex 0.6667)",
     lambda d: d["arms"]["cortex"]["all"], 0.6667, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS_README, needle=_needle,
        artifacts=(LME_E2E_LEAKCHECK,), value=_val, stated=_stated,
        places=_places))

# The answerability + pathway probe's first run (2026-09-01,
# evals/answerability_probe.py — CPU-only re-parsing, regenerates
# exactly). The ceiling-e2e cross-tab and pathway shares are pinned, and
# so is the fact the 2026-08-21 BEAM artifact is entirely untestable
# (it predates context persistence) — that coverage gap is itself the
# published claim.
LME_E2E_ANSWERABILITY = (RESULTS
                         + "longmemeval-ku-oracle-qwen-27b-ceiling-e2e"
                         + ".answerability.json")
_ANS_SHARE_NEEDLE = "**rag 0.9556, hybrid 0.9111, cortex 0.6222**"
_RED_FLAG_NEEDLE = "**rag 2, hybrid 1, cortex 3**"
_PATHWAY_NEEDLE = "**rag 0.9189, hybrid 0.9429, cortex 0.8889**"
for _cid, _needle, _val, _stated, _places in [
    ("lme-answerability-rows", "(**78 rows**, 45 testable per arm",
     lambda d: d["n_rows"], 78, 0),
    ("lme-answerability-testable", "(**78 rows**, 45 testable per arm",
     lambda d: d["arms"]["rag"]["n_testable"], 45, 0),
    ("lme-answerability-trivial", "**27 `trivial_gold`, 6 `abstention`**",
     lambda d: d["arms"]["rag"]["untestable_reasons"]["trivial_gold"],
     27, 0),
    ("lme-answerability-abstention",
     "**27 `trivial_gold`, 6 `abstention`**",
     lambda d: d["arms"]["rag"]["untestable_reasons"]["abstention"], 6, 0),
    ("lme-answerability-cortex-unans-wrong",
     "(**14** `unanswerable_wrong` against 4 `answerable_wrong`)",
     lambda d: d["arms"]["cortex"]["cells"]["unanswerable_wrong"], 14, 0),
    ("lme-answerability-cortex-ans-wrong",
     "(**14** `unanswerable_wrong` against 4 `answerable_wrong`)",
     lambda d: d["arms"]["cortex"]["cells"]["answerable_wrong"], 4, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS_README, needle=_needle,
        artifacts=(LME_E2E_ANSWERABILITY,), value=_val, stated=_stated,
        places=_places))
for _arm, _stated in (("rag", 0.9556), ("hybrid", 0.9111),
                      ("cortex", 0.6222)):
    CLAIMS.append(Claim(
        id=f"lme-answerability-{_arm}-share", doc=EVALS_README,
        needle=_ANS_SHARE_NEEDLE, artifacts=(LME_E2E_ANSWERABILITY,),
        value=(lambda a: lambda d: d["arms"][a]["answerable_share"])(_arm),
        stated=_stated, places=4))
for _arm, _stated in (("rag", 2), ("hybrid", 1), ("cortex", 3)):
    CLAIMS.append(Claim(
        id=f"lme-answerability-{_arm}-red-flag", doc=EVALS_README,
        needle=_RED_FLAG_NEEDLE, artifacts=(LME_E2E_ANSWERABILITY,),
        value=(lambda a: lambda d:
               d["arms"][a]["cells"]["unanswerable_correct"])(_arm),
        stated=_stated, places=0))
for _arm, _stated in (("rag", 0.9189), ("hybrid", 0.9429),
                      ("cortex", 0.8889)):
    CLAIMS.append(Claim(
        id=f"lme-answerability-{_arm}-pathway", doc=EVALS_README,
        needle=_PATHWAY_NEEDLE, artifacts=(LME_E2E_ANSWERABILITY,),
        value=(lambda a: lambda d:
               d["arms"][a]["pathway"]["supported_share"])(_arm),
        stated=_stated, places=4))

# The manual red-flag audit is a published conclusion ("no confirmed
# memory-support failure"), so its evidence is a committed artifact like
# any other — one served-evidence snippet per audited arm-row
# (tests/test_answerability_probe.py keeps it in sync with the probe's
# red-flag ids).
LME_E2E_REDFLAG_AUDIT = (RESULTS
                         + "longmemeval-ku-oracle-qwen-27b-ceiling-e2e"
                         + ".redflag-audit.json")
for _cid, _val, _stated in [
    ("lme-redflag-audit-arm-rows",
     lambda d: d["n_arm_rows"], 6),
    ("lme-redflag-audit-questions",
     lambda d: d["n_questions"], 3),
    ("lme-redflag-audit-all-inference-gap",
     lambda d: sum(1 for e in d["entries"]
                   if e["verdict"] == "inference_gap"), 6),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS_README,
        needle="**six red-flag arm-rows (three distinct questions)**",
        artifacts=(LME_E2E_REDFLAG_AUDIT,), value=_val, stated=_stated,
        places=0))

BEAM38_ANSWERABILITY = (RESULTS
                        + "beam-100K-qwen-27b-beam100k-qwen38"
                        + ".answerability.json")
_BEAM38_ANS_NEEDLE = ("**200 `no_gold`,\n10 `trivial_gold`, "
                      "190 `no_context`**")
for _cid, _needle, _val, _stated in [
    ("beam38-answerability-rows",
     "probe classifies all **400 rows** untestable",
     lambda d: d["n_rows"], 400),
    ("beam38-answerability-testable", "`n_testable`\n**0** on every arm",
     lambda d: max(a["n_testable"] for a in d["arms"].values()), 0),
    ("beam38-answerability-no-gold", _BEAM38_ANS_NEEDLE,
     lambda d: d["arms"]["rag"]["untestable_reasons"]["no_gold"], 200),
    ("beam38-answerability-trivial", _BEAM38_ANS_NEEDLE,
     lambda d: d["arms"]["rag"]["untestable_reasons"]["trivial_gold"], 10),
    ("beam38-answerability-no-context", _BEAM38_ANS_NEEDLE,
     lambda d: d["arms"]["rag"]["untestable_reasons"]["no_context"], 190),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS_README, needle=_needle,
        artifacts=(BEAM38_ANSWERABILITY,), value=_val, stated=_stated,
        places=0))

# The BEAM findings table also quotes three RANGES that live in a verdict
# file as strings, not floats — the Claim machinery only compares numbers,
# so they get their own check rather than going unguarded.
_BEAM_VERDICT_QUOTES = [
    (BEAM_SWEEP, "summarization", "0.38 -> 0.47"),
    (BEAM_SWEEP, "event_ordering", "0.21 -> 0.52"),
    (BEAM_SWEEP, "abstention", "0.62 -> 0.50"),
]


# The v35 write-time label heuristic audit (2026-09-02,
# evals/label_heuristic_audit.py — regenerates from a bank dump plus the
# committed verdict-hash file; no bank text is committed). The CHANGELOG
# quotes the shipped rule's fact hit rate, precision and entry count and
# the three rejected variants; labels.py's module docstring quotes the
# decomposition. Both are pinned to the artifact.
LABEL_AUDIT = RESULTS + "label-heuristic-audit-20260902.json"
# 2026-09-03: the rule stopped reading "a must-read" / "materials are a
# must" as deontics. The CHANGELOG's 2026-09-02 entry keeps quoting the
# pre-fix artifact (retired at its site); the module docstring and the
# 2026-09-03 Fixed entry quote the re-measurement — live bank, the same
# dump under the pre-fix rule, and the chip-5 BEAM chat-text replay.
LABEL_AUDIT_0903 = RESULTS + "label-heuristic-audit-20260903.json"
LABEL_AUDIT_0903_PREFIX = RESULTS + "label-heuristic-audit-20260903-prefix-rule.json"
LABEL_AUDIT_0903_BEAM = RESULTS + "label-heuristic-audit-20260903-beam-chip5.json"
_LA_SHIPPED = lambda d: d["distortion_tolerance_variants"][  # noqa: E731
    "shipped_strong_or_framing_or_opener_cap400"]
for _cid, _doc, _needle, _val, _stated, _places in [
    ("label-audit-fact-hit-rate", "CHANGELOG.md",
     "fires on ~1.6% of facts at ~0.86",
     lambda d: _LA_SHIPPED(d)["fact_hit_rate"] * 100, 1.6, 1),
    ("label-audit-precision", "CHANGELOG.md",
     "fires on ~1.6% of facts at ~0.86",
     lambda d: _LA_SHIPPED(d)["precision"], 0.86, 2),
    ("label-audit-entry-hits", "CHANGELOG.md", "on 1 of 836 entries",
     lambda d: _LA_SHIPPED(d)["entry_hits"], 1, 0),
    ("label-audit-entries", "CHANGELOG.md", "on 1 of 836 entries",
     lambda d: d["sample"]["current_entries"], 836, 0),
    ("label-audit-loose-entry-rate", "CHANGELOG.md",
     "any deontic\n    word anywhere: 36% of entries",
     lambda d: d["distortion_tolerance_variants"][
         "loose_any_deontic_word_anywhere_no_cap"]["entry_hit_rate"] * 100,
     36, 0),
    ("label-audit-imperative-anywhere", "CHANGELOG.md",
     "mid-sentence never/always: 0.53",
     lambda d: d["distortion_tolerance_variants"][
         "imperative_never_always_do_not_anywhere"]["precision"], 0.53, 2),
    ("label-audit-attribute-rule", "CHANGELOG.md",
     "attribute-name rule: 0.52",
     lambda d: d["distortion_tolerance_variants"][
         "attribute_name_rule_increment"]["precision"], 0.52, 2),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(LABEL_AUDIT,),
        value=_val, stated=_stated, places=_places))

_LA_STRONG = lambda d: _LA_SHIPPED(d)["decomposition"][  # noqa: E731
    "strong_deontic_or_framing"]
_LA_OPENER = lambda d: _LA_SHIPPED(d)["decomposition"][  # noqa: E731
    "imperative_opener_increment"]
_LA_FIX_LIVE = "86 fact hits, 73 genuine, 0.85;"
_LA_FIX_PREFIX = "the pre-fix rule on the same dump: 88 hits, 73 genuine, 0.83"
_LA_FIX_PARTS = "Strong-deontic part 62 of 75, opener increment"
_LA_FIX_BEAM = "8 hits, 8 genuine"
for _cid, _doc, _needle, _art, _val, _stated, _places in [
    # The module docstring of pseudolife_memory/memory/labels.py restated
    # these numbers too; its rows went with the deleted package (the Rust
    # port, rust/daemon/src/labels.rs, makes no measured claim).
    # the CHANGELOG Fixed entry
    ("label-fix-live-hits", CHANGELOG, _LA_FIX_LIVE,
     LABEL_AUDIT_0903, lambda d: _LA_SHIPPED(d)["fact_hits"], 86, 0),
    ("label-fix-live-genuine", CHANGELOG, _LA_FIX_LIVE,
     LABEL_AUDIT_0903, lambda d: _LA_SHIPPED(d)["judged_genuine"], 73, 0),
    ("label-fix-live-precision", CHANGELOG, _LA_FIX_LIVE,
     LABEL_AUDIT_0903, lambda d: _LA_SHIPPED(d)["precision"], 0.85, 2),
    ("label-fix-prefix-hits", CHANGELOG, _LA_FIX_PREFIX,
     LABEL_AUDIT_0903_PREFIX, lambda d: _LA_SHIPPED(d)["fact_hits"], 88, 0),
    ("label-fix-prefix-genuine", CHANGELOG, _LA_FIX_PREFIX,
     LABEL_AUDIT_0903_PREFIX, lambda d: _LA_SHIPPED(d)["judged_genuine"],
     73, 0),
    ("label-fix-prefix-precision", CHANGELOG, _LA_FIX_PREFIX,
     LABEL_AUDIT_0903_PREFIX, lambda d: _LA_SHIPPED(d)["precision"], 0.83, 2),
    ("label-fix-strong", CHANGELOG, _LA_FIX_PARTS,
     LABEL_AUDIT_0903, lambda d: _LA_STRONG(d)["judged_genuine"], 62, 0),
    ("label-fix-strong-hits", CHANGELOG, _LA_FIX_PARTS,
     LABEL_AUDIT_0903, lambda d: _LA_STRONG(d)["fact_hits"], 75, 0),
    ("label-fix-opener", CHANGELOG, "11 of 11, still 1 of 869 entries",
     LABEL_AUDIT_0903, lambda d: _LA_OPENER(d)["judged_genuine"], 11, 0),
    ("label-fix-opener-hits", CHANGELOG, "11 of 11, still 1 of 869 entries",
     LABEL_AUDIT_0903, lambda d: _LA_OPENER(d)["fact_hits"], 11, 0),
    ("label-fix-entries", CHANGELOG, "11 of 11, still 1 of 869 entries",
     LABEL_AUDIT_0903, lambda d: _LA_SHIPPED(d)["entry_hits"], 1, 0),
    ("label-fix-sample-entries", CHANGELOG, "(869 entries / 5,435 facts,",
     LABEL_AUDIT_0903, lambda d: d["sample"]["current_entries"], 869, 0),
    ("label-fix-sample-facts", CHANGELOG, "(869 entries / 5,435 facts,",
     LABEL_AUDIT_0903, lambda d: d["sample"]["current_facts"], 5435, 0),
    ("label-fix-beam-hits", CHANGELOG, _LA_FIX_BEAM,
     LABEL_AUDIT_0903_BEAM, lambda d: _LA_SHIPPED(d)["fact_hits"], 8, 0),
    ("label-fix-beam-genuine", CHANGELOG, _LA_FIX_BEAM,
     LABEL_AUDIT_0903_BEAM, lambda d: _LA_SHIPPED(d)["judged_genuine"], 8, 0),
    ("label-fix-beam-strong-zero", CHANGELOG, _LA_FIX_BEAM,
     LABEL_AUDIT_0903_BEAM, lambda d: _LA_STRONG(d)["fact_hits"], 0, 0),
    ("label-fix-beam-facts", CHANGELOG, "(1,099 facts of chat text,",
     LABEL_AUDIT_0903_BEAM, lambda d: d["sample"]["current_facts"], 1099, 0),
    ("label-fix-beam-superset", CHANGELOG, "Of the 16 superset hits the 8 non-genuine",
     LABEL_AUDIT_0903_BEAM,
     lambda d: d["distortion_tolerance_variants"]["audited_superset_cap400"][
         "fact_hits"], 16, 0),
    ("label-fix-beam-superset-nongenuine", CHANGELOG,
     "Of the 16 superset hits the 8 non-genuine", LABEL_AUDIT_0903_BEAM,
     lambda d: (d["distortion_tolerance_variants"]["audited_superset_cap400"][
         "fact_hits"] - d["distortion_tolerance_variants"][
         "audited_superset_cap400"]["judged_genuine"]), 8, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))


# ── the chip-5 paired gates (CHANGELOG, 2026-09-03) ────────────────────────
# PR #245 shipped with its extraction-ladder arms GATE-PENDING; the gates
# ran 2026-09-03 and the CHANGELOG entry now quotes them. The ladder
# verdict and the BEAM paired comparison are committed beside the runs
# they were computed from, and the per-run summaries are pinned too, so
# the paired file, the rows and the summaries cannot drift apart.
LADDER_CHIP5 = RESULTS + "ladder-chip5-paired-verdict.json"
BEAM_CHIP5_PAIRED = _BEAM + "chip5-b16.vs-chip12-b16.paired.json"
BEAM_CHIP5 = _BEAM + "chip5-b16.summary.json"
BEAM_CHIP12 = _BEAM + "chip12-b16.summary.json"
BEAM_CHIP5_LABELS = _BEAM + "chip5-b16.labels.json"
_LADDER_IDENT = "verdict-identical on both rungs"
_LADDER_FLOOR = "(floor gold 0.1 / stale 0.1 / 3.4 tok per query;"
_LADDER_QWEN = "qwen-27b gold 1.0 / stale 0.0 / 13.4 tok per query"
_CHIP5_RAG = "the identical-input `rag` control moved 0.0000 (0 rows);"
_CHIP5_HYBRID = "hybrid +0.0004 ± 0.0014 (0.6226 → 0.6230);"
_CHIP5_CORTEX = "cortex +0.0036 ± 0.0029 (0.2829 → 0.2866)"
_CHIP5_CTX = "The 30 rows whose served context differs"
_CHIP5_LABELS = "(3 of 1099 facts; `quoted` 11 of 1099)"


def _rung_metric(rung: str, metric: str) -> Callable[[dict], float]:
    return lambda d: d["rungs"][rung]["metrics"][metric]["post"]


def _rung_identical(rung: str) -> Callable[[dict], float]:
    return lambda d: float(d["rungs"][rung]["identical"])


def _paired(arm: str, key: str) -> Callable[[dict], float]:
    return lambda d: d["arms"][arm][key]


def _beam_score(arm: str) -> Callable[[dict], float]:
    return lambda d: d["arms"][arm]["score"]


for _cid, _needle, _art, _val, _stated, _places in [
    ("chip5-ladder-floor-identical", _LADDER_IDENT, LADDER_CHIP5,
     _rung_identical("floor"), 1, 0),
    ("chip5-ladder-qwen-identical", _LADDER_IDENT, LADDER_CHIP5,
     _rung_identical("qwen-27b"), 1, 0),
    ("chip5-ladder-floor-gold", _LADDER_FLOOR, LADDER_CHIP5,
     _rung_metric("floor", "gold_recoverable"), 0.1, 1),
    ("chip5-ladder-floor-stale", _LADDER_FLOOR, LADDER_CHIP5,
     _rung_metric("floor", "stale_leak"), 0.1, 1),
    ("chip5-ladder-floor-tokens", _LADDER_FLOOR, LADDER_CHIP5,
     _rung_metric("floor", "tokens_per_query"), 3.4, 1),
    ("chip5-ladder-qwen-gold", _LADDER_QWEN, LADDER_CHIP5,
     _rung_metric("qwen-27b", "gold_recoverable"), 1.0, 1),
    ("chip5-ladder-qwen-stale", _LADDER_QWEN, LADDER_CHIP5,
     _rung_metric("qwen-27b", "stale_leak"), 0.0, 1),
    ("chip5-ladder-qwen-tokens", _LADDER_QWEN, LADDER_CHIP5,
     _rung_metric("qwen-27b", "tokens_per_query"), 13.4, 1),
    ("chip5-beam-paired-rows", "paired on all 400 questions",
     BEAM_CHIP5_PAIRED, lambda d: d["paired_rows"], 400, 0),
    ("chip5-beam-rag-delta", _CHIP5_RAG, BEAM_CHIP5_PAIRED,
     _paired("rag", "delta_mean"), 0.0, 4),
    ("chip5-beam-rag-moved", _CHIP5_RAG, BEAM_CHIP5_PAIRED,
     _paired("rag", "rows_moved"), 0, 0),
    ("chip5-beam-hybrid-delta", _CHIP5_HYBRID, BEAM_CHIP5_PAIRED,
     _paired("hybrid", "delta_mean"), 0.0004, 4),
    ("chip5-beam-hybrid-se", _CHIP5_HYBRID, BEAM_CHIP5_PAIRED,
     _paired("hybrid", "delta_se"), 0.0014, 4),
    ("chip5-beam-hybrid-a", _CHIP5_HYBRID, BEAM_CHIP12,
     _beam_score("hybrid"), 0.6226, 4),
    ("chip5-beam-hybrid-b", _CHIP5_HYBRID, BEAM_CHIP5,
     _beam_score("hybrid"), 0.6230, 4),
    ("chip5-beam-cortex-delta", _CHIP5_CORTEX, BEAM_CHIP5_PAIRED,
     _paired("cortex", "delta_mean"), 0.0036, 4),
    ("chip5-beam-cortex-se", _CHIP5_CORTEX, BEAM_CHIP5_PAIRED,
     _paired("cortex", "delta_se"), 0.0029, 4),
    ("chip5-beam-cortex-a", _CHIP5_CORTEX, BEAM_CHIP12,
     _beam_score("cortex"), 0.2829, 4),
    ("chip5-beam-cortex-b", _CHIP5_CORTEX, BEAM_CHIP5,
     _beam_score("cortex"), 0.2866, 4),
    ("chip5-beam-context-rows-hybrid", _CHIP5_CTX, BEAM_CHIP5_PAIRED,
     _paired("hybrid", "rows_context_differs"), 30, 0),
    ("chip5-beam-context-rows-cortex", _CHIP5_CTX, BEAM_CHIP5_PAIRED,
     _paired("cortex", "rows_context_differs"), 30, 0),
    # The two chats are the whole mechanism story (constraint label ->
    # recall pin -> different served context), so the sentence naming
    # them is pinned, not only the row count.
    ("chip5-beam-context-chats", "all sit in chats 13 and 15",
     BEAM_CHIP5_PAIRED,
     lambda d: float(sorted(d["chats_with_context_diff"]) == ["13", "15"]),
     1, 0),
    ("chip5-labels-constraint", _CHIP5_LABELS, BEAM_CHIP5_LABELS,
     lambda d: d["distortion_tolerance"]["constraint"], 3, 0),
    ("chip5-labels-quoted", _CHIP5_LABELS, BEAM_CHIP5_LABELS,
     lambda d: d["authority"]["quoted"], 11, 0),
    ("chip5-labels-facts", _CHIP5_LABELS, BEAM_CHIP5_LABELS,
     lambda d: d["facts_current_dumped"], 1099, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))


# The evals README's judge-ladder section (v0.15.0 docs pass) restates the
# effort ladder's truncation finding; a restatement is a claim like any
# other, so it is pinned to the same artifact as the CHANGELOG row above.
CLAIMS.append(Claim(
    id="judge-xhigh-truncated-accepts-evals", doc=EVALS,
    needle="run truncated all 30 true-accept rows at the default budget",
    artifacts=(JUDGE_EFFORT,),
    value=lambda d: sum(1 for r in d["arms"]["qwen-27b-xhigh"]["per_row"]
                        if r["label"] == "accept"
                        and all(v is None for v in r["votes"])),
    stated=30, places=0))



# ── the 2026-09-02 five-arm BEAM run bounds the abstention headline ──────
# README + evals/README stated the cortex arm's 0.950 on BEAM abstention as
# the fact spine's one decisive win; the budget-matched five-arm run scores
# the no-memory arm at 1.000 there. Retired as a headline 2026-09-04; the
# numbers stay, with the floor pinned beside them. The paired column comes
# from the within-run pairing artifact (evals/beam_within_run_pairs.py).
BEAM_CHIP12_PAIRS = _BEAM + "chip12-b16.arms-vs-rag.json"
BEAM_P1B16_VS_CHIP12 = _BEAM + "p1-b16.vs-chip12-b16.paired.json"


def _beam_type(arm: str, qtype: str) -> Callable[[dict], float]:
    return lambda d: d["types"][qtype][arm]


def _pairs(arm: str, key: str) -> Callable[[dict], float]:
    return lambda d: float(d["arms"][arm][key])


_NOMEM_ABSTAIN = _beam_type("nomem", "abstention")
for _cid, _doc, _needle, _art, _val, _stated, _places in [
    ("beam-abstain-nomem-readme-teaser", READ_ME,
     "an arm served no memory at all scores 1.000",
     BEAM_CHIP12, _NOMEM_ABSTAIN, 1.000, 3),
    ("beam-abstain-nomem-readme-body", READ_ME,
     "a no-memory arm scores 1.000", BEAM_CHIP12, _NOMEM_ABSTAIN, 1.000, 3),
    ("beam-abstain-nomem-evals-finding", EVALS,
     "an arm served no memory scores 1.000",
     BEAM_CHIP12, _NOMEM_ABSTAIN, 1.000, 3),
    ("beam-abstain-nomem-changelog", CHANGELOG,
     "scores the no-memory arm at 1.000",
     BEAM_CHIP12, _NOMEM_ABSTAIN, 1.000, 3),
    ("beam-abstain-nomem-evals-table", EVALS,
     "scores 1.000 on\n  abstention", BEAM_CHIP12, _NOMEM_ABSTAIN, 1.000, 3),
    ("beam-nomem-pref-evals", EVALS, "0.469 on preference_following",
     BEAM_CHIP12, _beam_type("nomem", "preference_following"), 0.469, 3),
    ("beam-nomem-instr-evals", EVALS, "0.344 on\n  instruction_following",
     BEAM_CHIP12, _beam_type("nomem", "instruction_following"), 0.344, 3),
    ("beam-abstain-cortex-evals-table", EVALS,
     "(cortex 0.950, rag 0.725, hybrid 0.650, refind 0.575)",
     BEAM_CHIP12, _beam_type("cortex", "abstention"), 0.950, 3),
    ("beam-abstain-rag-evals-table", EVALS,
     "(cortex 0.950, rag 0.725, hybrid 0.650, refind 0.575)",
     BEAM_CHIP12, _beam_type("rag", "abstention"), 0.725, 3),
    ("beam-abstain-hybrid-evals-table", EVALS,
     "(cortex 0.950, rag 0.725, hybrid 0.650, refind 0.575)",
     BEAM_CHIP12, _beam_type("hybrid", "abstention"), 0.650, 3),
    ("beam-abstain-refind-evals-table", EVALS,
     "(cortex 0.950, rag 0.725, hybrid 0.650, refind 0.575)",
     BEAM_CHIP12, _beam_type("refind", "abstention"), 0.575, 3),
    ("beam-refind-contradiction-evals", EVALS,
     "(0.616 vs 0.500) clears the judge-transfer floor",
     BEAM_CHIP12, _beam_type("refind", "contradiction_resolution"), 0.616, 3),
    ("beam-rag-contradiction-evals", EVALS,
     "(0.616 vs 0.500) clears the judge-transfer floor",
     BEAM_CHIP12, _beam_type("rag", "contradiction_resolution"), 0.500, 3),
    ("beam-chip12-rag-score", EVALS, "| rag | 0.6425 |",
     BEAM_CHIP12, _beam_score("rag"), 0.6425, 4),
    ("beam-chip12-refind-score", EVALS, "| refind | 0.6272 |",
     BEAM_CHIP12, _beam_score("refind"), 0.6272, 4),
    ("beam-chip12-hybrid-score", EVALS, "| hybrid | 0.6226 |",
     BEAM_CHIP12, _beam_score("hybrid"), 0.6226, 4),
    ("beam-chip12-cortex-score", EVALS, "| cortex | 0.2829 |",
     BEAM_CHIP12, _beam_score("cortex"), 0.2829, 4),
    ("beam-chip12-nomem-score", EVALS, "| nomem | 0.1812 |",
     BEAM_CHIP12, _beam_score("nomem"), 0.1812, 4),
    ("beam-chip12-refind-delta", EVALS, "−0.0152 ± 0.0362 (p 0.41)",
     BEAM_CHIP12_PAIRS, _pairs("refind", "delta_vs_control"), -0.0152, 4),
    ("beam-chip12-refind-ci", EVALS, "−0.0152 ± 0.0362 (p 0.41)",
     BEAM_CHIP12_PAIRS, _pairs("refind", "ci95_halfwidth"), 0.0362, 4),
    ("beam-chip12-refind-p", EVALS, "−0.0152 ± 0.0362 (p 0.41)",
     BEAM_CHIP12_PAIRS, _pairs("refind", "perm_p"), 0.41, 2),
    ("beam-chip12-hybrid-delta", EVALS, "−0.0199 ± 0.0285 (p 0.18)",
     BEAM_CHIP12_PAIRS, _pairs("hybrid", "delta_vs_control"), -0.0199, 4),
    ("beam-chip12-hybrid-ci", EVALS, "−0.0199 ± 0.0285 (p 0.18)",
     BEAM_CHIP12_PAIRS, _pairs("hybrid", "ci95_halfwidth"), 0.0285, 4),
    ("beam-chip12-hybrid-p", EVALS, "−0.0199 ± 0.0285 (p 0.18)",
     BEAM_CHIP12_PAIRS, _pairs("hybrid", "perm_p"), 0.18, 2),
    ("beam-chip12-cortex-delta", EVALS, "−0.3595 ± 0.0485 (p < 0.0001)",
     BEAM_CHIP12_PAIRS, _pairs("cortex", "delta_vs_control"), -0.3595, 4),
    ("beam-chip12-cortex-ci", EVALS, "−0.3595 ± 0.0485 (p < 0.0001)",
     BEAM_CHIP12_PAIRS, _pairs("cortex", "ci95_halfwidth"), 0.0485, 4),
    ("beam-chip12-cortex-p", EVALS, "−0.3595 ± 0.0485 (p < 0.0001)",
     BEAM_CHIP12_PAIRS, _pairs("cortex", "perm_p"), 0.0001, 4),
    ("beam-chip12-nomem-delta", EVALS, "−0.4612 ± 0.0479 (p < 0.0001)",
     BEAM_CHIP12_PAIRS, _pairs("nomem", "delta_vs_control"), -0.4612, 4),
    ("beam-chip12-nomem-ci", EVALS, "−0.4612 ± 0.0479 (p < 0.0001)",
     BEAM_CHIP12_PAIRS, _pairs("nomem", "ci95_halfwidth"), 0.0479, 4),
    ("beam-chip12-nomem-p", EVALS, "−0.4612 ± 0.0479 (p < 0.0001)",
     BEAM_CHIP12_PAIRS, _pairs("nomem", "perm_p"), 0.0001, 4),
    ("beam-chip12-nomem-full-marks", EVALS, "62 of 400 rows score full marks",
     BEAM_CHIP12_PAIRS, _pairs("nomem", "full_marks_rows"), 62, 0),
    ("beam-chip12-refind-chars", EVALS,
     "(41,757 vs 22,158 mean characters",
     BEAM_CHIP12_PAIRS, _pairs("refind", "context_chars_mean"), 41757, 0),
    ("beam-chip12-rag-chars", EVALS,
     "(41,757 vs 22,158 mean characters",
     BEAM_CHIP12_PAIRS, lambda d: float(d["control_context_chars_mean"]),
     22158, 0),
    ("beam-chip12-refind-temporal", EVALS,
     "temporal_reasoning (0.669 vs 0.644)",
     BEAM_CHIP12, _beam_type("refind", "temporal_reasoning"), 0.669, 3),
    ("beam-chip12-rag-temporal", EVALS,
     "temporal_reasoning (0.669 vs 0.644)",
     BEAM_CHIP12, _beam_type("rag", "temporal_reasoning"), 0.644, 3),
    ("beam-chip12-refind-ordering", EVALS,
     "event_ordering (0.496 vs 0.472)",
     BEAM_CHIP12, _beam_type("refind", "event_ordering"), 0.496, 3),
    ("beam-chip12-rag-ordering", EVALS,
     "event_ordering (0.496 vs 0.472)",
     BEAM_CHIP12, _beam_type("rag", "event_ordering"), 0.472, 3),
    ("beam-abstain-rag-readme-fivearm", READ_ME, "(rag 0.725 there;",
     BEAM_CHIP12, _beam_type("rag", "abstention"), 0.725, 3),
    ("beam-chip12-p1b16-rag-control", EVALS,
     "exactly 0.0000 over all 400 rows",
     BEAM_P1B16_VS_CHIP12, _paired("rag", "delta_mean"), 0.0, 4),
    ("beam-chip12-p1b16-hybrid-control", EVALS,
     "exactly 0.0000 over all 400 rows",
     BEAM_P1B16_VS_CHIP12, _paired("hybrid", "delta_mean"), 0.0, 4),
    ("beam-chip12-hybrid-chars", EVALS, "| hybrid | 0.6226 | −0.0199 ± 0.0285 (p 0.18) | 24,398 |",
     BEAM_CHIP12_PAIRS, _pairs("hybrid", "context_chars_mean"), 24398, 0),
    ("beam-chip12-cortex-chars", EVALS, "| cortex | 0.2829 | −0.3595 ± 0.0485 (p < 0.0001) | 2,207 |",
     BEAM_CHIP12_PAIRS, _pairs("cortex", "context_chars_mean"), 2207, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))


# ── the daemon profile on a synthetic bank at default settings (#1533) ─────
# Added 2026-12-23. One quiet window on a Linux dev box, two runs per setting.
PROFILE_DOC = "rust/daemon/harness/profile-bank.md"
DAEMON_PROFILE = RESULTS + "daemon-profile-seeded-20261223.json"
_PROFILE_RAW = "1ccf2b2ca41544ac78d4a0691627c6a2904f373d261a2aae35fa3c7794fe3afe"


def _run(cell: int, operation: str, figure: str) -> Callable[[dict], float]:
    return lambda d: d["cells"][cell - 1]["result"][operation][figure]


def _pooled(setting: str, operation: str, figure: str) -> Callable[[dict], float]:
    return lambda d: d["pooled"][setting][operation][figure]


def _stage(cell: int, operation: str, timer: str, figure: str = "ms") -> Callable[[dict], float]:
    return lambda d: d["cells"][cell - 1]["stage"][operation][timer][figure]


def _stage_share(cell: int, operation: str, timer: str) -> Callable[[dict], float]:
    return lambda d: 100 * _stage(cell, operation, timer)(d) / _run(cell, operation, "mean")(d)


# Each table row is one needle. Runs 1 and 4 had reranking off, 2 and 3 on;
# runs 11 and 12 are the instrumented ones.
_PROFILE_SEARCH = {
    "search_1": "| 1 | cached | 6.26, 6.19 | 160, 175 | 0 | 1.41, 1.43 | 709, 740 | 0 |",
    "search_2": "| 2 | cached | 6.37, 6.27 | 314, 333 | 156 | 1.42, 1.42 | 1,409, 1,461 | 716 |",
    "search_4": "| 4 | cached | 6.23, 6.11 | 645, 676 | 456 | 1.41, 1.43 | 2,806, 2,897 | 2,102 |",
    "search_8": "| 8 | cached | 6.29, 6.21 | 1,270, 1,320 | 1,011 | 1.42, 1.41 | 5,630, 5,765 | 4,681 |",
    "search_new_1": "| 1 | new | 3.83, 3.86 | 258, 276 | 0 | 1.21, 1.17 | 838, 899 | 0 |",
    "search_new_2": "| 2 | new | 3.76, 3.89 | 516, 601 | 250 | 1.19, 1.19 | 1,681, 1,758 | 865 |",
    "search_new_4": "| 4 | new | 3.85, 3.86 | 1,036, 1,060 | 744 | 1.19, 1.19 | 3,359, 3,441 | 2,627 |",
    "search_new_8": "| 8 | new | 3.74, 3.86 | 2,074, 2,305 | 1,640 | 1.17, 1.20 | 6,726, 6,944 | 5,831 |",
}
_PROFILE_CLAIMS: list[tuple[str, str, Callable[[dict], float], float, int]] = []
for _op, _row in _PROFILE_SEARCH.items():
    # Thousands separators have no space after them, cell separators do.
    _cells = [[float(v.replace(",", "")) for v in part.strip().split(", ")]
              for part in _row.strip("| ").split("|")[2:]]
    for _setting, _runs, _timed, _at in (("off", (1, 4), 11, 0), ("on", (2, 3), 12, 3)):
        for _cell, _stated in zip(_runs, _cells[_at]):
            _PROFILE_CLAIMS.append((f"{_op}-qps-{_cell}", _row, _run(_cell, _op, "qps"), _stated, 2))
        for _figure, _stated in zip(("p50", "p95"), _cells[_at + 1]):
            _PROFILE_CLAIMS.append((f"{_op}-{_setting}-{_figure}", _row, _pooled(_setting, _op, _figure), _stated, 0))
        _PROFILE_CLAIMS.append((f"{_op}-{_setting}-wait", _row, _stage(_timed, _op, "searchwait"),
                                _cells[_at + 2][0], 0))
for _label, _timer, _row in (
    ("whole", None, "| Whole recall | 3,603 | 3,383 | 6,446 | 6,327 |"),
    ("names", "seeds", "| Matching names against hits | 1,908 | 983 | 1,984 | 1,005 |"),
    ("rank", "rank", "| Ranking, reranker included | 994 | 977 | 3,723 | 3,797 |"),
    ("neighbour", "neighbour", "| Neighbourhood lookups | 350 | 529 | 370 | 567 |"),
    ("embed", "embed", "| Embedding | 105 | 639 | 98 | 688 |"),
    ("vocabulary", "vocabulary", "| Loading all names | 103 | 103 | 111 | 110 |"),
    ("annotate", "annotate", "| Checking facts at the end | 110 | 109 | 116 | 116 |"),
    ("database", "pg", "| Waiting for the first reply to each database request | 29 | 26 | 24 | 28 |"),
):
    for (_cell, _op), _stated in zip(((11, "recall"), (11, "recall_new"), (12, "recall"), (12, "recall_new")),
                                     _row.strip("| ").split("|")[1:]):
        _PROFILE_CLAIMS.append((
            f"recall-{_label}-{_cell}-{_op}", _row,
            _stage(_cell, _op, _timer) if _timer else _run(_cell, _op, "mean"), float(_stated.replace(",", "")), 0))
for _bank, _row, _off, _on in (
    ("whole", "| Whole bank | 3,272, 3,425 | 3,282, 3,492 |", 5, 10),
    ("no-board", "| Without board rows | 3,168, 3,484 | 3,272, 3,911 |", 6, 9),
    ("no-episodes", "| Without episode history | 88, 180 | 36, 60 |", 7, 8),
):
    for _cell, _part in zip((_off, _on), _row.strip("| ").split("|")[1:]):
        for _figure, _stated in zip(("p50", "p95"), _part.strip().split(", ")):
            _PROFILE_CLAIMS.append((f"hook-{_bank}-{_cell}-{_figure}", _row, _run(_cell, "hook", _figure),
                                    float(_stated.replace(",", "")), 0))
for _op, _row in (("recall", "| Eight repeated questions | 3,406, 4,375 | 6,146, 7,084 |"),
                  ("recall_new", "| New questions | 3,998, 5,681 | 6,912, 11,843 |")):
    for _setting, _part in zip(("off", "on"), _row.strip("| ").split("|")[1:]):
        for _figure, _stated in zip(("p50", "p95"), _part.strip().split(", ")):
            _PROFILE_CLAIMS.append((f"{_op}-{_setting}-{_figure}", _row, _pooled(_setting, _op, _figure),
                                    float(_stated.replace(",", "")), 0))
_PROFILE_CLAIMS += [
    ("hook-mixed-off-p50", "workload was 745 ms at both settings", _pooled("off", "hook", "p50"), 745, 0),
    ("hook-mixed-on-p50", "workload was 745 ms at both settings", _pooled("on", "hook", "p50"), 745, 0),
    ("hook-mixed-off-p95", "(p95 779 ms\noff, 774 ms on)", _pooled("off", "hook", "p95"), 779, 0),
    ("hook-mixed-on-p95", "(p95 779 ms\noff, 774 ms on)", _pooled("on", "hook", "p95"), 774, 0),
    ("hook-episode-share", "the episode write took 98.6% of the", _stage_share(11, "hook", "episodes"), 98.6, 1),
    ("hook-requests", "sent 5,622 database requests in", _stage(11, "hook", "pg", "count"), 5622, 0),
    ("hook-transactions", "1,124 transactions, five requests", _stage(11, "hook", "txheld", "count"), 1124, 0),
    ("search-held", "held the search lock for 159 ms", _stage(11, "search_1", "searchheld"), 159, 0),
    ("search-rank", "of which ranking took 143 ms", _stage(11, "search_1", "rank"), 143, 0),
    ("search-new-held", "held it for 261 ms", _stage(11, "search_new_1", "searchheld"), 261, 0),
    ("search-new-embed", "its embedding (97 ms)", _stage(11, "search_new_1", "embed"), 97, 0),
    ("search-tail-cached", "p95 is 7.6 times that of one client for",
     lambda d: d["pooled"]["off"]["search_8"]["p95"] / d["pooled"]["off"]["search_1"]["p95"], 7.6, 1),
    ("search-tail-new", "a cached question and 8.3 times for a new one",
     lambda d: d["pooled"]["off"]["search_new_8"]["p95"] / d["pooled"]["off"]["search_new_1"]["p95"], 8.3, 1),
    ("rerank-mean", "| Mean reranker time in a search (ms) | 1,145 | 553 |", _stage(12, "search", "rerank"), 553, 0),
    ("search-on-tail", "| p95 with eight clients (ms) | 11,086 | 5,765 |", _pooled("on", "search_8", "p95"), 5765, 0),
    ("search-on-p50", "| Search p50 (ms) | 1,498 | 711 |", _pooled("on", "search", "p50"), 711, 0),
]
for _timer, _row in (("seeds", "| Matching entity names against the hits | 29% | 53% |"),
                     ("rank", "| Ranking | 29% | 28% |"), ("embed", "| Embedding | 19% | 3% |"),
                     ("neighbour", "| Neighbourhood lookups | 16% | 10% |")):
    for _op, _part in zip(("recall_new", "recall"), _row.strip("| ").split("|")[1:]):
        _PROFILE_CLAIMS.append((f"share-{_timer}-{_op}", _row, _stage_share(11, _op, _timer),
                                float(_part.strip(" %")), 0))


def _on_over_off(operation: str) -> Callable[[dict], float]:
    return lambda d: _pooled("on", operation, "p50")(d) / _pooled("off", operation, "p50")(d)


def _added_seconds(operation: str) -> Callable[[dict], float]:
    return lambda d: (_pooled("on", operation, "p50")(d) - _pooled("off", operation, "p50")(d)) / 1000


def _timer_excess(cell: int, clean: tuple[int, int], pick: Callable, *operations: str) -> Callable[[dict], float]:
    """How far the means of a run with timers are above its runs without them, in percent."""
    return lambda d: pick(100 * (2 * _run(cell, op, "mean")(d) / sum(_run(c, op, "mean")(d) for c in clean) - 1)
                          for op in operations)


def _traced(operation: str, figure: str, like: str = "") -> Callable[[dict], float]:
    """Per call, in the reranking-off trace of eight calls."""
    return lambda d: sum(s[figure] for s in d["cells"][15]["result"]["trace"][operation]["statements"]
                         if like in s["query"]) / 8


def _disk_commits(pick: Callable, slow: bool) -> Callable[[dict], float]:
    return lambda d: pick([c["commit_ms"] for c in d["cells"] if (c["commit_ms"] > 1) == slow])


def _host_load(pick: Callable) -> Callable[[dict], float]:
    return lambda d: pick(c["result"][when][0] for c in d["cells"] for when in ("load_before", "load_after"))


def _clean_qps(operation: str, pick: Callable) -> Callable[[dict], float]:
    return lambda d: pick(_run(cell, operation, "qps")(d) for cell in (1, 4))


for _setting, _needle, _figures in (
    ("off", "at the default were 99 and 129 ms for a store, 75 and\n"
            "91 ms for a fact set, and 1.9 and 2.1 ms for a fact get.", (99, 129, 75, 91, 1.9, 2.1)),
    ("on", "they were 100 and 120 ms, 76 and 91 ms, and 1.9 and 2.2 ms.", (100, 120, 76, 91, 1.9, 2.2)),
):
    for _index, _stated in enumerate(_figures):
        _op, _figure = ("store", "fact_set", "fact_get")[_index // 2], ("p50", "p95")[_index % 2]
        _PROFILE_CLAIMS.append((f"other-{_setting}-{_op}-{_figure}", _needle, _pooled(_setting, _op, _figure),
                                _stated, int(_op == "fact_get")))
for _op, _stated in (("recall", 2624), ("recall_new", 2733)):
    _PROFILE_CLAIMS.append((f"recall-reranker-{_op}", "| Reranker | 0 | 0 | 2,624 | 2,733 |",
                            _stage(12, _op, "rerank"), _stated, 0))
_FAST = "0.39 to 0.56 ms each before twelve runs"
_SLOW = "2.56 to 2.81 ms before the\n  other five"
_CACHED = "| Search with cached questions, and recall | 3 to 5% |"
_CACHED_OPS = ("search", "search_1", "search_2", "search_4", "search_8", "recall", "recall_new")
_NEW = "| Search with new questions | 3 to 10% |"
_NEW_OPS = ("search_new_1", "search_new_2", "search_new_4", "search_new_8")
_LOADS = "it was three loads each of all entities, all aliases and all links."
_BANK = "The bank held 7,000\nentries, 16,000 facts, 1,100 episodes and 150,000 board events in 334 MB."
_REPEATED = "| Recall p50, p95 (ms) | 5,695, 20,696 | 6,146, 7,084 |"


def _slowest_writer_wait(d: dict) -> float:
    return max(_stage(cell, op, "writewait")(d) for cell in (11, 12) for op in _PROFILE_SEARCH)


def _rows(table: str) -> Callable[[dict], float]:
    """Thousands of rows in the seeded bank. The daemon's first start adds one row to some tables."""
    return lambda d: d["rows"][table] / 1000


_PROFILE_CLAIMS += [
    ("ratio-new", "a search 3.3 times as long for a new question", _on_over_off("search_new_1"), 3.3, 1),
    ("ratio-cached", "4.4 times for a cached one**", _on_over_off("search_1"), 4.4, 1),
    ("added-new", "2.9 s and 2.7 s to a median recall", _added_seconds("recall_new"), 2.9, 1),
    ("added-repeated", "2.9 s and 2.7 s to a median recall", _added_seconds("recall"), 2.7, 1),
    ("recall-headline-new", "takes 4.0 s at the median for a new question",
     lambda d: _pooled("off", "recall_new", "p50")(d) / 1000, 4.0, 1),
    ("recall-headline-repeated", "3.4 s for a repeated one",
     lambda d: _pooled("off", "recall", "p50")(d) / 1000, 3.4, 1),
    ("qps-new-low", "gets 3.8 to 3.9 searches/s", _clean_qps("search_new_1", min), 3.8, 1),
    ("qps-new-high", "gets 3.8 to 3.9 searches/s", _clean_qps("search_new_1", max), 3.9, 1),
    ("qps-cached-low", "6.2 to 6.3 with cached ones", _clean_qps("search_1", min), 6.2, 1),
    ("qps-cached-high", "6.2 to 6.3 with cached ones", _clean_qps("search_1", max), 6.3, 1),
    ("hook-headline-fast", "took 0.74 s here while the disk was fast",
     lambda d: _run(4, "hook", "p50")(d) / 1000, 0.74, 2),
    ("hook-headline-slow", "3.3 s once it had slowed down", lambda d: _run(5, "hook", "p50")(d) / 1000, 3.3, 1),
    ("hook-fastest", "fastest of the 40 calls took 717 ms", _run(5, "hook", "low"), 717, 0),
    ("hook-median-beside-fastest", "took 717 ms and the median\n  3,272 ms", _run(5, "hook", "p50"), 3272, 0),
    ("hook-project", "p50 3,273 ms against 3,272 ms", _run(5, "hook_project", "p50"), 3273, 0),
    ("hook-few-requests", "was 218 requests in 44 transactions", _stage(15, "hook", "pg", "count"), 218, 0),
    ("hook-few-transactions", "was 218 requests in 44 transactions", _stage(15, "hook", "txheld", "count"), 44, 0),
    ("hook-server-time", "PostgreSQL spent 20 ms executing", _traced("hook", "ms"), 20, 0),
    ("recall-server-time", "PostgreSQL spent 44 ms executing", _traced("recall", "ms"), 44, 0),
    ("recall-loads", _LOADS, _traced("recall", "calls", "FROM entities ORDER"), 3, 0),
    ("recall-loads-aliases", _LOADS, _traced("recall", "calls", "FROM entity_aliases ORDER"), 3, 0),
    ("recall-loads-links", _LOADS, _traced("recall", "calls", "FROM edges WHERE"), 3, 0),
    ("recall-searches", "A recall ran about seven searches", _stage(11, "recall", "rank", "count"), 7, 0),
    ("commit-before-off", "took 2.81 ms before the reranking-off run", lambda d: d["cells"][6]["commit_ms"], 2.81, 2),
    ("commit-before-on", "0.43 ms\n  before the reranking-on run", lambda d: d["cells"][7]["commit_ms"], 0.43, 2),
    ("commit-fast-low", _FAST, _disk_commits(min, False), 0.39, 2),
    ("commit-fast-high", _FAST, _disk_commits(max, False), 0.56, 2),
    ("commit-fast-runs", _FAST, _disk_commits(len, False), 12, 0),
    ("commit-slow-low", _SLOW, _disk_commits(min, True), 2.56, 2),
    ("commit-slow-high", _SLOW, _disk_commits(max, True), 2.81, 2),
    ("load-low", "between 2.6 and 7.0", _host_load(min), 2.6, 1),
    ("load-high", "between 2.6 and 7.0", _host_load(max), 7.0, 1),
    ("bank-size", "events in 334 MB", lambda d: d["bytes"] / 1e6, 334, 0),
    ("bank-entries", _BANK, _rows("entries"), 7, 2),
    ("bank-facts", _BANK, _rows("facts"), 16, 2),
    ("bank-episodes", _BANK, _rows("episodes"), 1.1, 2),
    ("bank-events", _BANK, _rows("coordination_events"), 150, 2),
    ("bank-events-compared", "and these had 150,000 and 21,000.", _rows("coordination_events"), 150, 2),
    ("bank-sessions-compared", "and these had 150,000 and 21,000.", _rows("client_sessions"), 21, 2),
    # Stated as under 0.1 ms, so one decimal place is enough.
    ("writer-wait", "lock behind the search lock was under 0.1 ms at every width.", _slowest_writer_wait, 0.0, 1),
    ("compared-qps-2", "| Searches/s, one client | 0.73 | 1.41, 1.43 |", _run(2, "search_1", "qps"), 1.41, 2),
    ("compared-qps-3", "| Searches/s, one client | 0.73 | 1.41, 1.43 |", _run(3, "search_1", "qps"), 1.43, 2),
    ("compared-recall-p50", _REPEATED, _pooled("on", "recall", "p50"), 6146, 0),
    ("compared-recall-p95", _REPEATED, _pooled("on", "recall", "p95"), 7084, 0),
    ("compared-hook", "| Session start p50 (ms) | 773 | 745 |", _pooled("on", "hook", "p50"), 745, 0),
    ("compared-store", "| Store p50 (ms) | 100 | 100 |", _pooled("on", "store", "p50"), 100, 0),
    *((f"overlap-{_name}", _needle, _timer_excess(12, (2, 3), _pick, *_ops), _stated, 0)
      for _name, _needle, _pick, _ops, _stated in (
          ("cached-low", _CACHED, min, _CACHED_OPS, 3), ("cached-high", _CACHED, max, _CACHED_OPS, 5),
          ("new-low", _NEW, min, _NEW_OPS, 3), ("new-high", _NEW, max, _NEW_OPS, 10),
          ("fact-set", "| Fact set, store | 10%, 11% |", max, ("fact_set",), 10),
          ("store", "| Fact set, store | 10%, 11% |", max, ("store",), 11),
          ("hook", "| Session start | 27% |", max, ("hook",), 27))),
    ("no-overlap-most", "within 2% of its runs without timers", _timer_excess(
        11, (1, 4), lambda values: max(map(abs, values)), "store", "fact_set", *_CACHED_OPS, *_NEW_OPS), 2, 0),
    ("no-overlap-fact-get", "and were 25% above", _timer_excess(11, (1, 4), max, "fact_get"), 25, 0),
    ("fact-get-size", "Fact gets take about 2 ms", _pooled("off", "fact_get", "p50"), 2, 0),
    ("valid-runs", "All 17 runs were\nvalid", lambda d: sum(not c["problems"] for c in d["cells"]), 17, 0),
    ("no-overlap-hook", "and 6% above them for session starts", _timer_excess(11, (1, 4), max, "hook"), 6, 0),
]
for _id, _needle, _value, _stated, _places in _PROFILE_CLAIMS:
    CLAIMS.append(Claim(
        id=f"daemon-profile-{_id}", doc=PROFILE_DOC, needle=_needle, artifacts=(DAEMON_PROFILE,),
        value=_value, stated=_stated, places=_places, raw_rows_sha256=_PROFILE_RAW))


def test_beam_range_quotes_match_the_committed_verdict():
    """The evals README quotes three sweep ranges; they must be the
    verdict file's, not a recollection of it."""
    doc = _read_doc(EVALS)
    for artifact, key, quoted in _BEAM_VERDICT_QUOTES:
        verdict = _load_artifact(artifact)
        assert quoted in verdict["structural_findings"][key], (
            f"{artifact}:{key} no longer says {quoted!r}")
        assert quoted.replace("->", "→") in doc, (
            f"{EVALS} no longer quotes the {key} range {quoted!r}")


def _check_raw_rows(claims: list[Claim]) -> None:
    # Freeze the pre-policy exceptions without requiring Git history in CI.
    legacy = []
    for claim in claims:
        digest = claim.raw_rows_sha256
        if digest is None:
            legacy.append((claim.id, claim.artifacts, claim.stated))
        else:
            assert re.fullmatch(r"[0-9a-f]{64}", digest), (
                f"{claim.id}: raw_rows_sha256 must be 64 lowercase hex digits")
    fingerprint = hashlib.sha256(json.dumps(sorted(legacy)).encode()).hexdigest()
    assert fingerprint == "5b066db96a6f4cefe0b0e06a79498100311c6a19a46ac3c752b3d415266c36ff", (
        "The historical claims changed. Supply raw_rows_sha256 on each new Claim "
        "as described in evals/README.md.")


def test_every_published_number_names_a_committed_artifact():
    """A claim whose evidence is untracked cannot be checked by a reader.

    Working-copy-only files count as missing on purpose: `git ls-files`
    ignores them, which is exactly the state a fresh clone sees.
    """
    _check_raw_rows(CLAIMS)
    tracked = _tracked()
    missing = sorted({a for c in CLAIMS for a in c.artifacts
                      if a not in tracked})
    assert not missing, (
        "published benchmark numbers cite evidence that is not committed:\n  "
        + "\n  ".join(missing)
        + "\n\nCommit the summary in the same change as the claim, or drop "
          "the claim from the docs.")


# The two checks below run once per group of guarded documents, not once per
# claim: a case per claim made this file a third of the suite's collected
# cases (2026-10-20 audit: 6,705 of 19,087). Every claim is still checked,
# and a failure names every failing claim id in one message. A document
# outside the named groups falls into "other", so no claim can escape.
CLAIM_GROUPS = (EVALS, CHANGELOG, READ_ME, "docs/guide", "other")


def _claim_group(doc: str) -> str:
    if doc in (EVALS, CHANGELOG, READ_ME):
        return doc
    if doc.startswith("docs/guide/"):
        return "docs/guide"
    return "other"


def _claims_in(group: str) -> list[Claim]:
    claims = [c for c in CLAIMS if _claim_group(c.doc) == group]
    assert claims, f"no claim guards {group}; drop it from CLAIM_GROUPS"
    return claims


def _number_failures(claims: list[Claim]) -> list[str]:
    failures = []
    for claim in claims:
        missing = [a for a in claim.artifacts if not (REPO / a).exists()]
        if missing:
            failures.append(
                f"{claim.id}: missing artifact {', '.join(missing)}")
            continue
        try:  # one broken claim must not hide the rest
            actual = claim.actual()
            matches = (round(actual, claim.places)
                       == round(claim.stated, claim.places))
        except Exception as exc:
            failures.append(
                f"{claim.id}: reading {'+'.join(claim.artifacts)} raised "
                f"{type(exc).__name__}: {exc}")
            continue
        if not matches:
            failures.append(
                f"{claim.id}: {claim.doc} publishes {claim.stated}, but "
                f"{'+'.join(claim.artifacts)} gives {actual:.5f}")
    return failures


def _text_failures(claims: list[Claim]) -> list[str]:
    failures = []
    for claim in claims:
        try:
            text = _read_doc(claim.doc)
        except OSError as exc:
            failures.append(f"{claim.id}: cannot read {claim.doc}: {exc}")
            continue
        if claim.needle not in text:
            failures.append(
                f"{claim.id}: {claim.doc} no longer contains the guarded "
                f"text\n    {claim.needle!r}")
    return failures


def test_every_claim_document_has_a_group():
    assert {_claim_group(c.doc) for c in CLAIMS} <= set(CLAIM_GROUPS)


def test_new_claim_needs_raw_rows_hash():
    from dataclasses import replace

    new = replace(CLAIMS[0], id="new-measurement")
    for digest in (None, "", "g" * 64, "0" * 63):
        with pytest.raises(AssertionError, match="raw_rows_sha256"):
            _check_raw_rows([*CLAIMS, replace(new, raw_rows_sha256=digest)])
    _check_raw_rows([*CLAIMS, replace(new, raw_rows_sha256="ab" * 32)])


def test_claim_ids_are_unique():
    """Failure messages identify a claim by its id alone."""
    seen: set[str] = set()
    dupes = sorted({c.id for c in CLAIMS if c.id in seen or seen.add(c.id)})
    assert not dupes, f"claim ids used more than once: {dupes}"


@pytest.mark.parametrize("group", CLAIM_GROUPS)
def test_published_number_matches_its_artifact(group: str):
    failures = _number_failures(_claims_in(group))
    if failures:
        pytest.fail(
            f"{len(failures)} published number(s) in {group} do not match "
            f"their artifact:\n  " + "\n  ".join(failures), pytrace=False)


@pytest.mark.parametrize("group", CLAIM_GROUPS)
def test_claim_text_still_appears_in_its_doc(group: str):
    """Keeps the guard load-bearing.

    Without this, rewording a table would leave the row above asserting
    against a number no page still shows — green, and guarding nothing.
    """
    failures = _text_failures(_claims_in(group))
    if failures:
        pytest.fail(
            f"{len(failures)} guarded text(s) in {group} are gone:\n  "
            + "\n  ".join(failures)
            + "\nIf the number changed, update this table; if the claim was "
              "dropped, delete its row.", pytrace=False)


def test_grouped_checks_report_every_failing_claim():
    """The per-group checks must name each bad claim, not stop at the first."""
    probe = "evals/results/codex-doorbell-probe-20260928.json"
    spec = "docs/specs/2026-09-12-codex-coordination.md"
    good = Claim(id="good", doc=spec, needle="Acknowledgment",
                 artifacts=(probe,), value=lambda d: 1.0, stated=1.0,
                 places=0)
    wrong = Claim(id="wrong-value", doc=spec, needle="Acknowledgment",
                  artifacts=(probe,), value=lambda d: 1.0, stated=2.0,
                  places=0)
    gone = Claim(id="missing-artifact", doc=spec, needle="Acknowledgment",
                 artifacts=(RESULTS + "no-such-artifact.json",),
                 value=lambda d: 1.0, stated=1.0, places=0)
    broken = Claim(id="broken-accessor", doc=spec, needle="Acknowledgment",
                   artifacts=(probe,), value=lambda d: d["no-such-key"],
                   stated=1.0, places=0)
    null = Claim(id="null-value", doc=spec, needle="Acknowledgment",
                 artifacts=(probe,), value=lambda d: None, stated=1.0,
                 places=0)
    reworded = Claim(id="reworded", doc=spec,
                     needle="text no document contains", artifacts=(probe,),
                     value=lambda d: 1.0, stated=1.0, places=0)
    no_doc = Claim(id="missing-doc", doc="docs/no-such-doc.md",
                   needle="Acknowledgment", artifacts=(probe,),
                   value=lambda d: 1.0, stated=1.0, places=0)
    claims = [good, wrong, gone, broken, null, reworded, no_doc]
    numbers = _number_failures(claims)
    assert [f.split(":")[0] for f in numbers] == [
        "wrong-value", "missing-artifact", "broken-accessor", "null-value"]
    assert "publishes 2.0" in numbers[0]
    assert "no-such-artifact.json" in numbers[1]
    assert "KeyError" in numbers[2]
    assert "TypeError" in numbers[3]
    assert [f.split(":")[0] for f in _text_failures(claims)] == [
        "reworded", "missing-doc"]
    assert _claim_group(spec) == "other"
    assert _claim_group("docs/guide/benchmarks.md") == "docs/guide"


# ── the review-queue judge gates (2026-09-02) ─────────────────────────────
# The CHANGELOG publishes the two-vote merge gates and the single-vote
# accept precision they replace; all three come from the scrubbed panel
# artifact (labels + votes), never from the private evidence pack.
PANEL_0902 = "evals/results/queue-judge-panel-20260902.json"
LADDER_0914 = "evals/results/queue-judge-terra-high-20260914.json"
for _cid, _val, _stated in [
    ("queue-terra-0914-calls", lambda d: d["calls_completed"], 54),
    ("queue-terra-0914-categories", lambda d: len(d["queues"]), 5),
    ("queue-terra-0914-failures", lambda d: d["calls_failed"], 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG,
        needle="54 calls across five review categories",
        artifacts=(LADDER_0914,), value=_val, stated=_stated, places=0))

for _cid, _needle, _val, _stated, _places in [
    ("queue-judge-two-vote-reject-n", "two-vote rejects 8/8",
     lambda d: d["merge_gate_table"]["R2_two_vote_reject_mean_ge0.7"]["n"], 8, 0),
    ("queue-judge-two-vote-reject-bad", "two-vote rejects 8/8",
     lambda d: len(d["merge_gate_table"]["R2_two_vote_reject_mean_ge0.7"]["bad"]), 0, 0),
    ("queue-judge-two-vote-accept-n", "non-low-differential accepts 6/6",
     lambda d: d["merge_gate_table"]["A4_two_vote_accept_mean_ge0.6_not_lowdiff"]["n"], 6, 0),
    ("queue-judge-two-vote-accept-bad", "non-low-differential accepts 6/6",
     lambda d: len(d["merge_gate_table"]["A4_two_vote_accept_mean_ge0.6_not_lowdiff"]["bad"]), 0, 0),
    ("queue-judge-single-accept-precision", "same rows 0.74",
     lambda d: d["single_vote_accept_precision"]["shadow_opus"]["precision"], 0.74, 2),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(PANEL_0902,),
        value=_val, stated=_stated, places=_places))

LADDER_0902 = "evals/results/queue-judge-ladder-20260902.json"


def _ladder(queue, metric, field):
    return lambda d: d["arms"]["opus-r2"]["queues"][queue][metric][field]


for _cid, _needle, _val, _stated in [
    ("queue-ladder-link-accept-n", "link auto-accept 4/4", _ladder("links", "auto_accept", "n"), 4),
    ("queue-ladder-link-accept-bad", "link auto-accept 4/4", _ladder("links", "auto_accept", "bad"), 0),
    ("queue-ladder-link-reject-n", "auto-reject 5/5", _ladder("links", "auto_reject", "n"), 5),
    ("queue-ladder-link-reject-bad", "auto-reject 5/5", _ladder("links", "auto_reject", "bad"), 0),
    ("queue-ladder-junk-delete-n", "evidence bar 6/6", _ladder("junk", "auto_delete_under_bar", "n"), 6),
    ("queue-ladder-junk-delete-bad", "evidence bar 6/6", _ladder("junk", "auto_delete_under_bar", "bad"), 0),
    ("queue-ladder-junk-keep-n", "auto-keep 7/7", _ladder("junk", "auto_keep", "n"), 7),
    ("queue-ladder-curation-distinct-n", "auto-distinct 21/21", _ladder("curation", "auto_distinct", "n"), 21),
    ("queue-ladder-curation-distinct-bad", "auto-distinct 21/21", _ladder("curation", "auto_distinct", "bad"), 0),
    ("queue-ladder-candidate-propose-n", "auto-propose 7/8", _ladder("candidates", "auto_propose", "n"), 8),
    ("queue-ladder-candidate-propose-bad", "auto-propose 7/8", _ladder("candidates", "auto_propose", "bad"), 1),
    ("queue-ladder-candidate-dismiss-n", "auto-dismiss 15/16", _ladder("candidates", "auto_dismiss", "n"), 16),
    ("queue-ladder-candidate-dismiss-bad", "auto-dismiss 15/16", _ladder("candidates", "auto_dismiss", "bad"), 1),
    ("queue-ladder-merge-two-vote-accept-n", "accept 4/4", _ladder("merges", "two_vote_accept_not_lowdiff", "n"), 4),
    ("queue-ladder-merge-two-vote-accept-bad", "accept 4/4", _ladder("merges", "two_vote_accept_not_lowdiff", "bad"), 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(LADDER_0902,),
        value=_val, stated=_stated, places=0))
# The 2026-09-03 full-length-evidence rerun (same 63 rows, snippets
# recovered at full length, judge cap 3000) — a NEGATIVE result that keeps
# judge_snippet_max_chars at 240; every number the CHANGELOG cites for it,
# plus the 2026-09-02 comparators, is read from the artifacts.
LADDER_0903 = "evals/results/queue-judge-ladder-20260903-fulllen.json"


def _ladder_0903(metric, field):
    return lambda d: d["arms"]["opus-r2-fulllen"]["queues"]["merges"][metric][field]


def _disagreeing_rows(arm):
    return lambda d: sum(
        1 for r in d["arms"][arm]["queues"]["merges"]["per_row"]
        if len({v["verdict"] for v in r["votes"] if v}) > 1)


for _cid, _needle, _art, _val, _stated, _places in [
    ("fulllen-accept-precision", "fell to 0.70", LADDER_0903,
     _ladder_0903("accept_precision", "precision"), 0.70, 2),
    ("fulllen-accept-precision-clipped", "from 0.85 on clipped", LADDER_0902,
     _ladder("merges", "accept_precision", "precision"), 0.85, 2),
    ("fulllen-two-vote-accept-n", "passed 6/7", LADDER_0903,
     _ladder_0903("two_vote_accept_not_lowdiff", "n"), 7, 0),
    ("fulllen-two-vote-accept-bad", "passed 6/7", LADDER_0903,
     _ladder_0903("two_vote_accept_not_lowdiff", "bad"), 1, 0),
    ("fulllen-two-vote-reject-n", "7/7 two-vote", LADDER_0903,
     _ladder_0903("two_vote_reject", "n"), 7, 0),
    ("fulllen-two-vote-reject-bad", "7/7 two-vote", LADDER_0903,
     _ladder_0903("two_vote_reject", "bad"), 0, 0),
    ("fulllen-disagreement", "6/63 rows", LADDER_0903,
     _disagreeing_rows("opus-r2-fulllen"), 6, 0),
    ("fulllen-disagreement-clipped", "2/63) — the delta", LADDER_0902,
     _disagreeing_rows("opus-r2"), 2, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))

# The merge judge's relate (2026-09-30): a reject may name a relation.
# The shipped design (reject + optional relation) against the 2026-09-29
# baseline scored by the same script, Opus 5.5 first opinion and Sonnet 5.5
# second; and the retired first design (relate as its own verdict).
RELATE_CROSS = "evals/results/queue-judge-cross-20260930-relate.json"
ANNOT_OPUS = "evals/results/queue-judge-ladder-20260930-relate-annot-opus55.json"
ANNOT_SONNET = "evals/results/queue-judge-ladder-20260930-relate-annot-sonnet55.json"
ANNOT_CROSS = "evals/results/queue-judge-cross-20260930-relate-annot.json"
RELATE_BASE = "evals/results/queue-judge-cross-20260929-relate-baseline.json"
OPUS55_BASE = "evals/results/queue-judge-ladder-20260929-opus55.json"
SONNET55_BASE = "evals/results/queue-judge-ladder-20260929-sonnet55.json"


def _relate_arm(arm, *path):
    def get(d):
        v = d["arms"][arm]["queues"]["merges"]
        for key in path:
            v = v[key]
        return v
    return get


def _relate_cross(rep, gate, field):
    return lambda d: d["replicates"][rep][gate][field]


def _path(rep, field):
    return lambda d: d["production_path"][rep][field]


def _splits(rep):
    return lambda d: d["replicates"][rep]["splits"]["n"]


def _conf(arm, verdict, field):
    return lambda d: d["vote_confidence"][arm][verdict][field]


def _named(arm, relation):
    return lambda d: d["relations"][arm][relation]


_RC = "two_vote_reject_class"
_AC = "two_vote_accept_not_lowdiff"
_ANNOT_O, _ANNOT_S = "opus-5-5-relate-annot", "sonnet-5-5-relate-annot"
for _cid, _needle, _art, _val, _stated, _places in [
    ("annot-path-r1-applied", "the rejects applied are 18/18 and 21/21", ANNOT_CROSS, _path(0, "applied"), 18, 0),
    ("annot-path-r1-bad", "the rejects applied are 18/18 and 21/21", ANNOT_CROSS, _path(0, "bad"), 0, 0),
    ("annot-path-r2-applied", "the rejects applied are 18/18 and 21/21", ANNOT_CROSS, _path(1, "applied"), 21, 0),
    ("annot-path-r2-bad", "the rejects applied are 18/18 and 21/21", ANNOT_CROSS, _path(1, "bad"), 0, 0),
    ("annot-base-path-r1", "against the baseline's 18 and", RELATE_BASE, _path(0, "applied"), 18, 0),
    ("annot-base-path-r2", "17. Of the rows both models rejected", RELATE_BASE, _path(1, "applied"), 17, 0),
    ("annot-links-r1", "rejected, 17 and 21 carry a relation", ANNOT_CROSS, _relate_cross(0, _RC, "links_filed"), 17, 0),
    ("annot-links-r2", "rejected, 17 and 21 carry a relation", ANNOT_CROSS, _relate_cross(1, _RC, "links_filed"), 21, 0),
    ("annot-links-r1-panel", "(12 and 16 on pairs the panel", ANNOT_CROSS,
     _relate_cross(0, _RC, "links_on_panel_relate"), 12, 0),
    ("annot-links-r2-panel", "(12 and 16 on pairs the panel", ANNOT_CROSS,
     _relate_cross(1, _RC, "links_on_panel_relate"), 16, 0),
    ("annot-opus-relate-mean", "average 0.70 (Opus 5.5) and", ANNOT_CROSS,
     _conf(_ANNOT_O, "relate", "mean"), 0.70, 2),
    ("annot-sonnet-relate-mean", "0.71 (Sonnet 5.5) confidence", ANNOT_CROSS,
     _conf(_ANNOT_S, "relate", "mean"), 0.71, 2),
    ("annot-opus-relate-at-gate", "confidence, and 12 and 23 of them", ANNOT_CROSS,
     _conf(_ANNOT_O, "relate", "ge_reject_gate"), 12, 0),
    ("annot-sonnet-relate-at-gate", "confidence, and 12 and 23 of them", ANNOT_CROSS,
     _conf(_ANNOT_S, "relate", "ge_reject_gate"), 23, 0),
    ("annot-opus-relation-match", "on 21 of 41 relate votes", ANNOT_OPUS,
     _relate_arm(_ANNOT_O, "relate", "panel_relate_rows", "relation_match"), 21, 0),
    ("annot-opus-panel-relate-votes", "on 21 of 41 relate votes", ANNOT_OPUS,
     _relate_arm(_ANNOT_O, "relate", "on_panel_verdict", "relate"), 41, 0),
    ("annot-sonnet-relation-match", "relate votes (Opus 5.5) and 21 of 44", ANNOT_SONNET,
     _relate_arm(_ANNOT_S, "relate", "panel_relate_rows", "relation_match"), 21, 0),
    ("annot-sonnet-panel-relate-votes", "relate votes (Opus 5.5) and 21 of 44", ANNOT_SONNET,
     _relate_arm(_ANNOT_S, "relate", "on_panel_verdict", "relate"), 44, 0),
    ("annot-opus-related-to", "named on 29 of 61 and 35 of 68", ANNOT_CROSS,
     _named(_ANNOT_O, "related-to"), 29, 0),
    ("annot-opus-relate-votes", "named on 29 of 61 and 35 of 68", ANNOT_CROSS,
     _conf(_ANNOT_O, "relate", "n"), 61, 0),
    ("annot-sonnet-related-to", "named on 29 of 61 and 35 of 68", ANNOT_CROSS,
     _named(_ANNOT_S, "related-to"), 35, 0),
    ("annot-sonnet-relate-votes", "named on 29 of 61 and 35 of 68", ANNOT_CROSS,
     _conf(_ANNOT_S, "relate", "n"), 68, 0),
    ("annot-path-r1-single", "(7 and 6, against the", ANNOT_CROSS, _path(0, "single"), 7, 0),
    ("annot-path-r2-single", "(7 and 6, against the", ANNOT_CROSS, _path(1, "single"), 6, 0),
    ("annot-base-path-r1-single", "baseline's 8 and 9)", RELATE_BASE, _path(0, "single"), 8, 0),
    ("annot-base-path-r2-single", "baseline's 8 and 9)", RELATE_BASE, _path(1, "single"), 9, 0),
    ("annot-cross-accept-r1-n", "accepts are 4/5 and 5/5", ANNOT_CROSS, _relate_cross(0, _AC, "n"), 5, 0),
    ("annot-cross-accept-r1-bad", "accepts are 4/5 and 5/5", ANNOT_CROSS, _relate_cross(0, _AC, "bad"), 1, 0),
    ("annot-cross-accept-r2-n", "accepts are 4/5 and 5/5", ANNOT_CROSS, _relate_cross(1, _AC, "n"), 5, 0),
    ("annot-cross-accept-r2-bad", "accepts are 4/5 and 5/5", ANNOT_CROSS, _relate_cross(1, _AC, "bad"), 0, 0),
    ("annot-base-accept-r1-n", "baseline's 6/7 and 6/7", RELATE_BASE, _relate_cross(0, _AC, "n"), 7, 0),
    ("annot-base-accept-r1-bad", "baseline's 6/7 and 6/7", RELATE_BASE, _relate_cross(0, _AC, "bad"), 1, 0),
    ("annot-base-accept-r2-n", "baseline's 6/7 and 6/7", RELATE_BASE, _relate_cross(1, _AC, "n"), 7, 0),
    ("annot-base-accept-r2-bad", "baseline's 6/7 and 6/7", RELATE_BASE, _relate_cross(1, _AC, "bad"), 1, 0),
    ("annot-opus-accept-n", "precision per arm is 19/23", ANNOT_OPUS,
     _relate_arm(_ANNOT_O, "accept_precision", "n"), 23, 0),
    ("annot-opus-accept-bad", "precision per arm is 19/23", ANNOT_OPUS,
     _relate_arm(_ANNOT_O, "accept_precision", "bad"), 4, 0),
    ("annot-sonnet-accept-n", "precision per arm is 19/23", ANNOT_SONNET,
     _relate_arm(_ANNOT_S, "accept_precision", "n"), 23, 0),
    ("annot-sonnet-accept-bad", "precision per arm is 19/23", ANNOT_SONNET,
     _relate_arm(_ANNOT_S, "accept_precision", "bad"), 4, 0),
    ("annot-base-opus-accept-n", "the baseline's 20/24 and 19/24", OPUS55_BASE,
     _relate_arm("opus-5-5", "accept_precision", "n"), 24, 0),
    ("annot-base-opus-accept-bad", "the baseline's 20/24 and 19/24", OPUS55_BASE,
     _relate_arm("opus-5-5", "accept_precision", "bad"), 4, 0),
    ("annot-base-sonnet-accept-n", "the baseline's 20/24 and 19/24", SONNET55_BASE,
     _relate_arm("sonnet-5-5", "accept_precision", "n"), 24, 0),
    ("annot-base-sonnet-accept-bad", "the baseline's 20/24 and 19/24", SONNET55_BASE,
     _relate_arm("sonnet-5-5", "accept_precision", "bad"), 5, 0),
    ("annot-sonnet-reject-n", "majority rejects are 29/34 correct", ANNOT_SONNET,
     _relate_arm(_ANNOT_S, "reject_precision", "n"), 34, 0),
    ("annot-sonnet-reject-bad", "majority rejects are 29/34 correct", ANNOT_SONNET,
     _relate_arm(_ANNOT_S, "reject_precision", "bad"), 5, 0),
    ("annot-base-sonnet-reject-n", "baseline's 32/35:", SONNET55_BASE,
     _relate_arm("sonnet-5-5", "reject_precision", "n"), 35, 0),
    ("annot-base-sonnet-reject-bad", "baseline's 32/35:", SONNET55_BASE,
     _relate_arm("sonnet-5-5", "reject_precision", "bad"), 3, 0),
    ("annot-sonnet-relate-on-accept", "relation on 8 votes", ANNOT_SONNET,
     _relate_arm(_ANNOT_S, "relate", "on_label", "accept"), 8, 0),
    ("annot-base-splits-r1", "rise from 5 and 5 to 6 and 7", RELATE_BASE, _splits(0), 5, 0),
    ("annot-base-splits-r2", "rise from 5 and 5 to 6 and 7", RELATE_BASE, _splits(1), 5, 0),
    ("annot-splits-r1", "rise from 5 and 5 to 6 and 7", ANNOT_CROSS, _splits(0), 6, 0),
    ("annot-splits-r2", "rise from 5 and 5 to 6 and 7", ANNOT_CROSS, _splits(1), 7, 0),
    # The retired first design, kept as the record.
    ("relate-cross-reject-r1-n", "fell to 5/5 and 9/9", RELATE_CROSS, _relate_cross(0, _RC, "n"), 5, 0),
    ("relate-cross-reject-r1-bad", "fell to 5/5 and 9/9", RELATE_CROSS, _relate_cross(0, _RC, "bad"), 0, 0),
    ("relate-cross-reject-r2-n", "fell to 5/5 and 9/9", RELATE_CROSS, _relate_cross(1, _RC, "n"), 9, 0),
    ("relate-cross-reject-r2-bad", "fell to 5/5 and 9/9", RELATE_CROSS, _relate_cross(1, _RC, "bad"), 0, 0),
    ("relate-votes-total", "none of the 85 relate votes", RELATE_CROSS,
     lambda d: sum(a["relate"]["n"] for a in d["vote_confidence"].values()), 85, 0),
    ("relate-votes-at-gate", "none of the 85 relate votes", RELATE_CROSS,
     lambda d: sum(a["relate"]["ge_reject_gate"] for a in d["vote_confidence"].values()), 0, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))


# The 2026-09-29 merge-detector replay: the dream-alias screen's filing
# numbers under the merge veto and the recalibrated cosine threshold.
REPLAY_0929 = "evals/results/merge-detector-replay-20260929.json"


def _alias(block, field):
    return lambda d: d["by_detector"]["dream-alias"][block][field]


def _alias_at(t, field):
    def pick(d):
        (row,) = [c for c in d["dream_alias_threshold_curve_after_veto"]
                  if c["min_cosine"] == t]
        return row["filed"]["n"] if field == "filed" else row[field]
    return pick


for _cid, _needle, _val, _stated, _places in [
    ("replay-alias-filed", "had filed 574 proposals", _alias("all", "n"), 574, 0),
    ("replay-alias-accepted", "(16 accepted, 524 rejected, 34 left)",
     _alias("all", "accept"), 16, 0),
    ("replay-alias-rejected", "(16 accepted, 524 rejected, 34 left)",
     _alias("all", "reject"), 524, 0),
    ("replay-alias-left", "(16 accepted, 524 rejected, 34 left)",
     _alias("all", "leave"), 34, 0),
    ("replay-alias-vetoed", "vetoes 36 of its rejected proposals and none",
     _alias("vetoed", "reject"), 36, 0),
    ("replay-alias-vetoed-accepts", "vetoes 36 of its rejected proposals and none",
     _alias("vetoed", "accept"), 0, 0),
    ("replay-alias-after-veto", "keeps 420 of the remaining 538",
     _alias("passes_veto", "n"), 538, 0),
    ("replay-alias-at-07", "keeps 420 of the remaining 538",
     _alias_at(0.7, "filed"), 420, 0),
    ("replay-alias-lost-at-07", "loses one accepted paraphrase (cosine 0.655)",
     _alias_at(0.7, "accepts_lost"), 1, 0),
    ("replay-alias-lost-score", "loses one accepted paraphrase (cosine 0.655)",
     lambda d: min(r["similarity"] for r in d["rows"]
                   if r["detector"] == "dream-alias" and not r["veto"]
                   and r["verdict"] == "accept"), 0.655, 3),
    ("replay-alias-at-08", "0.8 would keep 194 but lose 6",
     _alias_at(0.8, "filed"), 194, 0),
    ("replay-alias-lost-at-08", "0.8 would keep 194 but lose 6",
     _alias_at(0.8, "accepts_lost"), 6, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(REPLAY_0929,),
        value=_val, stated=_stated, places=_places))

CLAIMS.append(Claim(
    id="queue-ladder-curation-keep-precision", doc=CHANGELOG,
    needle="precision was 0.5625", artifacts=(LADDER_0902,),
    value=_ladder("curation", "duplicate_keep_precision", "precision"),
    stated=0.5625, places=4))

# The 2026-09-29 judge swap (Opus 5.5 first, Sonnet 5.5 second): the
# cross-model gates come from evals/cross_judge_gates.py's artifact, the
# per-queue numbers from the Opus 5.5 ladder arm, the contested row's panel
# confidence from the scrubbed panel.
CROSS_0929 = "evals/results/queue-judge-cross-20260929.json"
OPUS55_0929 = "evals/results/queue-judge-ladder-20260929-opus55.json"


def _pair(arm, rep, gate, field):
    return lambda d: d["pairs"][arm]["replicates"][rep][gate][field]


def _opus55(queue, metric, field):
    return lambda d: d["arms"]["opus-5-5"]["queues"][queue][metric][field]


LADDERS_0929 = tuple(
    f"evals/results/queue-judge-ladder-20260929-{t}.json"
    for t in ("opus55", "sonnet55", "fable51", "astra", "sol", "luna"))


def _arms_accepting(rid):
    def count(*docs):
        return sum(
            1 for d in docs for a in d["arms"].values()
            for r in a["queues"]["merges"]["per_row"]
            if r["id"] == rid and r["votes"][0]
            and r["votes"][0]["verdict"] == "accept")
    return count


CLAIMS.append(Claim(
    id="cross-contested-row-accepting-arms", doc=CHANGELOG,
    needle="accepted by five of the six arms", artifacts=LADDERS_0929,
    value=_arms_accepting(2016), stated=5, places=0))

for _cid, _needle, _art, _val, _stated in [
    ("cross-sonnet-reject-n", "two-vote rejects 18/18", CROSS_0929,
     _pair("sonnet55", 0, "two_vote_reject", "n"), 18),
    ("cross-sonnet-reject-bad", "two-vote rejects 18/18", CROSS_0929,
     _pair("sonnet55", 0, "two_vote_reject", "bad"), 0),
    ("cross-sonnet-reject-r2-n", "(17/17 on the second replicate)", CROSS_0929,
     _pair("sonnet55", 1, "two_vote_reject", "n"), 17),
    ("cross-sonnet-reject-r2-bad", "(17/17 on the second replicate)", CROSS_0929,
     _pair("sonnet55", 1, "two_vote_reject", "bad"), 0),
    ("cross-sonnet-accept-n", "non-low-differential accepts 6/7", CROSS_0929,
     _pair("sonnet55", 0, "two_vote_accept_not_lowdiff", "n"), 7),
    ("cross-sonnet-accept-bad", "non-low-differential accepts 6/7", CROSS_0929,
     _pair("sonnet55", 0, "two_vote_accept_not_lowdiff", "bad"), 1),
    ("cross-sonnet-accept-miss-row", "panel row 2016", CROSS_0929,
     lambda d: d["pairs"]["sonnet55"]["replicates"][0]
     ["two_vote_accept_not_lowdiff"]["bad_ids"][0], 2016),
    ("cross-contested-panel-confidence", "panel confidence 0.62", PANEL_0902,
     lambda d: next(r["panel_confidence"] for r in d["merges"] if r["id"] == 2016),
     0.62),
    ("cross-astra-reject-n", "Astra 25/26", CROSS_0929,
     _pair("astra", 0, "two_vote_reject", "n"), 26),
    ("cross-astra-reject-bad", "Astra 25/26", CROSS_0929,
     _pair("astra", 0, "two_vote_reject", "bad"), 1),
    ("cross-sol-reject-n", "Sol 27/30", CROSS_0929,
     _pair("sol", 0, "two_vote_reject", "n"), 30),
    ("cross-sol-reject-bad", "Sol 27/30", CROSS_0929,
     _pair("sol", 0, "two_vote_reject", "bad"), 3),
    ("cross-luna-reject-n", "Luna 25/28", CROSS_0929,
     _pair("luna", 0, "two_vote_reject", "n"), 28),
    ("cross-luna-reject-bad", "Luna 25/28", CROSS_0929,
     _pair("luna", 0, "two_vote_reject", "bad"), 3),
    ("cross-astra-calibration-at-gate", "55 of 55 Astra reject votes", CROSS_0929,
     lambda d: d["calibration"]["astra"]["at_or_above_reject_gate"], 55),
    ("cross-astra-calibration-total", "55 of 55 Astra reject votes", CROSS_0929,
     lambda d: d["calibration"]["astra"]["reject_votes"], 55),
    ("cross-opus55-calibration-at-gate", "Opus 5.5: 17 of 67", CROSS_0929,
     lambda d: d["calibration"]["opus55"]["at_or_above_reject_gate"], 17),
    ("cross-opus55-calibration-total", "Opus 5.5: 17 of 67", CROSS_0929,
     lambda d: d["calibration"]["opus55"]["reject_votes"], 67),
    ("cross-splits-n", "On the 7 rows where", CROSS_0929,
     lambda d: d["splits"]["n"], 7),
    ("cross-splits-fable", "Fable 5.1 matched the label 6 times", CROSS_0929,
     lambda d: d["splits"]["correct_by_arm"]["fable51"], 6),
    ("cross-splits-opus", "(Opus 5.5 4, Sonnet 5.5 3)", CROSS_0929,
     lambda d: d["splits"]["correct_by_arm"]["opus55"], 4),
    ("cross-splits-sonnet", "(Opus 5.5 4, Sonnet 5.5 3)", CROSS_0929,
     lambda d: d["splits"]["correct_by_arm"]["sonnet55"], 3),
    ("opus55-link-accept-n", "link auto-accept 3/3", OPUS55_0929,
     _opus55("links", "auto_accept", "n"), 3),
    ("opus55-link-accept-bad", "link auto-accept 3/3", OPUS55_0929,
     _opus55("links", "auto_accept", "bad"), 0),
    ("opus55-link-reject-n", "3/3 and auto-reject 5/5,", OPUS55_0929,
     _opus55("links", "auto_reject", "n"), 5),
    ("opus55-link-reject-bad", "3/3 and auto-reject 5/5,", OPUS55_0929,
     _opus55("links", "auto_reject", "bad"), 0),
    ("opus55-junk-keep-n", "junk auto-keep 8/8", OPUS55_0929,
     _opus55("junk", "auto_keep", "n"), 8),
    ("opus55-junk-keep-bad", "junk auto-keep 8/8", OPUS55_0929,
     _opus55("junk", "auto_keep", "bad"), 0),
    ("opus55-junk-delete-n", "auto-delete under the bar 6/6", OPUS55_0929,
     _opus55("junk", "auto_delete_under_bar", "n"), 6),
    ("opus55-junk-delete-bad", "auto-delete under the bar 6/6", OPUS55_0929,
     _opus55("junk", "auto_delete_under_bar", "bad"), 0),
    ("opus55-curation-distinct-n", "curation auto-distinct 25/25", OPUS55_0929,
     _opus55("curation", "auto_distinct", "n"), 25),
    ("opus55-curation-distinct-bad", "curation auto-distinct 25/25", OPUS55_0929,
     _opus55("curation", "auto_distinct", "bad"), 0),
    ("opus55-curation-keep-n", "keep-side precision 8/11", OPUS55_0929,
     _opus55("curation", "duplicate_keep_precision", "n"), 11),
    ("opus55-curation-keep-bad", "keep-side precision 8/11", OPUS55_0929,
     _opus55("curation", "duplicate_keep_precision", "bad"), 3),
    ("opus55-candidate-dismiss-n", "candidate auto-dismiss 20/24", OPUS55_0929,
     _opus55("candidates", "auto_dismiss", "n"), 24),
    ("opus55-candidate-dismiss-bad", "candidate auto-dismiss 20/24", OPUS55_0929,
     _opus55("candidates", "auto_dismiss", "bad"), 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=2 if isinstance(_stated, float) else 0))


# ── docs-currency pass (2026-09-04, v0.15.0): the same review-queue judge
# and v35-label numbers, re-stated in evals/README.md's own prose and in
# docs/guide/security-posture.md's mechanism table. Same artifacts, new
# needles — the CHANGELOG rows above guard the historical entry, these
# guard the pages a reader actually lands on.
SECURITY = "docs/guide/security-posture.md"

for _cid, _needle, _val, _stated, _places in [
    ("evals-queue-ladder-merge-two-vote-reject-n",
     "merge two-vote reject\n8/8, two-vote non-low-differential accept 4/4;",
     _ladder("merges", "two_vote_reject", "n"), 8, 0),
    ("evals-queue-ladder-merge-two-vote-reject-bad",
     "merge two-vote reject\n8/8, two-vote non-low-differential accept 4/4;",
     _ladder("merges", "two_vote_reject", "bad"), 0, 0),
    ("evals-queue-ladder-merge-two-vote-accept-n",
     "merge two-vote reject\n8/8, two-vote non-low-differential accept 4/4;",
     _ladder("merges", "two_vote_accept_not_lowdiff", "n"), 4, 0),
    ("evals-queue-ladder-merge-two-vote-accept-bad",
     "merge two-vote reject\n8/8, two-vote non-low-differential accept 4/4;",
     _ladder("merges", "two_vote_accept_not_lowdiff", "bad"), 0, 0),
    ("evals-queue-ladder-link-accept-n", "link auto-accept 4/4,\nauto-reject 5/5;",
     _ladder("links", "auto_accept", "n"), 4, 0),
    ("evals-queue-ladder-link-accept-bad", "link auto-accept 4/4,\nauto-reject 5/5;",
     _ladder("links", "auto_accept", "bad"), 0, 0),
    ("evals-queue-ladder-link-reject-n", "link auto-accept 4/4,\nauto-reject 5/5;",
     _ladder("links", "auto_reject", "n"), 5, 0),
    ("evals-queue-ladder-link-reject-bad", "link auto-accept 4/4,\nauto-reject 5/5;",
     _ladder("links", "auto_reject", "bad"), 0, 0),
    ("evals-queue-ladder-junk-delete-n",
     "auto-delete-under-the-evidence-bar 6/6, auto-keep\n7/7;",
     _ladder("junk", "auto_delete_under_bar", "n"), 6, 0),
    ("evals-queue-ladder-junk-delete-bad",
     "auto-delete-under-the-evidence-bar 6/6, auto-keep\n7/7;",
     _ladder("junk", "auto_delete_under_bar", "bad"), 0, 0),
    ("evals-queue-ladder-junk-keep-n",
     "auto-delete-under-the-evidence-bar 6/6, auto-keep\n7/7;",
     _ladder("junk", "auto_keep", "n"), 7, 0),
    ("evals-queue-ladder-candidate-propose-n",
     "candidate auto-propose 7/8, auto-dismiss 15/16;",
     _ladder("candidates", "auto_propose", "n"), 8, 0),
    ("evals-queue-ladder-candidate-propose-bad",
     "candidate auto-propose 7/8, auto-dismiss 15/16;",
     _ladder("candidates", "auto_propose", "bad"), 1, 0),
    ("evals-queue-ladder-candidate-dismiss-n",
     "candidate auto-propose 7/8, auto-dismiss 15/16;",
     _ladder("candidates", "auto_dismiss", "n"), 16, 0),
    ("evals-queue-ladder-candidate-dismiss-bad",
     "candidate auto-propose 7/8, auto-dismiss 15/16;",
     _ladder("candidates", "auto_dismiss", "bad"), 1, 0),
    ("evals-queue-ladder-curation-distinct-n", "curation\nauto-distinct 21/21",
     _ladder("curation", "auto_distinct", "n"), 21, 0),
    ("evals-queue-ladder-curation-distinct-bad", "curation\nauto-distinct 21/21",
     _ladder("curation", "auto_distinct", "bad"), 0, 0),
    ("evals-queue-ladder-curation-keep-precision",
     "keep-side precision is only 0.5625,",
     _ladder("curation", "duplicate_keep_precision", "precision"), 0.5625, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(LADDER_0902,),
        value=_val, stated=_stated, places=_places))

CLAIMS.append(Claim(
    id="evals-fulllen-accept-precision", doc=EVALS,
    needle="accept precision\nfell to 0.70 (from 0.85 clipped)",
    artifacts=(LADDER_0903,),
    value=_ladder_0903("accept_precision", "precision"),
    stated=0.70, places=2))
CLAIMS.append(Claim(
    id="evals-fulllen-accept-precision-clipped", doc=EVALS,
    needle="accept precision\nfell to 0.70 (from 0.85 clipped)",
    artifacts=(LADDER_0902,),
    value=_ladder("merges", "accept_precision", "precision"),
    stated=0.85, places=2))

# The v35 label-heuristic companion paragraph on the same page (86/73/0.85
# on the live bank, 8/8 on the chip-5 BEAM chat-text bank) — LABEL_AUDIT_0903
# and LABEL_AUDIT_0903_BEAM, _LA_SHIPPED already defined above.
_EVALS_LA_LIVE = "shipped rule fires on 86 facts, of which 73 read as a genuine rule (0.85\nprecision), on 1 of 869 entries;"
for _cid, _val, _stated, _places in [
    ("evals-label-fix-live-hits", lambda d: _LA_SHIPPED(d)["fact_hits"], 86, 0),
    ("evals-label-fix-live-genuine", lambda d: _LA_SHIPPED(d)["judged_genuine"], 73, 0),
    ("evals-label-fix-live-precision", lambda d: _LA_SHIPPED(d)["precision"], 0.85, 2),
    ("evals-label-fix-live-entries", lambda d: _LA_SHIPPED(d)["entry_hits"], 1, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_EVALS_LA_LIVE, artifacts=(LABEL_AUDIT_0903,),
        value=_val, stated=_stated, places=_places))

CLAIMS.append(Claim(
    id="evals-label-fix-live-sample-entries", doc=EVALS,
    needle="On the live bank (2026-09-03, 869 entries / 5,435 current facts)",
    artifacts=(LABEL_AUDIT_0903,),
    value=lambda d: d["sample"]["current_entries"], stated=869, places=0))
CLAIMS.append(Claim(
    id="evals-label-fix-live-sample-facts", doc=EVALS,
    needle="On the live bank (2026-09-03, 869 entries / 5,435 current facts)",
    artifacts=(LABEL_AUDIT_0903,),
    value=lambda d: d["sample"]["current_facts"], stated=5435, places=0))

_EVALS_LA_BEAM = "1,099\ncurrent facts) it fires on 8 values, all 8 genuine."
CLAIMS.append(Claim(
    id="evals-label-fix-beam-hits", doc=EVALS, needle=_EVALS_LA_BEAM,
    artifacts=(LABEL_AUDIT_0903_BEAM,),
    value=lambda d: _LA_SHIPPED(d)["fact_hits"], stated=8, places=0))
CLAIMS.append(Claim(
    id="evals-label-fix-beam-genuine", doc=EVALS, needle=_EVALS_LA_BEAM,
    artifacts=(LABEL_AUDIT_0903_BEAM,),
    value=lambda d: _LA_SHIPPED(d)["judged_genuine"], stated=8, places=0))
CLAIMS.append(Claim(
    id="evals-label-fix-beam-facts", doc=EVALS, needle=_EVALS_LA_BEAM,
    artifacts=(LABEL_AUDIT_0903_BEAM,),
    value=lambda d: d["sample"]["current_facts"], stated=1099, places=0))

# The chip-5 paired regression-gate paragraph (evals/README.md, mirrors the
# CHANGELOG entry) — LADDER_CHIP5 / BEAM_CHIP5_PAIRED, _rung_identical /
# _paired already defined above.
CLAIMS.append(Claim(
    id="evals-chip5-ladder-floor-identical", doc=EVALS,
    needle="verdict-identical on both rungs, as predicted",
    artifacts=(LADDER_CHIP5,), value=_rung_identical("floor"),
    stated=1, places=0))
CLAIMS.append(Claim(
    id="evals-chip5-ladder-qwen-identical", doc=EVALS,
    needle="verdict-identical on both rungs, as predicted",
    artifacts=(LADDER_CHIP5,), value=_rung_identical("qwen-27b"),
    stated=1, places=0))

_EVALS_CHIP5_QUESTIONS = ("run at the matched\n16/16 budget against the "
                          "2026-09-02 pre-#245 baseline on all 400\n"
                          "questions:")
CLAIMS.append(Claim(
    id="evals-chip5-beam-paired-rows", doc=EVALS,
    needle=_EVALS_CHIP5_QUESTIONS, artifacts=(BEAM_CHIP5_PAIRED,),
    value=lambda d: d["paired_rows"], stated=400, places=0))

_EVALS_CHIP5_RAG = "the identical-input `rag` control moved 0.0000, hybrid"
CLAIMS.append(Claim(
    id="evals-chip5-beam-rag-delta", doc=EVALS, needle=_EVALS_CHIP5_RAG,
    artifacts=(BEAM_CHIP5_PAIRED,), value=_paired("rag", "delta_mean"),
    stated=0.0, places=4))

_EVALS_CHIP5_DELTAS = "\n+0.0004±0.0014, cortex +0.0036±0.0029 — every delta"
CLAIMS.append(Claim(
    id="evals-chip5-beam-hybrid-delta", doc=EVALS, needle=_EVALS_CHIP5_DELTAS,
    artifacts=(BEAM_CHIP5_PAIRED,), value=_paired("hybrid", "delta_mean"),
    stated=0.0004, places=4))
CLAIMS.append(Claim(
    id="evals-chip5-beam-hybrid-se", doc=EVALS, needle=_EVALS_CHIP5_DELTAS,
    artifacts=(BEAM_CHIP5_PAIRED,), value=_paired("hybrid", "delta_se"),
    stated=0.0014, places=4))
CLAIMS.append(Claim(
    id="evals-chip5-beam-cortex-delta", doc=EVALS, needle=_EVALS_CHIP5_DELTAS,
    artifacts=(BEAM_CHIP5_PAIRED,), value=_paired("cortex", "delta_mean"),
    stated=0.0036, places=4))
CLAIMS.append(Claim(
    id="evals-chip5-beam-cortex-se", doc=EVALS, needle=_EVALS_CHIP5_DELTAS,
    artifacts=(BEAM_CHIP5_PAIRED,), value=_paired("cortex", "delta_se"),
    stated=0.0029, places=4))

_EVALS_CHIP5_CTX = "The 30 rows whose served context differed all sit"
CLAIMS.append(Claim(
    id="evals-chip5-beam-context-rows-hybrid", doc=EVALS,
    needle=_EVALS_CHIP5_CTX, artifacts=(BEAM_CHIP5_PAIRED,),
    value=_paired("hybrid", "rows_context_differs"), stated=30, places=0))
CLAIMS.append(Claim(
    id="evals-chip5-beam-context-rows-cortex", doc=EVALS,
    needle=_EVALS_CHIP5_CTX, artifacts=(BEAM_CHIP5_PAIRED,),
    value=_paired("cortex", "rows_context_differs"), stated=30, places=0))

_EVALS_CHIP5_LABELS = "(3 of\n1099 facts; `quoted` fired on 11)"
CLAIMS.append(Claim(
    id="evals-chip5-labels-constraint", doc=EVALS, needle=_EVALS_CHIP5_LABELS,
    artifacts=(BEAM_CHIP5_LABELS,),
    value=lambda d: d["distortion_tolerance"]["constraint"],
    stated=3, places=0))
CLAIMS.append(Claim(
    id="evals-chip5-labels-quoted", doc=EVALS, needle=_EVALS_CHIP5_LABELS,
    artifacts=(BEAM_CHIP5_LABELS,),
    value=lambda d: d["authority"]["quoted"], stated=11, places=0))

# docs/guide/security-posture.md's merge-queue row: the ONE distinct-model
# (shadow Opus + Fable) two-vote accept pairing, from the panel's own
# merge_gate_table — 6/6, the number the CHANGELOG's "Evidence honesty"
# note (2026-09-02 entry) says is the fair one to quote unqualified.
CLAIMS.append(Claim(
    id="security-merge-queue-two-vote-accept-n", doc=SECURITY,
    needle="measured 6/6 on one distinct-model pairing of the 2026-09-02 panel",
    artifacts=(PANEL_0902,),
    value=lambda d: d["merge_gate_table"][
        "A4_two_vote_accept_mean_ge0.6_not_lowdiff"]["n"],
    stated=6, places=0))
CLAIMS.append(Claim(
    id="security-merge-queue-two-vote-accept-bad", doc=SECURITY,
    needle="measured 6/6 on one distinct-model pairing of the 2026-09-02 panel",
    artifacts=(PANEL_0902,),
    value=lambda d: len(d["merge_gate_table"][
        "A4_two_vote_accept_mean_ge0.6_not_lowdiff"]["bad"]),
    stated=0, places=0))

# ── offline routing analysis (2026-09-04, evals/README.md) ───────────────
# Lever-4 question: is a query-shape router worth building, or is the gain
# already in the commit-gated cascade? Answered offline from three
# already-judged runs — no new answer or judge calls — so every number in
# that section is a re-aggregation of ONE artifact, pinned here.
ROUTER = RESULTS + "router-offline-20260904.json"


def _r_arm(ds: str, arm: str, field: str):
    return lambda d: d["datasets"][ds]["arms"][arm][field]


def _r_pol(ds: str, key: str, field: str):
    return lambda d: d["datasets"][ds]["policies"][key][field]


def _r_verdict(ds: str, field: str):
    return lambda d: d["verdict"][ds][field]


# (needle, dataset, kind, key, stated score / cost / ratio) — one table row
# each, pinned on all three published columns so a partial edit fails.
_ROUTER_ROWS = [
    # LongMemEval, 500 questions
    ("| cortex only | 0.416 | 158 | 2.629 |",
     "LME-500", "arms", "cortex", 0.416, 158, 2.629),
    ("| hybrid (facts + top-k) | 0.664 | 842 | 0.789 |",
     "LME-500", "arms", "hybrid", 0.664, 842, 0.789),
    ("| **rag — best single arm** | **0.688** | 1210 | 0.569 |",
     "LME-500", "arms", "rag", 0.688, 1210, 0.569),
    ("| cascade (shipped policy) | 0.690 | 883 | 0.782 |",
     "LME-500", "arms", "cascade", 0.690, 883, 0.782),
    ("| oracle by type (arms + cascade) | 0.712 | 893 | 0.797 |",
     "LME-500", "policies", "oracle_by_type[with_cascade]",
     0.712, 893, 0.797),
    ("| oracle per question (ceiling) | 0.778 | 419 | 1.857 |",
     "LME-500", "policies", "oracle_per_question[base]", 0.778, 419, 1.857),
    ("| router via predicted type | 0.686 | 1002 | 0.685 |",
     "LME-500", "policies", "router_via_type[base|logreg]",
     0.686, 1002, 0.685),
    ("| two-stage: cascade, then router | 0.690 | 883 | 0.782 |",
     "LME-500", "policies", "two_stage[tree_d3|acc]", 0.690, 883, 0.782),
    ("| two-stage, token-greedy labels | 0.656 | 667 | 0.983 |",
     "LME-500", "policies", "two_stage[tree_d3|cheap]", 0.656, 667, 0.983),
    # BEAM 100K, 400 questions (cost in context CHARACTERS)
    ("| cortex only | 0.283 | 2 207 | 0.513 |",
     "BEAM-400", "arms", "cortex", 0.283, 2207, 0.513),
    ("| cascade | 0.552 | 14 294 | 0.154 |",
     "BEAM-400", "arms", "cascade", 0.552, 14294, 0.154),
    ("| hybrid | 0.623 | 24 398 | 0.102 |",
     "BEAM-400", "arms", "hybrid", 0.623, 24398, 0.102),
    ("| refind | 0.627 | 41 757 | 0.060 |",
     "BEAM-400", "arms", "refind", 0.627, 41757, 0.060),
    ("| **rag — best single arm** | **0.642** | 22 158 | 0.116 |",
     "BEAM-400", "arms", "rag", 0.642, 22158, 0.116),
    ("| oracle by type (arms + cascade) | 0.683 | 22 861 | 0.120 |",
     "BEAM-400", "policies", "oracle_by_type[with_cascade]",
     0.683, 22861, 0.120),
    ("| oracle by type (+ the no-memory arm) | 0.688 | 22 635 | 0.122 |",
     "BEAM-400", "policies", "oracle_by_type[with_nomem]",
     0.688, 22635, 0.122),
    ("| oracle per question (ceiling) | 0.789 | 17 672 | 0.179 |",
     "BEAM-400", "policies", "oracle_per_question[with_nomem]",
     0.789, 17672, 0.179),
    ("| router via predicted type | 0.620 | 27 780 | 0.089 |",
     "BEAM-400", "policies", "router_via_type[base|logreg]",
     0.620, 27780, 0.089),
    ("| two-stage: cascade, then router | 0.554 | 14 364 | 0.154 |",
     "BEAM-400", "policies", "two_stage[tree_d3|acc]", 0.554, 14364, 0.154),
    # LongMemEval knowledge-update, 78 questions (ceiling-v38)
    ("| cortex only | 0.667 | 97 | 6.894 |",
     "LME-KU78", "arms", "cortex", 0.667, 97, 6.894),
    ("| hybrid | 0.846 | 731 | 1.157 |",
     "LME-KU78", "arms", "hybrid", 0.846, 731, 1.157),
    ("| cascade | 0.846 | 389 | 2.173 |",
     "LME-KU78", "arms", "cascade", 0.846, 389, 2.173),
    ("| **rag — best single arm** | **0.859** | 1184 | 0.725 |",
     "LME-KU78", "arms", "rag", 0.859, 1184, 0.725),
    ("| oracle per question (ceiling) | 0.962 | 318 | 3.021 |",
     "LME-KU78", "policies", "oracle_per_question[base]", 0.962, 318, 3.021),
    ("| two-stage: cascade, then router | 0.846 | 382 | 2.212 |",
     "LME-KU78", "policies", "two_stage[tree_d3|acc]", 0.846, 382, 2.212),
]

for _needle, _ds, _kind, _key, _score, _cost, _ratio in _ROUTER_ROWS:
    _get = _r_arm if _kind == "arms" else _r_pol
    _slug = f"router-{_ds.lower()}-{_kind}-{_key}".replace(" ", "")
    CLAIMS.append(Claim(
        id=f"{_slug}-score", doc=EVALS, needle=_needle, artifacts=(ROUTER,),
        value=_get(_ds, _key, "score"), stated=_score, places=3))
    CLAIMS.append(Claim(
        id=f"{_slug}-cost", doc=EVALS, needle=_needle, artifacts=(ROUTER,),
        value=_get(_ds, _key, "cost"), stated=float(_cost), places=0))
    CLAIMS.append(Claim(
        id=f"{_slug}-ratio", doc=EVALS, needle=_needle, artifacts=(ROUTER,),
        value=_get(_ds, _key, "score_per_1k_tokens"), stated=_ratio,
        places=3))

# The no-memory arm serves nothing, so its ratio column reads "n/a".
CLAIMS.append(Claim(
    id="router-beam-nomem-score", doc=EVALS,
    needle="| no memory | 0.181 | 0 | n/a |", artifacts=(ROUTER,),
    value=_r_arm("BEAM-400", "nomem", "score"), stated=0.181, places=3))
CLAIMS.append(Claim(
    id="router-beam-nomem-cost", doc=EVALS,
    needle="| no memory | 0.181 | 0 | n/a |", artifacts=(ROUTER,),
    value=_r_arm("BEAM-400", "nomem", "cost"), stated=0.0, places=0))

# The sanity gate the whole section rests on: the script must reproduce
# each source run's own published per-arm table before anything else in it
# means anything.
CLAIMS.append(Claim(
    id="router-sanity-lme500-exact", doc=EVALS,
    needle="from the rows: LME-500 reproduces its summary exactly (max score delta",
    artifacts=(ROUTER,),
    value=lambda d: d["datasets"]["LME-500"]["sanity_vs_summary"][
        "max_score_delta"], stated=0.0, places=4))

# The verdict paragraph and the deltas quoted around the tables.
_ROUTER_SCALARS = [
    ("router-lme-oracle-gain",
     "The oracle-by-type bound is **+0.024** over the best single arm, at 316",
     _r_verdict("LME-500", "oracle_by_type_gain"), 0.024, 3),
    ("router-lme-oracle-cost-saved",
     "The oracle-by-type bound is **+0.024** over the best single arm, at 316",
     lambda d: abs(d["verdict"]["LME-500"]["oracle_by_type_cost_delta"]),
     316.0, 0),
    ("router-lme-realizable-gain",
     "fewer tokens. The best realizable router is **+0.002**, and it is the",
     _r_verdict("LME-500", "realizable_gain"), 0.002, 3),
    ("router-lme-two-stage-commits",
     "the 193 questions where cortex commits and rag on the other 307, landing on",
     lambda d: d["datasets"]["LME-500"]["policies"][
         "two_stage[logreg|acc]"]["arm_share"]["cortex(commit)"], 193, 0),
    ("router-lme-two-stage-rag",
     "the 193 questions where cortex commits and rag on the other 307, landing on",
     lambda d: d["datasets"]["LME-500"]["policies"][
         "two_stage[logreg|acc]"]["arm_share"]["rag"], 307, 0),
    ("router-lme-single-stage-best-score",
     "single-stage one ties the best single arm at 0.688 on 1205 tokens, and the",
     _r_pol("LME-500", "router[base|tree_d3|acc]", "score"), 0.688, 3),
    ("router-lme-single-stage-best-cost",
     "single-stage one ties the best single arm at 0.688 on 1205 tokens, and the",
     _r_pol("LME-500", "router[base|tree_d3|acc]", "cost"), 1205, 0),
    ("router-lme-with-cascade-score",
     "two variants free to pick the cascade as well tie at 0.678, on 1005 and",
     _r_pol("LME-500", "router[with_cascade|tree_d3|acc]", "score"),
     0.678, 3),
    ("router-lme-with-cascade-cost-tree",
     "two variants free to pick the cascade as well tie at 0.678, on 1005 and",
     _r_pol("LME-500", "router[with_cascade|tree_d3|acc]", "cost"), 1005, 0),
    ("router-lme-with-cascade-cost-logreg",
     "1009 tokens, agreeing with the oracle-by-type choice on 0.226 of questions.",
     _r_pol("LME-500", "router[with_cascade|logreg|acc]", "cost"), 1009, 0),
    ("router-lme-router-agreement",
     "1009 tokens, agreeing with the oracle-by-type choice on 0.226 of questions.",
     _r_pol("LME-500", "router[with_cascade|logreg|acc]",
            "agree_with_oracle_by_type"), 0.226, 3),
    ("router-beam-oracle-gain",
     "Here the oracle-by-type bound is larger — **+0.046** — but it costs 477",
     _r_verdict("BEAM-400", "oracle_by_type_gain"), 0.046, 3),
    ("router-beam-oracle-cost-added",
     "Here the oracle-by-type bound is larger — **+0.046** — but it costs 477",
     _r_verdict("BEAM-400", "oracle_by_type_cost_delta"), 477.0, 0),
    ("router-beam-realizable-gain",
     "realizable router recovers **+0.008** of that, also at more cost. The",
     _r_verdict("BEAM-400", "realizable_gain"), 0.008, 3),
    ("router-beam-cascade-cost",
     "alone scores 0.283 there, so committing to it costs 0.09.",
     lambda d: (d["verdict"]["BEAM-400"]["best_single_score"]
                - d["verdict"]["BEAM-400"]["cascade_score"]), 0.09, 2),
    ("router-lme-typepred",
     "LME-500 and 0.652 on BEAM-400 by 5-fold CV, against majority baselines of",
     lambda d: d["datasets"]["LME-500"]["type_predictability"]["logreg"][
         "cv_accuracy"], 0.654, 3),
    ("router-beam-typepred",
     "LME-500 and 0.652 on BEAM-400 by 5-fold CV, against majority baselines of",
     lambda d: d["datasets"]["BEAM-400"]["type_predictability"]["logreg"][
         "cv_accuracy"], 0.652, 3),
    ("router-lme-typepred-majority",
     "0.266 and 0.100. The gap is not in the classifier. It is that",
     lambda d: d["datasets"]["LME-500"]["type_predictability"]["logreg"][
         "majority_baseline"], 0.266, 3),
    ("router-beam-typepred-majority",
     "0.266 and 0.100. The gap is not in the classifier. It is that",
     lambda d: d["datasets"]["BEAM-400"]["type_predictability"]["logreg"][
         "majority_baseline"], 0.100, 3),
    ("router-lme-collapse-rag",
     "models collapse: 493/500 rag under accuracy-first tie-breaking on",
     lambda d: d["datasets"]["LME-500"]["policies"][
         "router[base|tree_d3|acc]"]["arm_share"]["rag"], 493, 0),
    ("router-lme-collapse-cortex",
     "LME-500, or 475/500 cortex under cost-first, which trades 0.25 accuracy",
     lambda d: d["datasets"]["LME-500"]["policies"][
         "router[base|tree_d3|cheap]"]["arm_share"]["cortex"], 475, 0),
    ("router-robustness-agree",
     "choice agrees on **two**:",
     lambda d: d["robustness"]["type_pairs"]["n_agree"], 2, 0),
    ("router-robustness-pairs",
     "choice agrees on **two**:",
     lambda d: d["robustness"]["type_pairs"]["n_pairs"], 4, 0),
    ("router-verdict-lme-realizable",
     "(LongMemEval, at 327 fewer tokens) and +0.008 (BEAM, at 671 MORE chars).",
     _r_verdict("LME-500", "realizable_gain"), 0.002, 3),
    ("router-verdict-lme-tokens-saved",
     "(LongMemEval, at 327 fewer tokens) and +0.008 (BEAM, at 671 MORE chars).",
     lambda d: abs(d["verdict"]["LME-500"]["realizable_cost_delta"]),
     327.0, 0),
    ("router-verdict-beam-chars-added",
     "(LongMemEval, at 327 fewer tokens) and +0.008 (BEAM, at 671 MORE chars).",
     _r_verdict("BEAM-400", "realizable_cost_delta"), 671.0, 0),
    ("router-ceiling-gain-lme",
     "the best single arm — say the channels genuinely disagree and a *perfect*",
     _r_verdict("LME-500", "ceiling_gain"), 0.090, 3),
    ("router-ceiling-gain-beam",
     "the best single arm — say the channels genuinely disagree and a *perfect*",
     _r_verdict("BEAM-400", "ceiling_gain"), 0.147, 3),
    ("router-cascade-unbeaten",
     "at 0.690/883 tokens, which the best router matches exactly and no router",
     _r_arm("LME-500", "cascade", "score"), 0.690, 3),
]

for _cid, _needle, _value, _stated, _places in _ROUTER_SCALARS:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(ROUTER,),
        value=_value, stated=float(_stated), places=_places))

# The KU-78 per-question ceiling is quoted beside the rag-union figure on
# the SAME rows, so the union is pinned against the rows themselves — the
# guide's 0.949 is a different run and a two-channel union, and the doc
# says so.
CLAIMS.append(Claim(
    id="router-ku78-two-channel-union", doc=EVALS,
    needle="against 0.936 for the rag∪cortex union on the same rows.",
    artifacts=(V38_ROWS_JSONL,),
    value=lambda rows: (sum(1 for r in rows
                            if r["rag_correct"] or r["cortex_correct"])
                        / len(rows)),
    stated=0.936, places=3))

# The "best cross-validated router" table row is a MAXIMUM over
# configurations, and the fold-local tie-break fix (2026-09-04, review of
# #260) moved which configuration attains it on LongMemEval without moving
# the number. So the row pins against the verdict block, which names the
# winner, instead of a policy key that can stop being the winner.
def _r_best_ratio(ds: str, chars: bool):
    def value(d):
        v = d["verdict"][ds]
        tokens = v["best_realizable_cost"] / (d["chars_per_token"]
                                              if chars else 1.0)
        return v["best_realizable_score"] / (tokens / 1000.0)
    return value


for _ds, _needle, _chars, _score, _cost, _ratio in (
    ("LME-500", "| best cross-validated router | 0.690 | 883 | 0.782 |",
     False, 0.690, 883, 0.782),
    ("BEAM-400", "| best cross-validated router | 0.651 | 22 829 | 0.114 |",
     True, 0.651, 22829, 0.114),
):
    _slug = f"router-{_ds.lower()}-best-realizable"
    CLAIMS.append(Claim(
        id=f"{_slug}-score", doc=EVALS, needle=_needle, artifacts=(ROUTER,),
        value=_r_verdict(_ds, "best_realizable_score"), stated=_score,
        places=3))
    CLAIMS.append(Claim(
        id=f"{_slug}-cost", doc=EVALS, needle=_needle, artifacts=(ROUTER,),
        value=_r_verdict(_ds, "best_realizable_cost"), stated=float(_cost),
        places=0))
    CLAIMS.append(Claim(
        id=f"{_slug}-ratio", doc=EVALS, needle=_needle, artifacts=(ROUTER,),
        value=_r_best_ratio(_ds, _chars), stated=_ratio, places=3))


# The select-the-best disclosure counts the cross-validated configurations
# the maximum is taken over. It understated BEAM by a third until the
# review of #260, so the counts are read out of the artifact, not recalled.
def _r_cv_configs(ds: str):
    return lambda d: float(sum(
        1 for k in d["datasets"][ds]["policies"]
        if k.startswith(("router[", "router_via_type[", "two_stage["))))


for _cid, _ds, _needle, _n in (
    ("router-cv-configs-lme500", "LME-500",
     "is **16** configurations on LongMemEval-500 and on the 78-question "
     "slice —", 16),
    ("router-cv-configs-ku78", "LME-KU78",
     "is **16** configurations on LongMemEval-500 and on the 78-question "
     "slice —", 16),
    ("router-cv-configs-beam", "BEAM-400",
     "two candidate sets each — and **22** on BEAM-400, which has three "
     "because", 22),
):
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(ROUTER,),
        value=_r_cv_configs(_ds), stated=float(_n), places=0))


# ── the same numbers where the CHANGELOG states them ──
# The entry restates ~15 figures in prose. Every comparable prior entry
# (aggp1-*, ev2-*, beamev-*, aggserve-*, c2op-*, lit-v6-*) pins its
# CHANGELOG copy separately from the evals/README one, so that a rewrite of
# either doc alone fails the guard. This section did not, until the review
# of #260.
_ROUTER_CHANGELOG = [
    ("router-cl-lme-realizable-gain",
     "and so does the oracle bound. Realizable gains: **+0.002** on "
     "LongMemEval",
     _r_verdict("LME-500", "realizable_gain"), 0.002, 3),
    ("router-cl-lme-tokens-saved",
     "(500 q, at 327 fewer tokens) and **+0.008** on BEAM 100K (400 q, at "
     "671",
     lambda d: abs(d["verdict"]["LME-500"]["realizable_cost_delta"]),
     327, 0),
    ("router-cl-beam-realizable-gain",
     "(500 q, at 327 fewer tokens) and **+0.008** on BEAM 100K (400 q, at "
     "671",
     _r_verdict("BEAM-400", "realizable_gain"), 0.008, 3),
    ("router-cl-beam-chars-added",
     "MORE context chars). A router with perfect knowledge of the question "
     "type",
     _r_verdict("BEAM-400", "realizable_cost_delta"), 671, 0),
    ("router-cl-lme-oracle-gain",
     "reaches +0.024 (LongMemEval, under the bar) and +0.046 (BEAM, at more",
     _r_verdict("LME-500", "oracle_by_type_gain"), 0.024, 3),
    ("router-cl-beam-oracle-gain",
     "reaches +0.024 (LongMemEval, under the bar) and +0.046 (BEAM, at more",
     _r_verdict("BEAM-400", "oracle_by_type_gain"), 0.046, 3),
    ("router-cl-two-stage-commits",
     "configuration is the two-stage one, which serves cortex on the 193",
     lambda d: d["datasets"]["LME-500"]["policies"][
         "two_stage[logreg|acc]"]["arm_share"]["cortex(commit)"], 193, 0),
    ("router-cl-two-stage-rag",
     "questions where cortex commits and rag on the other 307, landing "
     "exactly",
     lambda d: d["datasets"]["LME-500"]["policies"][
         "two_stage[logreg|acc]"]["arm_share"]["rag"], 307, 0),
    ("router-cl-cascade-score",
     "on the shipped 0.690 / 883 tokens. Question type IS predictable from",
     _r_arm("LME-500", "cascade", "score"), 0.690, 3),
    ("router-cl-cascade-cost",
     "on the shipped 0.690 / 883 tokens. Question type IS predictable from",
     _r_arm("LME-500", "cascade", "cost"), 883, 0),
    ("router-cl-lme-typepred",
     "surface text (0.654 and 0.652 by 5-fold CV against 0.266 / 0.100",
     lambda d: d["datasets"]["LME-500"]["type_predictability"]["logreg"][
         "cv_accuracy"], 0.654, 3),
    ("router-cl-beam-typepred",
     "surface text (0.654 and 0.652 by 5-fold CV against 0.266 / 0.100",
     lambda d: d["datasets"]["BEAM-400"]["type_predictability"]["logreg"][
         "cv_accuracy"], 0.652, 3),
    ("router-cl-lme-typepred-majority",
     "surface text (0.654 and 0.652 by 5-fold CV against 0.266 / 0.100",
     lambda d: d["datasets"]["LME-500"]["type_predictability"]["logreg"][
         "majority_baseline"], 0.266, 3),
    ("router-cl-beam-typepred-majority",
     "surface text (0.654 and 0.652 by 5-fold CV against 0.266 / 0.100",
     lambda d: d["datasets"]["BEAM-400"]["type_predictability"]["logreg"][
         "majority_baseline"], 0.100, 3),
    ("router-cl-ceiling-lme",
     "- Per-question ceilings say the channels do genuinely disagree: 0.778",
     _r_pol("LME-500", "oracle_per_question[base]", "score"), 0.778, 3),
    ("router-cl-ceiling-beam",
     "(LongMemEval-500), 0.789 (BEAM-400), 0.962 (the 78-question",
     _r_pol("BEAM-400", "oracle_per_question[with_nomem]", "score"),
     0.789, 3),
    ("router-cl-ceiling-ku78",
     "(LongMemEval-500), 0.789 (BEAM-400), 0.962 (the 78-question",
     _r_pol("LME-KU78", "oracle_per_question[base]", "score"), 0.962, 3),
    ("router-cl-robustness-agree",
     "- Only 2 of the 4 question types the two benchmarks share agree on a "
     "best",
     lambda d: d["robustness"]["type_pairs"]["n_agree"], 2, 0),
    ("router-cl-robustness-pairs",
     "- Only 2 of the 4 question types the two benchmarks share agree on a "
     "best",
     lambda d: d["robustness"]["type_pairs"]["n_pairs"], 4, 0),
    # the AFTER values of the cross-validation fix, as the entry states them
    ("router-cl-postfix-router-score",
     'had predicted "cascade" on 500 of 500 rows, to 0.678 / 1009; that',
     _r_pol("LME-500", "router[with_cascade|logreg|acc]", "score"),
     0.678, 3),
    ("router-cl-postfix-router-cost",
     'had predicted "cascade" on 500 of 500 rows, to 0.678 / 1009; that',
     _r_pol("LME-500", "router[with_cascade|logreg|acc]", "cost"), 1009, 0),
    ("router-cl-postfix-best-score",
     "maximum passed to the two-stage variant at the same 0.690 / 883. On "
     "the",
     _r_verdict("LME-500", "best_realizable_score"), 0.690, 3),
    ("router-cl-postfix-best-cost",
     "maximum passed to the two-stage variant at the same 0.690 / 883. On "
     "the",
     _r_verdict("LME-500", "best_realizable_cost"), 883, 0),
    ("router-cl-postfix-ku78-score",
     "to 0.846 (gain -0.013); no published figure quotes it. BEAM's "
     "published",
     _r_verdict("LME-KU78", "best_realizable_score"), 0.846, 3),
    ("router-cl-postfix-ku78-gain",
     "to 0.846 (gain -0.013); no published figure quotes it. BEAM's "
     "published",
     _r_verdict("LME-KU78", "realizable_gain"), -0.013, 3),
]

for _cid, _needle, _value, _stated, _places in _ROUTER_CHANGELOG:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(ROUTER,),
        value=_value, stated=float(_stated), places=_places))

CLAIMS.append(Claim(
    id="router-cl-ku78-two-channel-union", doc=CHANGELOG,
    needle="knowledge-update slice, three channels; 0.936 for rag∪cortex "
           "on the same",
    artifacts=(V38_ROWS_JSONL,),
    value=lambda rows: (sum(1 for r in rows
                            if r["rag_correct"] or r["cortex_correct"])
                        / len(rows)),
    stated=0.936, places=3))
# ── the 2026-09-04 retrieval-telemetry / replay campaign (evals/README) ──
# The telemetry review's headline is a COUNT, not an accuracy: how many
# logged retrieval events carry a downstream label. It is pinned like any
# other published number because the Phase-1 go/no-go rests on it, and a
# rerun against a later bank would move it silently otherwise.
TELEMETRY_REVIEW = RESULTS + "retrieval-telemetry-review-20260904.json"
RETRIEVAL_REPLAY = RESULTS + "retrieval-replay-20260904.json"
GRAPH_ABLATION = RESULTS + "graph-ablation-20260904.json"

# -- retrieval-pool probe (2026-09-04) ------------------------------------
# A retrieval PROXY, not a judged number - but it is published as a table,
# so it is backed like any other. Every cell reports the same recall, which
# is exactly the kind of "did anyone actually run this?" claim the two
# audits found unbacked; the latency column is pinned too, because a rerun
# that moves it must move the doc.
POOL_PROBE = RESULTS + "retrieval-pool-probe-20260904.json"


def _pool(mult: int, fusion: str, rerank: str, field: str):
    def read(doc):
        cell = next(c for c in doc["cells"]
                    if c["multiplier"] == mult and c["fusion"] == fusion
                    and c["reranker"] == rerank)
        return float(cell[field])
    return read


_POOL_ROWS = [
    # (multiplier, fusion, reranker, verbatim README row, recall, churn, ms)
    (1, "weighted_sum", "off",
     "| 1 | weighted_sum | off | 0.700 | 0.300 | \u2014 (baseline) | 52 ms |",
     0.700, None, 52),
    (1, "weighted_sum", "on",
     "| 1 | weighted_sum | on  | 0.700 | 0.300 | 0.000 | 112 ms |",
     0.700, 0.000, 112),
    (1, "rrf", "off",
     "| 1 | rrf | off | 0.700 | 0.300 | 0.183 | 55 ms |", 0.700, 0.183, 55),
    (1, "rrf", "on",
     "| 1 | rrf | on  | 0.700 | 0.300 | 0.183 | 214 ms |", 0.700, 0.183, 214),
    (4, "weighted_sum", "off",
     "| 4 | weighted_sum | off | 0.700 | 0.300 | 0.283 | 48 ms |",
     0.700, 0.283, 48),
    (4, "weighted_sum", "on",
     "| 4 | weighted_sum | on  | 0.700 | 0.300 | 0.283 | 373 ms |",
     0.700, 0.283, 373),
    (4, "rrf", "off",
     "| 4 | rrf | off | 0.700 | 0.300 | 0.317 | 75 ms |", 0.700, 0.317, 75),
    (4, "rrf", "on",
     "| 4 | rrf | on  | 0.700 | 0.300 | 0.333 | 560 ms |",
     0.700, 0.333, 560),
]

for _m, _f, _r, _needle, _recall, _churn, _ms in _POOL_ROWS:
    _slug = f"{_m}-{_f}-{_r}"
    CLAIMS.append(Claim(
        id=f"pool-probe-{_slug}-recall", doc=EVALS, needle=_needle,
        artifacts=(POOL_PROBE,), value=_pool(_m, _f, _r, "recall_at_6"),
        stated=_recall, places=3))
    CLAIMS.append(Claim(
        id=f"pool-probe-{_slug}-stale", doc=EVALS, needle=_needle,
        artifacts=(POOL_PROBE,), value=_pool(_m, _f, _r, "stale_leak"),
        stated=0.300, places=3))
    CLAIMS.append(Claim(
        id=f"pool-probe-{_slug}-latency", doc=EVALS, needle=_needle,
        artifacts=(POOL_PROBE,), value=_pool(_m, _f, _r, "latency_ms"),
        stated=_ms, places=0))
    if _churn is not None:
        CLAIMS.append(Claim(
            id=f"pool-probe-{_slug}-churn", doc=EVALS, needle=_needle,
            artifacts=(POOL_PROBE,),
            value=_pool(_m, _f, _r, "churn_vs_shipped"),
            stated=_churn, places=3))


# -- candidate-pool JUDGED verdict (2026-09-04) ---------------------------
# The probe above is a proxy; this is the run that decided the knobs. Three
# summaries (control, multiplier 4 + rrf, multiplier 4 + weighted_sum) plus
# the two paired comparisons that carry the deltas, p-values and per-
# question win/loss counts — a p-value gets its own artifact, so the pairs
# files are cited for those and never the summaries.
POOL_CTL = RESULTS + "longmemeval-ku-oracle-qwen-27b-pool-ctl.summary.json"
POOL_M4RRF = RESULTS + "longmemeval-ku-oracle-qwen-27b-pool-m4rrf.summary.json"
POOL_M4SUM = RESULTS + "longmemeval-ku-oracle-qwen-27b-pool-m4sum.summary.json"
POOL_RRF_PAIRS = RESULTS + "compare-pool-m4rrf-pairs.json"
POOL_SUM_PAIRS = RESULTS + "compare-pool-m4sum-pairs.json"


def _pool_arm(arm: str, field: str):
    return lambda d: float(d["arms"][arm][field])


def _pool_paired(arm: str, field: str):
    return lambda d: float(d["paired"]["a_vs_b"][arm][field])


# (arm, verbatim README row, ctl acc, ctl tokens,
#  rrf acc, rrf tokens, rrf delta, rrf p, rrf wins, rrf losses,
#  sum acc, sum tokens, sum delta, sum p, sum wins, sum losses)
_POOL_JUDGED = [
    ("rag",
     "| naive RAG (top-6 turns) | 0.859 @ 1184.1 tok | 0.744 @ 1793.0 "
     "(-0.115, p 0.0506, 4W/13L) | 0.782 @ 1643.0 (-0.077, p 0.1071, "
     "2W/8L) |",
     0.859, 1184.1, 0.744, 1793.0, -0.115, 0.0506, 4, 13,
     0.782, 1643.0, -0.077, 0.1071, 2, 8),
    ("cortex",
     "| cortex facts only | 0.667 @ 96.7 tok | 0.667 @ 96.7 (0.000, p 1.0, "
     "0W/0L) | 0.667 @ 96.7 (0.000, p 1.0, 0W/0L) |",
     0.667, 96.7, 0.667, 96.7, 0.000, 1.0, 0, 0,
     0.667, 96.7, 0.000, 1.0, 0, 0),
    ("hybrid",
     "| hybrid (facts + top-6 turns) | 0.897 @ 1289.7 tok | 0.833 @ 1898.6 "
     "(-0.064, p 0.1265, 1W/6L) | 0.872 @ 1748.6 (-0.026, p 0.6194, "
     "1W/3L) |",
     0.897, 1289.7, 0.833, 1898.6, -0.064, 0.1265, 1, 6,
     0.872, 1748.6, -0.026, 0.6194, 1, 3),
    ("cascade",
     "| commit-gated cascade | 0.846 @ 389.4 tok | 0.846 @ 598.7 (0.000, "
     "p 1.0, 1W/1L) | 0.859 @ 544.5 (+0.013, p 1.0, 2W/1L) |",
     0.846, 389.4, 0.846, 598.7, 0.000, 1.0, 1, 1,
     0.859, 544.5, 0.013, 1.0, 2, 1),
]

for (_arm, _needle, _c_acc, _c_tok, _r_acc, _r_tok, _r_d, _r_p, _r_w, _r_l,
     _s_acc, _s_tok, _s_d, _s_p, _s_w, _s_l) in _POOL_JUDGED:
    for _tag, _art, _acc, _tok in (("ctl", POOL_CTL, _c_acc, _c_tok),
                                   ("m4rrf", POOL_M4RRF, _r_acc, _r_tok),
                                   ("m4sum", POOL_M4SUM, _s_acc, _s_tok)):
        CLAIMS.append(Claim(
            id=f"pool-judged-{_tag}-{_arm}-acc", doc=EVALS, needle=_needle,
            artifacts=(_art,), value=_pool_arm(_arm, "accuracy"),
            stated=_acc, places=3))
        CLAIMS.append(Claim(
            id=f"pool-judged-{_tag}-{_arm}-tokens", doc=EVALS, needle=_needle,
            artifacts=(_art,), value=_pool_arm(_arm, "context_tokens"),
            stated=_tok, places=1))
    for _tag, _art, _d, _pv, _w, _l in (
            ("m4rrf", POOL_RRF_PAIRS, _r_d, _r_p, _r_w, _r_l),
            ("m4sum", POOL_SUM_PAIRS, _s_d, _s_p, _s_w, _s_l)):
        CLAIMS.append(Claim(
            id=f"pool-judged-{_tag}-{_arm}-delta", doc=EVALS, needle=_needle,
            artifacts=(_art,), value=_pool_paired(_arm, "delta"),
            stated=_d, places=3))
        CLAIMS.append(Claim(
            id=f"pool-judged-{_tag}-{_arm}-p", doc=EVALS, needle=_needle,
            artifacts=(_art,), value=_pool_paired(_arm, "p"),
            stated=_pv, places=4))
        CLAIMS.append(Claim(
            id=f"pool-judged-{_tag}-{_arm}-wins", doc=EVALS, needle=_needle,
            artifacts=(_art,), value=_pool_paired(_arm, "wins"),
            stated=_w, places=0))
        CLAIMS.append(Claim(
            id=f"pool-judged-{_tag}-{_arm}-losses", doc=EVALS, needle=_needle,
            artifacts=(_art,), value=_pool_paired(_arm, "losses"),
            stated=_l, places=0))

# The CHANGELOG states the same verdict in prose; its numbers are pinned
# separately because a reader meets them there first (the retire-at-the-
# old-site rule cuts both ways - a claim gets guarded wherever it is made).
for _cid, _arm, _art, _val, _stated, _places in [
    ("changelog-pool-rrf-rag-ctl", "rag", POOL_CTL,
     _pool_arm("rag", "accuracy"), 0.859, 3),
    ("changelog-pool-rrf-rag", "rag", POOL_M4RRF,
     _pool_arm("rag", "accuracy"), 0.744, 3),
    ("changelog-pool-rrf-rag-delta", "rag", POOL_RRF_PAIRS,
     _pool_paired("rag", "delta"), -0.115, 3),
    ("changelog-pool-rrf-rag-p", "rag", POOL_RRF_PAIRS,
     _pool_paired("rag", "p"), 0.0506, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG,
        needle="takes naive RAG from 0.859 to 0.744 (-0.115, p 0.0506)",
        artifacts=(_art,), value=_val, stated=_stated, places=_places))

for _cid, _art, _val, _stated, _places in [
    ("changelog-pool-rrf-hybrid-ctl", POOL_CTL,
     _pool_arm("hybrid", "accuracy"), 0.897, 3),
    ("changelog-pool-rrf-hybrid", POOL_M4RRF,
     _pool_arm("hybrid", "accuracy"), 0.833, 3),
    ("changelog-pool-rrf-hybrid-delta", POOL_RRF_PAIRS,
     _pool_paired("hybrid", "delta"), -0.064, 3),
    ("changelog-pool-rrf-hybrid-p", POOL_RRF_PAIRS,
     _pool_paired("hybrid", "p"), 0.1265, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG,
        needle="from 0.897 to 0.833 (-0.064, p 0.1265)",
        artifacts=(_art,), value=_val, stated=_stated, places=_places))

for _cid, _needle, _art, _val, _stated, _places in [
    ("changelog-pool-sum-rag", "takes RAG to 0.782 (-0.077, p 0.1071)",
     POOL_M4SUM, _pool_arm("rag", "accuracy"), 0.782, 3),
    ("changelog-pool-sum-rag-delta", "takes RAG to 0.782 (-0.077, p 0.1071)",
     POOL_SUM_PAIRS, _pool_paired("rag", "delta"), -0.077, 3),
    ("changelog-pool-sum-rag-p", "takes RAG to 0.782 (-0.077, p 0.1071)",
     POOL_SUM_PAIRS, _pool_paired("rag", "p"), 0.1071, 4),
    ("changelog-pool-sum-hybrid", "and hybrid to 0.872",
     POOL_M4SUM, _pool_arm("hybrid", "accuracy"), 0.872, 3),
    ("changelog-pool-sum-hybrid-delta", "(-0.026, p 0.6194)",
     POOL_SUM_PAIRS, _pool_paired("hybrid", "delta"), -0.026, 3),
    ("changelog-pool-sum-hybrid-p", "(-0.026, p 0.6194)",
     POOL_SUM_PAIRS, _pool_paired("hybrid", "p"), 0.6194, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle,
        artifacts=(_art,), value=_val, stated=_stated, places=_places))

# The zero noise floor: the cortex arm is identical in all three runs, and
# both docs lean on that to call the other deltas real.
for _tag, _art in (("ctl", POOL_CTL), ("m4rrf", POOL_M4RRF),
                   ("m4sum", POOL_M4SUM)):
    CLAIMS.append(Claim(
        id=f"changelog-pool-cortex-floor-{_tag}", doc=CHANGELOG,
        needle="is 0.667 in all three runs, 0W/0L",
        artifacts=(_art,), value=_pool_arm("cortex", "accuracy"),
        stated=0.667, places=3))

# The configuration guide's gated-off bullet quotes the same two RAG
# deltas as absolute costs; pinned there too, because that is where an
# operator deciding whether to flip the knob actually reads them.
for _cid, _needle, _art, _stated in [
    ("config-guide-pool-rrf-rag-delta",
     "multiplier 4 cost naive RAG 0.115 accuracy under",
     POOL_RRF_PAIRS, 0.115),
    ("config-guide-pool-sum-rag-delta",
     "`rrf` and 0.077 under `weighted_sum`",
     POOL_SUM_PAIRS, 0.077),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CONFIG_GUIDE, needle=_needle, artifacts=(_art,),
        # The guide quotes the loss as a positive cost; the artifact
        # carries the signed delta.
        value=lambda d: -_pool_paired("rag", "delta")(d),
        stated=_stated, places=3))

# -- the reranker-on candidate-pool cells (2026-09-05) --------------------
# The 2026-09-04 runs above all had the cross-encoder OFF, so the docs
# carried a "remains unmeasured" caveat. These two cells retire it:
# multiplier 1 + reranker (the reranker alone, on the shipped pool width)
# and multiplier 4 + reranker (the wide pool the reranker was meant to
# rescue), both under weighted_sum -- rrf is excluded by the CAUTION on
# SearchConfig.fusion, not by preference. Verdict: a wash, so nothing is
# promoted. Same split as above -- accuracies and token means come from
# the summaries, every delta/p/win/loss from the pairing artifact.
POOL_M1RR = RESULTS + "longmemeval-ku-oracle-qwen-27b-pool-m1rr.summary.json"
POOL_M4RR = RESULTS + "longmemeval-ku-oracle-qwen-27b-pool-m4rr.summary.json"
POOL_M1RR_PAIRS = RESULTS + "compare-pool-m1rr-pairs.json"
POOL_M4RR_PAIRS = RESULTS + "compare-pool-m4rr-pairs.json"

# The five-cell accuracy table. Each row is pinned across ALL five
# columns, including the three 2026-09-04 cells: this is a second place a
# reader meets those numbers, and the claim-text guard only protects the
# needle it is given.
# (verbatim README row, then (artifact, accuracy, context_tokens) x5)
_POOL_RR_TABLE = [
    ("| naive RAG (top-6 turns) | 0.859 @ 1184.1 tok | 0.744 @ 1793.0 | "
     "0.782 @ 1643.0 | 0.872 @ 1184.1 | 0.885 @ 1505.5 |",
     "rag",
     ((POOL_CTL, 0.859, 1184.1), (POOL_M4RRF, 0.744, 1793.0),
      (POOL_M4SUM, 0.782, 1643.0), (POOL_M1RR, 0.872, 1184.1),
      (POOL_M4RR, 0.885, 1505.5))),
    ("| cortex facts only | 0.667 @ 96.7 tok | 0.667 @ 96.7 | 0.667 @ 96.7 "
     "| 0.667 @ 96.7 | 0.667 @ 96.7 |",
     "cortex",
     ((POOL_CTL, 0.667, 96.7), (POOL_M4RRF, 0.667, 96.7),
      (POOL_M4SUM, 0.667, 96.7), (POOL_M1RR, 0.667, 96.7),
      (POOL_M4RR, 0.667, 96.7))),
    ("| hybrid (facts + top-6 turns) | 0.897 @ 1289.7 tok | 0.833 @ 1898.6 "
     "| 0.872 @ 1748.6 | 0.885 @ 1289.7 | 0.885 @ 1611.0 |",
     "hybrid",
     ((POOL_CTL, 0.897, 1289.7), (POOL_M4RRF, 0.833, 1898.6),
      (POOL_M4SUM, 0.872, 1748.6), (POOL_M1RR, 0.885, 1289.7),
      (POOL_M4RR, 0.885, 1611.0))),
    ("| commit-gated cascade | 0.846 @ 389.4 tok | 0.846 @ 598.7 | "
     "0.859 @ 544.5 | 0.833 @ 389.4 | 0.872 @ 519.3 |",
     "cascade",
     ((POOL_CTL, 0.846, 389.4), (POOL_M4RRF, 0.846, 598.7),
      (POOL_M4SUM, 0.859, 544.5), (POOL_M1RR, 0.833, 389.4),
      (POOL_M4RR, 0.872, 519.3))),
]

_POOL_RR_CELL = {POOL_CTL: "ctl", POOL_M4RRF: "m4rrf", POOL_M4SUM: "m4sum",
                 POOL_M1RR: "m1rr", POOL_M4RR: "m4rr"}

for _needle, _arm, _cells in _POOL_RR_TABLE:
    for _art, _acc, _tok in _cells:
        _tag = _POOL_RR_CELL[_art]
        CLAIMS.append(Claim(
            id=f"pool-rr-table-{_tag}-{_arm}-acc", doc=EVALS, needle=_needle,
            artifacts=(_art,), value=_pool_arm(_arm, "accuracy"),
            stated=_acc, places=3))
        CLAIMS.append(Claim(
            id=f"pool-rr-table-{_tag}-{_arm}-tokens", doc=EVALS,
            needle=_needle, artifacts=(_art,),
            value=_pool_arm(_arm, "context_tokens"), stated=_tok, places=1))

# The paired table. The m1rr token columns above are the load-bearing half
# of the "it only reorders the served set" reading, and they are pinned
# against POOL_M1RR directly -- if that run had changed which turns were
# served, those four pins go red, not the prose.
# (verbatim README row, arm, m1rr d/p/W/L, m4rr d/p/W/L)
_POOL_RR_PAIRED = [
    ("| naive RAG (top-6 turns) | +0.013, p 1.0, 2W/1L | "
     "+0.026, p 0.694, 4W/2L |",
     "rag", (0.013, 1.0, 2, 1), (0.026, 0.694, 4, 2)),
    ("| cortex facts only | 0.000, p 1.0, 0W/0L | 0.000, p 1.0, 0W/0L |",
     "cortex", (0.000, 1.0, 0, 0), (0.000, 1.0, 0, 0)),
    ("| hybrid (facts + top-6 turns) | -0.013, p 1.0, 0W/1L | "
     "-0.013, p 1.0, 1W/2L |",
     "hybrid", (-0.013, 1.0, 0, 1), (-0.013, 1.0, 1, 2)),
    ("| commit-gated cascade | -0.013, p 1.0, 0W/1L | "
     "+0.026, p 0.5053, 2W/0L |",
     "cascade", (-0.013, 1.0, 0, 1), (0.026, 0.5053, 2, 0)),
]

for _needle, _arm, _m1, _m4 in _POOL_RR_PAIRED:
    for _tag, _art, (_d, _pv, _w, _l) in (("m1rr", POOL_M1RR_PAIRS, _m1),
                                          ("m4rr", POOL_M4RR_PAIRS, _m4)):
        for _field, _stated, _places in (("delta", _d, 3), ("p", _pv, 4),
                                         ("wins", _w, 0), ("losses", _l, 0)):
            CLAIMS.append(Claim(
                id=f"pool-rr-paired-{_tag}-{_arm}-{_field}", doc=EVALS,
                needle=_needle, artifacts=(_art,),
                value=_pool_paired(_arm, _field), stated=_stated,
                places=_places))


def _pool_token_pct(a, b):
    """m4rr's rag context cost over the control's, as a percentage."""
    return (a["arms"]["rag"]["context_tokens"]
            / b["arms"]["rag"]["context_tokens"] - 1.0) * 100.0


# Both docs state the width cost as a rounded percentage rather than as
# the two token means, so the ratio gets its own pin in each.
CLAIMS.append(Claim(
    id="pool-rr-token-pct-evals", doc=EVALS,
    needle="27% more context on the rag arm (1505.5 against 1184.1",
    artifacts=(POOL_M4RR, POOL_CTL), value=_pool_token_pct,
    stated=27, places=0))
CLAIMS.append(Claim(
    id="pool-rr-token-pct-changelog", doc=CHANGELOG,
    needle="p 0.694, 4W/2L) but serves 27%",
    artifacts=(POOL_M4RR, POOL_CTL), value=_pool_token_pct,
    stated=27, places=0))

# The CHANGELOG restates the verdict in prose. Pinned separately, per the
# retire-at-the-old-site rule: a claim is guarded wherever it is made.
_RR_CL_WIDE = ("0.885 (+0.026 against the 0.859 control, p 0.694, 4W/2L)")
_RR_CL_HYB = ("hybrid arm still lands at 0.885\n  (-0.013, p 1.0) under its "
              "0.897 control")
_RR_CL_M1 = "rag 0.872 (+0.013, p 1.0),"
_RR_CL_FLOOR = "holds 0.667, 0W/0L, in both cells"
for _cid, _needle, _art, _val, _stated, _places in [
    ("changelog-rr-m4sum-rag", "from `pool-m4sum`'s 0.782 to", POOL_M4SUM,
     _pool_arm("rag", "accuracy"), 0.782, 3),
    ("changelog-rr-m4rr-rag", _RR_CL_WIDE, POOL_M4RR,
     _pool_arm("rag", "accuracy"), 0.885, 3),
    ("changelog-rr-m4rr-rag-delta", _RR_CL_WIDE, POOL_M4RR_PAIRS,
     _pool_paired("rag", "delta"), 0.026, 3),
    ("changelog-rr-ctl-rag", _RR_CL_WIDE, POOL_CTL,
     _pool_arm("rag", "accuracy"), 0.859, 3),
    ("changelog-rr-m4rr-rag-p", _RR_CL_WIDE, POOL_M4RR_PAIRS,
     _pool_paired("rag", "p"), 0.694, 4),
    ("changelog-rr-m4rr-rag-wins", _RR_CL_WIDE, POOL_M4RR_PAIRS,
     _pool_paired("rag", "wins"), 4, 0),
    ("changelog-rr-m4rr-rag-losses", _RR_CL_WIDE, POOL_M4RR_PAIRS,
     _pool_paired("rag", "losses"), 2, 0),
    ("changelog-rr-m4rr-hybrid", _RR_CL_HYB, POOL_M4RR,
     _pool_arm("hybrid", "accuracy"), 0.885, 3),
    ("changelog-rr-m4rr-hybrid-delta", _RR_CL_HYB, POOL_M4RR_PAIRS,
     _pool_paired("hybrid", "delta"), -0.013, 3),
    ("changelog-rr-ctl-hybrid", _RR_CL_HYB, POOL_CTL,
     _pool_arm("hybrid", "accuracy"), 0.897, 3),
    ("changelog-rr-m1rr-rag", _RR_CL_M1, POOL_M1RR,
     _pool_arm("rag", "accuracy"), 0.872, 3),
    ("changelog-rr-m1rr-rag-delta", _RR_CL_M1, POOL_M1RR_PAIRS,
     _pool_paired("rag", "delta"), 0.013, 3),
    ("changelog-rr-m1rr-floor", _RR_CL_FLOOR, POOL_M1RR,
     _pool_arm("cortex", "accuracy"), 0.667, 3),
    ("changelog-rr-m4rr-floor", _RR_CL_FLOOR, POOL_M4RR,
     _pool_arm("cortex", "accuracy"), 0.667, 3),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))


def test_reranker_on_cells_stamp_the_knob():
    """The `bench_env.reranker` stamp is the only in-artifact evidence
    that these two cells ran with the cross-encoder on and the control
    did not. Both docs lean on it by name, so it is asserted, not
    assumed -- a summary regenerated without the stamp would otherwise
    leave the comparison resting on a claim in prose.
    """
    for path in (POOL_M1RR, POOL_M4RR):
        env = _load_artifact(path).get("bench_env", {})
        assert env.get("reranker", {}).get("enabled") is True, (
            f"{path}: bench_env.reranker.enabled is not true, so this "
            f"cell is not evidence for a reranker-on claim")
        assert env["candidate_pool"]["fusion"] == "weighted_sum", (
            f"{path}: fusion is not weighted_sum -- the CAUTION on "
            f"SearchConfig.fusion excludes rrf from a reranker-on cell")
    ctl = _load_artifact(POOL_CTL).get("bench_env", {})
    assert not ctl.get("reranker", {}).get("enabled"), (
        "pool-ctl summary claims the reranker was on; it is the "
        "reranker-OFF control for both cells above")


# -- the reranker's wall-time cost, summed from the rows (2026-09-05) -----
# This paragraph used to quote the extract leg from the terminal -- "96
# min, 75 min, roughly 35 min, call it 2-3x" -- and two of those four
# figures were wrong, which is exactly the unbacked-number failure this
# file exists to catch. Every judged row carries `wall_seconds` for its
# --phase extract body, so each cell's leg is a sum over the committed
# artifact: these pins COMPUTE it rather than restating a summary field.
POOL_ROWS = {c: RESULTS + f"longmemeval-ku-oracle-qwen-27b-pool-{c}.jsonl"
             for c in ("ctl", "m4rrf", "m4sum", "m1rr", "m4rr")}


def _wall_minutes(rows) -> float:
    """Sum of `wall_seconds` over one cell's judged rows, in minutes."""
    return sum(r["wall_seconds"] for r in rows) / 60.0


def _wall_ratio_vs_off(on, ctl, m4rrf, m4sum) -> float:
    """A reranker-ON cell's leg over the mean of the three OFF cells.

    The docs quote the ratio against the mean rather than against any one
    off cell because the three are within 1.2 min of each other; pinning
    it against the mean is what makes "1.7-2.5x" a range and not a pair
    of cherry-picked pairwise numbers.
    """
    off = [_wall_minutes(c) for c in (ctl, m4rrf, m4sum)]
    return _wall_minutes(on) / (sum(off) / len(off))


_WALL_ON = "exactly. With the cross-encoder ON: **96.5 min** (`pool-m4rr`) and"
_WALL_M1 = "**66.3 min** (`pool-m1rr`). With it off: **40.1 min** (`pool-ctl`),"
_WALL_OFF = "**39.1 min** (`pool-m4rrf`) and **38.9 min** (`pool-m4sum`). That is"
_WALL_RATIO = "**2.45x** and **1.68x** the reranker-off mean — the range is"

for _cid, _needle, _cell, _stated in [
        ("pool-rr-wall-m4rr", _WALL_ON, "m4rr", 96.5),
        ("pool-rr-wall-m1rr", _WALL_M1, "m1rr", 66.3),
        ("pool-rr-wall-ctl", _WALL_M1, "ctl", 40.1),
        ("pool-rr-wall-m4rrf", _WALL_OFF, "m4rrf", 39.1),
        ("pool-rr-wall-m4sum", _WALL_OFF, "m4sum", 38.9)]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(POOL_ROWS[_cell],),
        value=_wall_minutes, stated=_stated, places=1))

for _cid, _cell, _stated in [("pool-rr-wall-ratio-m4rr", "m4rr", 2.45),
                             ("pool-rr-wall-ratio-m1rr", "m1rr", 1.68)]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_WALL_RATIO,
        artifacts=(POOL_ROWS[_cell], POOL_ROWS["ctl"], POOL_ROWS["m4rrf"],
                   POOL_ROWS["m4sum"]),
        value=_wall_ratio_vs_off, stated=_stated, places=2))


# -- the noise floor is a BOUND, not a zero (2026-09-05 review) -----------
# 0 flips over 78 identical-input questions bounds the rate at <=3.8% at
# 95% (rule of three); no finite run can measure it AT zero. Both docs
# said "exactly zero" until this review. What is pinnable is the n they
# divide by and the flip count itself, so both are.
def _cortex_flips(d) -> float:
    c = d["paired"]["a_vs_b"]["cortex"]
    return float(c["wins"] + c["losses"])


_FLOOR_EVALS_0904 = "losses. Corrected 2026-09-05: that is 0 of 78 flipped, which **bounds**"
_FLOOR_EVALS_0905 = "as a bound, not as a zero: 0 of 78 flipped puts the noise floor at ≤3.8%"
_FLOOR_CHANGELOG = "flipped, which bounds the noise floor at ≤3.8% at 95% (rule of three)"

for _cid, _doc, _needle, _art in [
        ("pool-floor-n-evals-0904", EVALS, _FLOOR_EVALS_0904, POOL_RRF_PAIRS),
        ("pool-floor-n-evals-0905", EVALS, _FLOOR_EVALS_0905, POOL_M1RR_PAIRS),
        ("pool-floor-n-changelog", CHANGELOG, _FLOOR_CHANGELOG,
         POOL_M1RR_PAIRS)]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,),
        value=lambda d: float(d["n"]), stated=78, places=0))
    CLAIMS.append(Claim(
        id=_cid + "-flips", doc=_doc, needle=_needle, artifacts=(_art,),
        value=_cortex_flips, stated=0, places=0))


def test_the_cortex_arm_is_byte_identical_across_all_five_pool_cells():
    """The causal half of the noise-floor argument, asserted.

    Both docs now state the floor as a BOUND (<=3.8%, rule of three over
    78 questions) and then argue the bound is tight for a causal reason:
    the answerer is deterministic and the cortex arm is served exactly
    the same context in every cell, so it has nothing to flip on. That
    clause is checkable, and unchecked it is only prose -- a re-extraction
    that quietly moved the fact ranking would leave both docs claiming a
    floor their own artifacts no longer support.
    """
    cells = {c: _load_artifact(p) for c, p in POOL_ROWS.items()}
    base = {r["question_id"]: r for r in cells["ctl"]}
    assert len(base) == 78, "pool-ctl is not the 78-question slice"
    for name, rows in cells.items():
        assert len(rows) == 78, f"pool-{name}: expected 78 judged rows"
        for row in rows:
            ref = base[row["question_id"]]
            pairs = (("context", row["contexts"]["cortex"],
                      ref["contexts"]["cortex"]),
                     ("response", row["cortex_response"],
                      ref["cortex_response"]),
                     ("verdict", row["cortex_correct"], ref["cortex_correct"]))
            for field, got, want in pairs:
                assert got == want, (
                    f"pool-{name}/{row['question_id']}: cortex {field} "
                    f"differs from pool-ctl, so the cortex arm is not the "
                    f"identical-input control both docs read it as")


# ── the recall fan-out caps (2026-09-04) ─────────────────────────────────
# CPU-only paired run on a restored copy of the live bank: the same 20
# relational questions with the search caps off and on. The claim that
# matters is the honesty one — no expected target the uncapped walk found
# was lost — so `targets_lost` is pinned as a count beside the speedups.
FANOUT_CAP = RESULTS + "recall-fanout-cap-20260904.json"
_FANOUT_SEARCHES = "mean\n    89.15 → 12.40 and max 205 → 19"
_FANOUT_WALL = "recall wall mean 25.25 s → 4.166 s and\n    max 57.67 s → 7.51 s"
_FANOUT_CHARS = "served characters mean 178,110 → 77,546"
_FANOUT_LOSS = "20/20 in both arms with **no target lost**"
for _cid, _needle, _val, _stated, _places in [
    ("fanout-searches-before", _FANOUT_SEARCHES,
     lambda d: d["before"]["summary"]["searches_issued"]["mean"], 89.15, 2),
    ("fanout-searches-after", _FANOUT_SEARCHES,
     lambda d: d["after"]["summary"]["searches_issued"]["mean"], 12.40, 2),
    ("fanout-searches-max-before", _FANOUT_SEARCHES,
     lambda d: d["before"]["summary"]["searches_issued"]["max"], 205, 0),
    ("fanout-searches-max-after", _FANOUT_SEARCHES,
     lambda d: d["after"]["summary"]["searches_issued"]["max"], 19, 0),
    ("fanout-wall-before", _FANOUT_WALL,
     lambda d: d["before"]["summary"]["recall_wall_s"]["mean"], 25.25, 3),
    ("fanout-wall-after", _FANOUT_WALL,
     lambda d: d["after"]["summary"]["recall_wall_s"]["mean"], 4.166, 3),
    ("fanout-wall-max-before", _FANOUT_WALL,
     lambda d: d["before"]["summary"]["recall_wall_s"]["max"], 57.67, 2),
    ("fanout-wall-max-after", _FANOUT_WALL,
     lambda d: d["after"]["summary"]["recall_wall_s"]["max"], 7.51, 2),
    ("fanout-chars-before", _FANOUT_CHARS,
     lambda d: d["before"]["summary"]["recall_served_chars"]["mean"],
     178110.3, 1),
    ("fanout-chars-after", _FANOUT_CHARS,
     lambda d: d["after"]["summary"]["recall_served_chars"]["mean"],
     77546.4, 1),
    ("fanout-hits-before", _FANOUT_LOSS,
     lambda d: d["before"]["summary"]["recall_expected_hits"], 20, 0),
    ("fanout-hits-after", _FANOUT_LOSS,
     lambda d: d["after"]["summary"]["recall_expected_hits"], 20, 0),
    ("fanout-targets-lost", _FANOUT_LOSS,
     lambda d: len(d["targets_lost"]), 0, 0),
    ("fanout-n", "20 relational questions — the twelve",
     lambda d: d["n_questions"], 20, 0),
    ("fanout-texts-before", "2,116 texts → 558",
     lambda d: d["structural_identity"]["texts_total_before"], 2116, 0),
    ("fanout-texts-after", "2,116 texts → 558",
     lambda d: d["structural_identity"]["texts_total_after"], 558, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(FANOUT_CAP,),
        value=_val, stated=_stated, places=_places))

# The same run's evals/README table, plus the structural-identity row that
# says WHY no target was lost: the caps bound searches, not expansion.
_FANOUT_README_SEARCHES = "searches issued  mean     89.15      12.40"
_FANOUT_README_WALL = "recall wall (s)  mean     25.25        4.166"
_FANOUT_README_TEXTS = "2,116 texts before, 558 after"
_FANOUT_README_STRUCT = ("identical on all 20 questions"
                         "\n  (`structural_identity`)")
for _cid, _needle, _val, _stated, _places in [
    ("fanout-readme-searches-before", _FANOUT_README_SEARCHES,
     lambda d: d["before"]["summary"]["searches_issued"]["mean"], 89.15, 2),
    ("fanout-readme-searches-after", _FANOUT_README_SEARCHES,
     lambda d: d["after"]["summary"]["searches_issued"]["mean"], 12.40, 2),
    ("fanout-readme-wall-before", _FANOUT_README_WALL,
     lambda d: d["before"]["summary"]["recall_wall_s"]["mean"], 25.25, 3),
    ("fanout-readme-wall-after", _FANOUT_README_WALL,
     lambda d: d["after"]["summary"]["recall_wall_s"]["mean"], 4.166, 3),
    ("fanout-readme-texts-before", _FANOUT_README_TEXTS,
     lambda d: d["structural_identity"]["texts_total_before"], 2116, 0),
    ("fanout-readme-texts-after", _FANOUT_README_TEXTS,
     lambda d: d["structural_identity"]["texts_total_after"], 558, 0),
    ("fanout-readme-entities-identical", _FANOUT_README_STRUCT,
     lambda d: d["structural_identity"][
         "questions_with_different_entity_count"], 0, 0),
    ("fanout-readme-edges-identical", _FANOUT_README_STRUCT,
     lambda d: d["structural_identity"][
         "questions_with_different_edge_count"], 0, 0),
    ("fanout-readme-part-of-arrivals", "1,046 of the 1,763 added",
     lambda d: d["after"]["summary"]["arrivals_total"]["via_part_of"],
     1046, 0),
    ("fanout-readme-added-arrivals", "1,046 of the 1,763 added",
     lambda d: d["after"]["summary"]["arrivals_total"]["added"], 1763, 0),
    ("fanout-readme-search-hits", "found 18 of the 20 targets",
     lambda d: d["after"]["summary"]["search_expected_hits"], 18, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(FANOUT_CAP,),
        value=_val, stated=_stated, places=_places))

# The retrieval guide restates the same run's headline pair; a restatement
# is a claim like any other.
_FANOUT_GUIDE_BEFORE = "mean of 89.15 searches and 25.25 s per call (max 205 and\n57.67 s)"
_FANOUT_GUIDE_AFTER = "call to 12.40 searches and 4.166 s"
for _cid, _needle, _val, _stated, _places in [
    ("fanout-guide-searches-before", _FANOUT_GUIDE_BEFORE,
     lambda d: d["before"]["summary"]["searches_issued"]["mean"], 89.15, 2),
    ("fanout-guide-wall-before", _FANOUT_GUIDE_BEFORE,
     lambda d: d["before"]["summary"]["recall_wall_s"]["mean"], 25.25, 3),
    ("fanout-guide-searches-max-before", _FANOUT_GUIDE_BEFORE,
     lambda d: d["before"]["summary"]["searches_issued"]["max"], 205, 0),
    ("fanout-guide-wall-max-before", _FANOUT_GUIDE_BEFORE,
     lambda d: d["before"]["summary"]["recall_wall_s"]["max"], 57.67, 2),
    ("fanout-guide-searches-after", _FANOUT_GUIDE_AFTER,
     lambda d: d["after"]["summary"]["searches_issued"]["mean"], 12.40, 2),
    ("fanout-guide-wall-after", _FANOUT_GUIDE_AFTER,
     lambda d: d["after"]["summary"]["recall_wall_s"]["mean"], 4.166, 3),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=RETRIEVAL_GUIDE, needle=_needle, artifacts=(FANOUT_CAP,),
        value=_val, stated=_stated, places=_places))

# The hit CHANNEL — the power of the targets_lost check. Only a target
# carried by `texts` could be lost (the entity sets are identical before
# and after by construction), so the entity/texts split is what says
# whether a clean `targets_lost` means anything.
_FANOUT_CHANNELS_CH = "**3 of the 20** arrived on `texts` (17 on `entity`)"
_FANOUT_CHANNELS_EV = "17 targets arrived on `entity` (where the check has no"
for _cid, _doc, _needle, _val, _stated in [
    ("fanout-channel-texts-changelog", CHANGELOG, _FANOUT_CHANNELS_CH,
     lambda d: d["after"]["summary"]["hit_channels"]["texts"], 3),
    ("fanout-channel-entity-changelog", CHANGELOG, _FANOUT_CHANNELS_CH,
     lambda d: d["after"]["summary"]["hit_channels"]["entity"], 17),
    ("fanout-channel-texts-evals", EVALS, _FANOUT_CHANNELS_EV,
     lambda d: d["before"]["summary"]["hit_channels"]["texts"], 3),
    ("fanout-channel-entity-evals", EVALS, _FANOUT_CHANNELS_EV,
     lambda d: d["before"]["summary"]["hit_channels"]["entity"], 17),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(FANOUT_CAP,),
        value=_val, stated=_stated, places=0))
_TELEM_NEEDLE = "| **events with any downstream signal** | **1** (0.074%) |"
CLAIMS.append(Claim(
    id="telemetry-labelled-events", doc=EVALS, needle=_TELEM_NEEDLE,
    artifacts=(TELEMETRY_REVIEW,),
    value=lambda d: d["labels"]["events_with_any_downstream_signal"],
    stated=1, places=0))
CLAIMS.append(Claim(
    id="telemetry-logged-events", doc=EVALS,
    needle="| logged events | 1349 |", artifacts=(TELEMETRY_REVIEW,),
    value=lambda d: d["events"]["n_events"], stated=1349, places=0))
CLAIMS.append(Claim(
    id="telemetry-explicit-reinforcements", doc=EVALS,
    needle="| `entries.explicit_reinforcements`, bank-wide sum | **0** |",
    artifacts=(TELEMETRY_REVIEW,),
    value=lambda d: d["bank"]["entries_explicit_reinforcements_total"],
    stated=0, places=0))


def _replay(arm: str, metric: str):
    return lambda d: d["results"]["logged-top1"]["arms"][arm][metric]


def _dig(d: dict, path: tuple[str, ...]):
    for k in path:
        d = d[k]
    return d


for _arm, _needle, _mrr, _h1 in [
    ("shipped",
     "| `shipped` (deployed config) | 0.784 | 0.668 | 0.888 | 0.948 |",
     0.784, 0.668),
    ("bm25_off",
     "| `bm25_off` | 0.689 | 0.544 | 0.812 | 0.920 |",
     0.689, 0.544),
    ("rerank_on",
     "| `rerank_on` | 0.606 | 0.368 | 0.852 | 0.948 |",
     0.606, 0.368),
]:
    CLAIMS.append(Claim(
        id=f"replay-{_arm}-mrr", doc=EVALS, needle=_needle,
        artifacts=(RETRIEVAL_REPLAY,), value=_replay(_arm, "mrr"),
        stated=_mrr, places=3))
    CLAIMS.append(Claim(
        id=f"replay-{_arm}-hit1", doc=EVALS, needle=_needle,
        artifacts=(RETRIEVAL_REPLAY,), value=_replay(_arm, "hit@1"),
        stated=_h1, places=3))

# The graph shape and the recall-vs-search price. The published cost
# ratios are the headline of lever 6, so both are pinned; the hit-rate
# column is deliberately NOT pinned as a quality claim (both arms are at
# the ceiling, which the prose says outright).
_GRAPH_SHAPE_NEEDLE = "| entities | 5504 |"
for _cid, _path, _stated in [
    ("graph-entities", ("graph_shape", "entities"), 5504),
    ("graph-edges-live", ("graph_shape", "edges_live"), 4020),
    ("graph-dead-weight", ("graph_shape", "dead_weight_entities", "count"),
     421),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS,
        needle=(_GRAPH_SHAPE_NEEDLE if _cid == "graph-entities"
                else "| edges (live / all versions) | 4020 / 4247 |"
                if _cid == "graph-edges-live"
                else "| dead weight (only `part-of` edges, no current fact)"
                     " | 421 |"),
        artifacts=(GRAPH_ABLATION,),
        value=(lambda p: lambda d: _dig(d, p))(_path),
        stated=_stated, places=0))

_REL = ("ablation", "relational_questions", "summary")
CLAIMS.append(Claim(
    id="graph-recall-chars-ratio", doc=EVALS,
    needle="27× the characters at 74× the wall time",
    artifacts=(GRAPH_ABLATION,),
    value=lambda d: _dig(d, _REL + ("chars_ratio_recall_over_search",)),
    stated=27, places=0))
CLAIMS.append(Claim(
    id="graph-recall-time-ratio", doc=EVALS,
    needle="27× the characters at 74× the wall time",
    artifacts=(GRAPH_ABLATION,),
    value=lambda d: _dig(d, _REL + ("time_ratio_recall_over_search",)),
    stated=74, places=0))
CLAIMS.append(Claim(
    id="graph-arrivals-added", doc=EVALS,
    needle="Of the 524\nentities `recall` added beyond its seeds",
    artifacts=(GRAPH_ABLATION,),
    value=lambda d: _dig(d, _REL + ("arrivals_total", "added")),
    stated=524, places=0))
# One needle PER ROW. Until the 2026-09-04 review these four claims all
# carried the `unlinked` row's text, so three of them verified a row that
# does not state their number: the hub/part-of/domain counts could each be
# edited to anything and stay green.
for _cid, _key, _needle, _stated in [
    ("hub", "via_hub",
     "| touches a hub (degree >= p95 = 5) | 520 | 99.2% |", 520),
    ("part-of", "via_part_of",
     "| only `part-of` edges | 225 | 42.9% |", 225),
    ("domain", "via_domain",
     "| at least one domain relation | 299 | 57.1% |", 299),
    ("unlinked", "unlinked",
     "| unlinked (came from the re-query, not an edge) | 0 | 0% |", 0),
]:
    CLAIMS.append(Claim(
        id=f"graph-arrivals-{_cid}", doc=EVALS, needle=_needle,
        artifacts=(GRAPH_ABLATION,),
        value=(lambda k: lambda d: _dig(d, _REL + ("arrivals_total", k)))(_key),
        stated=_stated, places=0))
# The hub threshold the "touches a hub" row names, from the same run.
CLAIMS.append(Claim(
    id="graph-hub-degree-p95", doc=EVALS,
    needle="| touches a hub (degree >= p95 = 5) | 520 | 99.2% |",
    artifacts=(GRAPH_ABLATION,), value=lambda d: d["hub_degree_p95"],
    stated=5, places=0))


# The per-arm MEDIAN latency. Added 2026-09-04 in pre-merge review: the
# table shipped 0.234 / 0.101 / 0.394 s, none of which the artifact
# carries, because nothing pinned the latency column while MRR and hit@1
# beside it were pinned. The ~165 ms BM25 cost in the prose below the
# table is the difference of the first two, so pinning both pins it.
_LAT = "median_latency_s"
for _arm, _needle, _stated in [
    ("shipped",
     "| `shipped` (deployed config) | 0.784 | 0.668 | 0.888 | 0.948 |"
     " 0.305 s |", 0.305),
    ("bm25_off",
     "| `bm25_off` | 0.689 | 0.544 | 0.812 | 0.920 | 0.140 s |", 0.140),
    ("rerank_on",
     "| `rerank_on` | 0.606 | 0.368 | 0.852 | 0.948 | 0.694 s |", 0.694),
]:
    CLAIMS.append(Claim(
        id=f"replay-{_arm}-median-latency", doc=EVALS, needle=_needle,
        artifacts=(RETRIEVAL_REPLAY,), value=_replay(_arm, _LAT),
        stated=_stated, places=3))

# `memory_recall`'s per-call wall time. The docs and the harness comment
# both quoted "~2.5 minutes per call" until the 2026-09-04 pre-merge
# review; the artifact says 32.4 s / 44.3 s mean, 73.0 s worst case. The
# figure sizes every run of this harness, so it is pinned at both means.
_LOG = ("ablation", "logged_queries", "summary")
_WALL_NEEDLE = "| mean wall time | 0.44 s | 32.4 s | 0.39 s | 44.3 s |"
for _cid, _path, _stated in [
    ("relational", _REL + ("recall", "mean_wall_s"), 32.4),
    ("logged", _LOG + ("recall", "mean_wall_s"), 44.3),
]:
    CLAIMS.append(Claim(
        id=f"graph-recall-mean-wall-{_cid}", doc=EVALS, needle=_WALL_NEEDLE,
        artifacts=(GRAPH_ABLATION,),
        value=(lambda p: lambda d: _dig(d, p))(_path),
        stated=_stated, places=1))
CLAIMS.append(Claim(
    id="graph-recall-max-wall", doc=EVALS,
    needle="max\n73.0 s), and small enough that the hit-rate column is a",
    artifacts=(GRAPH_ABLATION,),
    value=lambda d: max(q["recall"]["wall_s"] for q in
                        d["ablation"]["relational_questions"]["per_question"]),
    stated=73.0, places=1))


# ── the rest of the 2026-09-04 campaign's published numbers ──────────────
# Added in the same pre-merge review that fixed the arrivals needles: the
# three sections above published ~50 figures and pinned 20 of them, so a
# rerun against a later bank could have moved the unpinned ones silently.
# Everything a reader would quote back is pinned here; per-day event
# counts, PR/schema references and arithmetic restated in prose are not.

# -- telemetry review -----------------------------------------------------
_SESS_NEEDLE = "| distinct sessions / episodes | 60 / 101 |"
_SERVED_LEN_NEEDLE = ("| served-list length: mean / mode | 4.94 / 5 "
                      "(146 events served exactly 1; 0 served nothing) |")
_PARAMS_NEEDLE = "| `params` coverage (v32+) | 790 / 1349 (58.6%) |"
_FACTS_NEEDLE = ("| `served_facts` coverage (v34+) | 160 / 1349 (11.9%), "
                 "798 facts |")
_JOIN_NEEDLE = ("| served entry ids that still resolve in `entries` | "
                "6666 of 6666 (no dangling ids) |")
_SLOTS_NEEDLE = "| `slot_reads` | 605 slots, 807 serves — all serve-side |"
_USES_NEEDLE = ("| `retrieval_uses` rows | 1 (`used_via=get`, served rank 0, "
                "72 s after the serve) |")
for _cid, _needle, _val, _stated, _places in [
    ("telemetry-sessions", _SESS_NEEDLE,
     lambda d: d["events"]["distinct_sessions"], 60, 0),
    ("telemetry-episodes", _SESS_NEEDLE,
     lambda d: d["events"]["distinct_episodes"], 101, 0),
    ("telemetry-signal-pct", _TELEM_NEEDLE,
     lambda d: d["labels"]["events_with_any_downstream_signal_pct"],
     0.074, 3),
    ("telemetry-uses-rows", _USES_NEEDLE, lambda d: d["uses"]["n_uses"],
     1, 0),
    ("telemetry-uses-rank", _USES_NEEDLE,
     lambda d: d["uses"]["detail"][0]["served_rank"], 0, 0),
    ("telemetry-uses-latency", _USES_NEEDLE,
     lambda d: d["uses"]["detail"][0]["latency_s"], 72.0, 0),
    ("telemetry-mean-served-len", _SERVED_LEN_NEEDLE,
     lambda d: d["events"]["mean_served_len"], 4.94, 2),
    ("telemetry-mode-served-len", _SERVED_LEN_NEEDLE,
     lambda d: int(max(d["events"]["served_len_distribution"].items(),
                       key=lambda kv: kv[1])[0]), 5, 0),
    ("telemetry-served-len-1", _SERVED_LEN_NEEDLE,
     lambda d: d["events"]["served_len_distribution"]["1"], 146, 0),
    ("telemetry-zero-result-events", _SERVED_LEN_NEEDLE,
     lambda d: d["events"]["zero_result_events"], 0, 0),
    ("telemetry-params-rows", _PARAMS_NEEDLE,
     lambda d: d["events"]["params_coverage"]["rows"], 790, 0),
    ("telemetry-params-pct", _PARAMS_NEEDLE,
     lambda d: d["events"]["params_coverage"]["pct"], 58.6, 1),
    # The prose below the table rounds the same coverage to a whole 59%.
    ("telemetry-params-pct-prose",
     "join, and 59% of rows carry the ranking-knob snapshot",
     lambda d: d["events"]["params_coverage"]["pct"], 59, 0),
    ("telemetry-served-facts-rows", _FACTS_NEEDLE,
     lambda d: d["events"]["served_facts_coverage"]["rows"], 160, 0),
    ("telemetry-served-facts-pct", _FACTS_NEEDLE,
     lambda d: d["events"]["served_facts_coverage"]["pct"], 11.9, 1),
    ("telemetry-served-facts-total", _FACTS_NEEDLE,
     lambda d: d["events"]["served_facts_coverage"]["total_facts_served"],
     798, 0),
    ("telemetry-id-join-resolved", _JOIN_NEEDLE,
     lambda d: d["labels"]["served_id_join"]["served_ids_still_in_entries"],
     6666, 0),
    ("telemetry-id-join-dangling", _JOIN_NEEDLE,
     lambda d: d["labels"]["served_id_join"]["served_ids_dangling"], 0, 0),
    ("telemetry-slot-read-rows", _SLOTS_NEEDLE,
     lambda d: d["bank"]["slot_reads_rows"], 605, 0),
    ("telemetry-slot-read-serves", _SLOTS_NEEDLE,
     lambda d: d["bank"]["slot_reads_total"], 807, 0),
    # The go/no-go sentence: how far short of the Phase-1 label floor.
    ("telemetry-shortfall",
     "so Phase 1 is 299 labelled events short of its own",
     lambda d: d["verdict"]["shortfall"], 299, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(TELEMETRY_REVIEW,),
        value=_val, stated=_stated, places=_places))

# -- offline replay -------------------------------------------------------
# The run size, which bounds how much the arm table can claim.
_REPLAY_RUN_NEEDLE = "250 sampled events, top_k=6"
CLAIMS.append(Claim(
    id="replay-sample-size", doc=EVALS, needle=_REPLAY_RUN_NEEDLE,
    artifacts=(RETRIEVAL_REPLAY,),
    value=lambda d: d["results"]["logged-top1"]["n_cases"],
    stated=250, places=0))
CLAIMS.append(Claim(
    id="replay-top-k", doc=EVALS, needle=_REPLAY_RUN_NEEDLE,
    artifacts=(RETRIEVAL_REPLAY,), value=lambda d: d["top_k"],
    stated=6, places=0))
# hit@3 / hit@6 complete the arm table. hit@6 carries the "the reranker
# only re-orders the same six" reading, so it is a claim, not decoration.
for _arm, _needle, _h3, _h6 in [
    ("shipped",
     "| `shipped` (deployed config) | 0.784 | 0.668 | 0.888 | 0.948 |",
     0.888, 0.948),
    ("bm25_off", "| `bm25_off` | 0.689 | 0.544 | 0.812 | 0.920 |",
     0.812, 0.920),
    ("rerank_on", "| `rerank_on` | 0.606 | 0.368 | 0.852 | 0.948 |",
     0.852, 0.948),
]:
    CLAIMS.append(Claim(
        id=f"replay-{_arm}-hit3", doc=EVALS, needle=_needle,
        artifacts=(RETRIEVAL_REPLAY,), value=_replay(_arm, "hit@3"),
        stated=_h3, places=3))
    CLAIMS.append(Claim(
        id=f"replay-{_arm}-hit6", doc=EVALS, needle=_needle,
        artifacts=(RETRIEVAL_REPLAY,), value=_replay(_arm, "hit@6"),
        stated=_h6, places=3))

# -- graph shape ----------------------------------------------------------
_DEG_NEEDLE = "| degree p50 / p95 / max | 1 / 5 / 132 |"
_NOEDGE_NEEDLE = "| entities with no live edge at all | 1156 (21%) |"
for _cid, _needle, _val, _stated, _places in [
    ("graph-edges-all-versions",
     "| edges (live / all versions) | 4020 / 4247 |",
     lambda d: d["graph_shape"]["edges_all_versions"], 4247, 0),
    ("graph-degree-p50", _DEG_NEEDLE,
     lambda d: d["graph_shape"]["degree_p50"], 1, 0),
    ("graph-degree-p95", _DEG_NEEDLE,
     lambda d: d["graph_shape"]["degree_p95"], 5, 0),
    ("graph-degree-max", _DEG_NEEDLE,
     lambda d: d["graph_shape"]["degree_max"], 132, 0),
    ("graph-part-of-share",
     "| `part-of` share of live edges | 19.0% |",
     lambda d: d["graph_shape"]["part_of_share"] * 100, 19.0, 1),
    ("graph-no-live-edge", _NOEDGE_NEEDLE,
     lambda d: d["graph_shape"]["entities_with_no_live_edge"], 1156, 0),
    ("graph-no-live-edge-pct", _NOEDGE_NEEDLE,
     lambda d: (d["graph_shape"]["entities_with_no_live_edge"]
                / d["graph_shape"]["entities"] * 100), 21, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(GRAPH_ABLATION,),
        value=_val, stated=_stated, places=_places))

# The 13-relation breakdown is published as one wrapped prose sentence, so
# each relation gets the fragment that states its own count as its needle
# (`hosts` straddles the line break, hence the embedded newline).
for _rel, _needle, _stated in [
    ("prefers", "`prefers` 929", 929),
    ("part-of", "`part-of` 765", 765),
    ("uses", "`uses` 736", 736),
    ("configures", "`configures` 272", 272),
    ("depends-on", "`depends-on` 272", 272),
    ("related-to", "`related-to` 181", 181),
    ("implements", "`implements` 181", 181),
    ("avoids", "`avoids` 162", 162),
    ("tests", "`tests` 148", 148),
    ("runs-on", "`runs-on` 139", 139),
    ("stores-data-in", "`stores-data-in` 116", 116),
    ("hosts", "`hosts`\n70", 70),
    ("superseded-by", "`superseded-by` 49", 49),
]:
    CLAIMS.append(Claim(
        id=f"graph-edges-{_rel}", doc=EVALS, needle=_needle,
        artifacts=(GRAPH_ABLATION,),
        value=(lambda r: lambda d:
               d["graph_shape"]["edges_by_relation"][r])(_rel),
        stated=_stated, places=0))


def _comparator(term: str):
    return lambda d: next(
        r["entries_mentioning"] for r in
        d["graph_shape"]["comparator_coverage"]["detail"]
        if r["term"] == term)


# The comparator gap. The finding is that these two clear the threshold and
# still have no node, so both entry counts and the threshold are
# load-bearing.
for _cid, _needle, _val, _stated in [
    ("graph-comparator-naive-rag", "`naive rag` (16 entries)",
     _comparator("naive rag"), 16),
    ("graph-comparator-titans", "`titans`\n  (21 entries)",
     _comparator("titans"), 21),
    ("graph-comparator-threshold", "are mentioned in five or more entries",
     lambda d: d["graph_shape"]["comparator_coverage"]["threshold_entries"],
     5),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(GRAPH_ABLATION,),
        value=_val, stated=_stated, places=0))

# -- recall vs search -----------------------------------------------------
# The run size first: at n=8 / n=4 the hit rows are a ceiling, which is the
# caveat the prose leans on, so both the n and the hit rates are pinned.
_N_NEEDLE = ("8 of the 30 relational questions and 4 logged queries — the "
             "run size")
_CHARS_NEEDLE = "| mean served chars | 6932 | 184641 | 6649 | 74186 |"
_HIT_NEEDLE = "| expected entity/entry found | 8/8 | 8/8 | 4/4 | 4/4 |"
_ONLY_NEEDLE = "| recall-only hits | — | 0 | — | 0 |"
_LOG_RATIO_NEEDLE = "(11× / 114× on the logged set)"
for _cid, _needle, _path, _stated, _places in [
    ("ablation-n-relational", _N_NEEDLE, _REL + ("n",), 8, 0),
    ("ablation-n-logged", _N_NEEDLE, _LOG + ("n",), 4, 0),
    ("ablation-chars-rel-search", _CHARS_NEEDLE,
     _REL + ("search", "mean_served_chars"), 6932, 0),
    ("ablation-chars-rel-recall", _CHARS_NEEDLE,
     _REL + ("recall", "mean_served_chars"), 184641, 0),
    ("ablation-chars-log-search", _CHARS_NEEDLE,
     _LOG + ("search", "mean_served_chars"), 6649, 0),
    ("ablation-chars-log-recall", _CHARS_NEEDLE,
     _LOG + ("recall", "mean_served_chars"), 74186, 0),
    ("ablation-wall-rel-search", _WALL_NEEDLE,
     _REL + ("search", "mean_wall_s"), 0.44, 2),
    ("ablation-wall-log-search", _WALL_NEEDLE,
     _LOG + ("search", "mean_wall_s"), 0.39, 2),
    ("ablation-hit-rel-search", _HIT_NEEDLE,
     _REL + ("search", "expected_hit_rate"), 1.0, 2),
    ("ablation-hit-rel-recall", _HIT_NEEDLE,
     _REL + ("recall", "expected_hit_rate"), 1.0, 2),
    ("ablation-hit-log-search", _HIT_NEEDLE,
     _LOG + ("search", "expected_hit_rate"), 1.0, 2),
    ("ablation-hit-log-recall", _HIT_NEEDLE,
     _LOG + ("recall", "expected_hit_rate"), 1.0, 2),
    ("ablation-recall-only-rel", _ONLY_NEEDLE,
     _REL + ("recall_only_hits",), 0, 0),
    ("ablation-recall-only-log", _ONLY_NEEDLE,
     _LOG + ("recall_only_hits",), 0, 0),
    ("graph-recall-chars-ratio-logged", _LOG_RATIO_NEEDLE,
     _LOG + ("chars_ratio_recall_over_search",), 11, 0),
    ("graph-recall-time-ratio-logged", _LOG_RATIO_NEEDLE,
     _LOG + ("time_ratio_recall_over_search",), 114, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(GRAPH_ABLATION,),
        value=(lambda p: lambda d: _dig(d, p))(_path),
        stated=_stated, places=_places))


# ── the agent-side token ledger (2026-09-04) ──────────────────────────────
# evals/README.md's "Agent-side token ledger" section publishes what an MCP
# client pays per call, before and after the payload cuts. Unlike the
# accuracy tables above this needs no GPU — it is pure counting — so every
# cell is pinnable, and every cell is pinned.
# Promoted 2026-09-04 to r3 after the pre-merge review, twice over. r1
# measured the lean fact_get projection while it still dropped
# source_entries, and picked its widest slots from a 2,000-row prefix of
# the fact dump. r2 fixed both and then measured `superseded_by_text`
# truncated — a field with no recovery path, whose truncation was
# REMOVED before merge, so r2's headline priced a payload this repo does
# not ship. r3 prices the shipped one. r1 and r2 stay committed as
# pre-review records and are deliberately cited by nothing.
LEDGER = RESULTS + "agent-token-ledger-20260904-r3.json"


def _ledger_manifest(tier: str, key: str):
    return lambda d: d["manifest"][tier][key]


def _ledger_search(scope: str, arm: str, part: str, stat: str = "mean"):
    return lambda d: d[scope]["aggregate"][arm][part][stat]


_LEDGER_MANIFEST_ROWS = [
    ("minimal", "| tool manifest, `minimal` tier (9 tools) | 7,015 | 1,753 |",
     7015, 1753),
    ("core", "| tool manifest, `core` tier (22 tools) | 14,076 | 3,519 |",
     14076, 3519),
    ("full", "| tool manifest, `full` tier (35 tools) | 22,719 | 5,679 |",
     22719, 5679),
]
for _tier, _needle, _chars, _toks in _LEDGER_MANIFEST_ROWS:
    CLAIMS.append(Claim(
        id=f"ledger-manifest-{_tier}-chars", doc=EVALS, needle=_needle,
        artifacts=(LEDGER,), value=_ledger_manifest(_tier, "chars"),
        stated=_chars, places=0))
    CLAIMS.append(Claim(
        id=f"ledger-manifest-{_tier}-tokens", doc=EVALS, needle=_needle,
        artifacts=(LEDGER,), value=_ledger_manifest(_tier, "approx_tokens"),
        stated=_toks, places=0))

# RAW chars, not the JSON encoding the other cells count: the hook writes
# this block into the session as plain text (2026-09-04 review finding —
# the README published the 7,644 JSON size for a non-JSON surface).
_LEDGER_SESSION = ("| served session-start block (`MEMORY_LOOP_BLOCK`) "
                   "| 7,492 | 1,873 |")
CLAIMS.append(Claim(
    id="ledger-session-block-chars", doc=EVALS, needle=_LEDGER_SESSION,
    artifacts=(LEDGER,), value=lambda d: d["session_start_block"]["raw_chars"],
    stated=7492, places=0))
CLAIMS.append(Claim(
    id="ledger-session-block-tokens", doc=EVALS, needle=_LEDGER_SESSION,
    artifacts=(LEDGER,),
    value=lambda d: d["session_start_block"]["raw_approx_tokens"],
    stated=1873, places=0))
CLAIMS.append(Claim(
    id="ledger-manifest-full-split", doc=EVALS,
    needle="(full tier: 14,523 + 8,196)", artifacts=(LEDGER,),
    value=_ledger_manifest("full", "description_chars"),
    stated=14523, places=0))
CLAIMS.append(Claim(
    id="ledger-manifest-full-params", doc=EVALS,
    needle="(full tier: 14,523 + 8,196)", artifacts=(LEDGER,),
    value=_ledger_manifest("full", "param_description_chars"),
    stated=8196, places=0))

# The two before/after tables. `search` is the tool default (top_k=8);
# `search_narrow` is top_k=3, the only place cut (b) can show.
_LEDGER_SEARCH_ROWS = [
    ("total", "total_chars", "| **total** | **14,745** | **9,951** | **−33%** |",
     14745, 9951),
    ("entries", "entries_chars", "| entries block | 12,637 | 7,842 | −38% |",
     12637, 7842),
    ("text", "entries_text_chars",
     "| — entry `text` | 9,464 | 4,550 | −52% |", 9464, 4550),
    # The exempted field, published as its own row (2026-09-04 review
    # finding): it is a sixth of the "before" payload, and leaving it
    # inside "entries block" left ~2,400 chars unaccounted for between
    # the block total and text + metadata. Identical in both arms
    # BECAUSE it is exempt — that identity is the pin on the exemption.
    ("superseded", "entries_superseded_text_chars",
     "| — `superseded_by_text` | 2,406 | 2,406 | — |", 2406, 2406),
    ("meta", "entries_other_chars",
     "| — entry metadata | 767 | 887 | +16% |", 767, 887),
    ("cortex", "cortex_chars", "| cortex block | 1,853 | 1,853 | — |",
     1853, 1853),
    ("tokens", "total_approx_tokens",
     "| approx tokens | 3,686 | 2,487 | −33% |", 3686, 2487),
]
for _slug, _part, _needle, _before, _after in _LEDGER_SEARCH_ROWS:
    CLAIMS.append(Claim(
        id=f"ledger-search-{_slug}-before", doc=EVALS, needle=_needle,
        artifacts=(LEDGER,), value=_ledger_search("search", "before", _part),
        stated=_before, places=0))
    CLAIMS.append(Claim(
        id=f"ledger-search-{_slug}-after", doc=EVALS, needle=_needle,
        artifacts=(LEDGER,), value=_ledger_search("search", "after", _part),
        stated=_after, places=0))

_LEDGER_NARROW_ROWS = [
    ("total", "total_chars", "| **total** | **6,870** | **4,290** | **−38%** |",
     6870, 4290),
    ("text", "entries_text_chars",
     "| entry `text` | 3,537 | 1,712 | −52% |", 3537, 1712),
    ("superseded", "entries_superseded_text_chars",
     "| `superseded_by_text` | 931 | 931 | — |", 931, 931),
    ("cortex", "cortex_chars",
     "| cortex block (5 facts → 3) | 1,853 | 1,107 | −40% |", 1853, 1107),
]
for _slug, _part, _needle, _before, _after in _LEDGER_NARROW_ROWS:
    CLAIMS.append(Claim(
        id=f"ledger-narrow-{_slug}-before", doc=EVALS, needle=_needle,
        artifacts=(LEDGER,),
        value=_ledger_search("search_narrow", "before", _part),
        stated=_before, places=0))
    CLAIMS.append(Claim(
        id=f"ledger-narrow-{_slug}-after", doc=EVALS, needle=_needle,
        artifacts=(LEDGER,),
        value=_ledger_search("search_narrow", "after", _part),
        stated=_after, places=0))

_LEDGER_MEDIANS = "Median total 15,325 → 9,613; p90 18,886 → 12,583."
for _cid, _arm, _stat, _stated in [
    ("median-before", "before", "median", 15325),
    ("median-after", "after", "median", 9613),
    ("p90-before", "before", "p90", 18886),
    ("p90-after", "after", "p90", 12583),
]:
    CLAIMS.append(Claim(
        id=f"ledger-search-{_cid}", doc=EVALS, needle=_LEDGER_MEDIANS,
        artifacts=(LEDGER,),
        value=_ledger_search("search", _arm, "total_chars", _stat),
        stated=_stated, places=0))

_LEDGER_FACT = ("`memory_fact_get`, over the five widest current slots in "
                "the bank: **2,175 →\n1,296 chars** mean (median 2,281 → 1,128)")
for _cid, _arm, _stat, _stated in [
    ("mean-before", "before", "mean", 2175),
    ("mean-after", "after", "mean", 1296),
    ("median-before", "before", "median", 2281),
    ("median-after", "after", "median", 1128),
]:
    CLAIMS.append(Claim(
        id=f"ledger-factget-{_cid}", doc=EVALS, needle=_LEDGER_FACT,
        artifacts=(LEDGER,),
        value=(lambda a, s: lambda d: d["fact_get"]["aggregate"][a][s])(
            _arm, _stat),
        stated=_stated, places=0))

# The cap's justification — the reason 600 is 600 rather than a round guess.
_LEDGER_CAP = ("Served entry `text` runs mean **1,180** chars, median 1,149, "
               "p90 1,794 over\nthe 120 entries the 15 queries returned. A "
               "600-char cap therefore clips 88%")
# The cap the run priced, read from ``McpConfig`` rather than restated in
# the harness (2026-09-04 review finding), so a default change re-prices
# the artifact instead of desynchronising it from this page.
CLAIMS.append(Claim(
    id="ledger-entry-text-cap", doc=EVALS, needle=_LEDGER_CAP,
    artifacts=(LEDGER,),
    value=lambda d: d["search"]["entry_text"]["entry_text_chars"],
    stated=600, places=0))
for _cid, _get, _stated in [
    ("mean", lambda d: d["search"]["entry_text"]["raw_chars"]["mean"], 1180),
    ("median", lambda d: d["search"]["entry_text"]["raw_chars"]["median"], 1149),
    ("p90", lambda d: d["search"]["entry_text"]["raw_chars"]["p90"], 1794),
    ("n", lambda d: d["search"]["entry_text"]["entries"], 120),
]:
    CLAIMS.append(Claim(
        id=f"ledger-entry-text-{_cid}", doc=EVALS, needle=_LEDGER_CAP,
        artifacts=(LEDGER,), value=_get, stated=_stated, places=0))
CLAIMS.append(Claim(
    id="ledger-entry-text-share-over-600", doc=EVALS, needle=_LEDGER_CAP,
    artifacts=(LEDGER,),
    value=lambda d: d["search"]["entry_text"]["share_over_cap"],
    stated=0.883, places=2))

# memory_recall's call amplification — the finding the ledger surfaced and
# deliberately did NOT fix.
_LEDGER_RECALL = ("A 3-hop `memory_recall` issues **35 `service.search` "
                  "calls on average** and\nup to **66** on a single question")
CLAIMS.append(Claim(
    id="ledger-recall-mean-searches", doc=EVALS, needle=_LEDGER_RECALL,
    artifacts=(LEDGER,),
    value=lambda d: d["recall"]["aggregate"]["service_search_calls"]["mean"],
    stated=35, places=0))
CLAIMS.append(Claim(
    id="ledger-recall-max-searches", doc=EVALS, needle=_LEDGER_RECALL,
    artifacts=(LEDGER,),
    value=lambda d: d["recall"]["aggregate"]["service_search_calls"]["max"],
    stated=66, places=0))
_LEDGER_RECALL_SIZE = ("4,243 chars mean against 10,349 for the same walk "
                       "with `verbose=True`")
CLAIMS.append(Claim(
    id="ledger-recall-compact-chars", doc=EVALS, needle=_LEDGER_RECALL_SIZE,
    artifacts=(LEDGER,),
    value=lambda d: d["recall"]["aggregate"]["chars"]["mean"],
    stated=4243, places=0))
CLAIMS.append(Claim(
    id="ledger-recall-verbose-chars", doc=EVALS, needle=_LEDGER_RECALL_SIZE,
    artifacts=(LEDGER,),
    value=lambda d: sum(r["verbose_chars"] for r in
                        d["recall"]["per_question"]) / len(
                            d["recall"]["per_question"]),
    stated=10349, places=0))
CLAIMS.append(Claim(
    id="ledger-bank-entries", doc=EVALS,
    needle="bank, 1,316 entries, `preset: flat`", artifacts=(LEDGER,),
    value=lambda d: d["bank"]["entries"], stated=1316, places=0))

# The narrow arm's validity condition (2026-09-04 review finding): the
# cortex slice only equals a real top_k=3 call while _pin_constraint_facts
# is a no-op, which holds exactly while no current fact carries a
# distortion_tolerance label. It shipped as a hand-checked sentence with
# no artifact field behind it; the run counts it now.
_LEDGER_LABELS = "carries **0 of 5,509** labelled current facts"
CLAIMS.append(Claim(
    id="ledger-facts-labelled", doc=EVALS, needle=_LEDGER_LABELS,
    artifacts=(LEDGER,), value=lambda d: d["bank"]["facts_labelled"],
    stated=0, places=0))
CLAIMS.append(Claim(
    id="ledger-facts-current", doc=EVALS, needle=_LEDGER_LABELS,
    artifacts=(LEDGER,), value=lambda d: d["bank"]["facts_current"],
    stated=5509, places=0))
# ── token-matched rag arms (2026-09-04, feat/rag-lite-arms) ──────────────
# Three runs, published in the CHANGELOG, evals/README.md and the runbook.
# Every arm mean and every context-token mean below is read straight out of
# the run's own summary; the paired deltas come from the within-run pairing
# artifact, which is itself regenerated byte-exactly by
# tests/test_beam_within_run_pairs.py.
RUNBOOK_RL = "docs/runbooks/raglite-runs-20260904.md"
RL_V38_SUM = (RESULTS +
              "longmemeval-ku-oracle-qwen-27b-raglite-v38.summary.json")
RL_ALL_SUM = (RESULTS + "longmemeval-all-oracle-qwen-27b-"
                        "raglite-all-fresh.summary.json")
RL_SMOKE_SUM = RESULTS + "beam-100K-qwen-27b-raglite-smoke.summary.json"
RL_ALL_PAIRS = (RESULTS + "longmemeval-all-oracle-qwen-27b-"
                          "raglite-all-fresh.arms-vs-rag.json")
BEAM_CHIP12_PAIRS = (RESULTS +
                     "beam-100K-qwen-27b-chip12-b16.arms-vs-rag.json")


def _arm_metric(arm: str, key: str):
    return lambda d: d["arms"][arm][key]


# The BEAM token costs the runbook sizes its budget off, and the CHANGELOG
# quotes. Read from the pairing artifact, which is where the control's own
# cost lives (the control is not an entry under "arms").
_CHIP12_NEEDLE_RUNBOOK = ("rag serves **5,539** tokens/question, hybrid "
                          "6,099, cortex **551**")
for _cid, _val, _stated in [
    ("raglite-chip12-rag-tokens",
     lambda d: d["control_context_tokens_mean"], 5539),
    ("raglite-chip12-hybrid-tokens",
     _arm_metric("hybrid", "context_tokens_mean"), 6099),
    ("raglite-chip12-cortex-tokens",
     _arm_metric("cortex", "context_tokens_mean"), 551),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=RUNBOOK_RL, needle=_CHIP12_NEEDLE_RUNBOOK,
        artifacts=(BEAM_CHIP12_PAIRS,), value=_val, stated=_stated, places=0))

_CHIP12_NEEDLE_CL = "rag control served 5,539 tokens/question against the cortex arm's 551"
CLAIMS.append(Claim(
    id="raglite-chip12-rag-tokens-changelog", doc=CHANGELOG,
    needle=_CHIP12_NEEDLE_CL, artifacts=(BEAM_CHIP12_PAIRS,),
    value=lambda d: d["control_context_tokens_mean"], stated=5539, places=0))
CLAIMS.append(Claim(
    id="raglite-chip12-cortex-tokens-changelog", doc=CHANGELOG,
    needle=_CHIP12_NEEDLE_CL, artifacts=(BEAM_CHIP12_PAIRS,),
    value=_arm_metric("cortex", "context_tokens_mean"), stated=551, places=0))

# Run A — LongMemEval KU oracle, 78 questions, rebuilt onto ceiling-v38.
# Needle is the runbook's table row, which carries accuracy AND tokens.
for _arm, _needle, _acc, _tok in [
    ("rag", "| `rag` (control, 6 turns) | 0.859 | 1184.1 | |", 0.859, 1184.1),
    ("hybrid", "| `hybrid` | 0.846 | 731.3 | |", 0.846, 731.3),
    ("cascade", "| `cascade` (derived) | 0.846 | 389.4 | |", 0.846, 389.4),
    ("rag2", "| `rag2` | 0.551 | 429.7 | |", 0.551, 429.7),
    ("ragb400", "| `ragb400` | 0.500 | 309.0 | 17 of 78 rows over budget |",
     0.500, 309.0),
    ("ragb100",
     "| `ragb100` | 0.333 | 219.2 | 36 of 78 over budget; = `rag1` on 74 of 78 |",
     0.333, 219.2),
    ("rag1", "| `rag1` | 0.321 | 217.1 | |", 0.321, 217.1),
    ("cortex", "| `cortex` | 0.667 | 96.7 | |", 0.667, 96.7),
]:
    CLAIMS.append(Claim(
        id=f"raglite-v38-{_arm}-accuracy", doc=RUNBOOK_RL, needle=_needle,
        artifacts=(RL_V38_SUM,), value=_arm_metric(_arm, "accuracy"),
        stated=_acc, places=3))
    CLAIMS.append(Claim(
        id=f"raglite-v38-{_arm}-tokens", doc=RUNBOOK_RL, needle=_needle,
        artifacts=(RL_V38_SUM,), value=_arm_metric(_arm, "context_tokens"),
        stated=_tok, places=1))

# Run B — BEAM 100K, 2 chats. BEAM reports `score`, not `accuracy`.
for _arm, _needle, _score, _tok in [
    ("hybrid", "| `hybrid` | 0.5629 | 3635 | |", 0.5629, 3635),
    ("rag", "| `rag` (control) | 0.4462 | 3158 | |", 0.4462, 3158),
    ("rag2", "| `rag2` | 0.3396 | 1188 | |", 0.3396, 1188),
    ("cortex", "| `cortex` | 0.2956 | 468 | |", 0.2956, 468),
    ("rag1", "| `rag1` | 0.2750 | 496 | |", 0.2750, 496),
    ("ragb600", "| `ragb600` | 0.2600 | 584 | 12 of 40 rows over budget |",
     0.2600, 584),
]:
    CLAIMS.append(Claim(
        id=f"raglite-smoke-{_arm}-score", doc=RUNBOOK_RL, needle=_needle,
        artifacts=(RL_SMOKE_SUM,), value=_arm_metric(_arm, "score"),
        stated=_score, places=4))
    CLAIMS.append(Claim(
        id=f"raglite-smoke-{_arm}-tokens", doc=RUNBOOK_RL, needle=_needle,
        artifacts=(RL_SMOKE_SUM,), value=_arm_metric(_arm, "context_tokens"),
        stated=_tok, places=0))

# Run C — the whole benchmark, fresh extraction, 500 questions, six types.
for _arm, _needle, _acc, _tok in [
    ("hybrid", "| `hybrid` | 0.730 | 1229.3 | |", 0.730, 1229.3),
    ("cascade", "| `cascade` (derived) | 0.692 | 843.7 | |", 0.692, 843.7),
    ("rag", "| `rag` (control, 6 turns) | 0.690 | 1124.2 | |", 0.690, 1124.2),
    ("ragb400", "| `ragb400` | 0.460 | 312.3 | 98 of 500 rows over budget |",
     0.460, 312.3),
    ("rag2", "| `rag2` | 0.458 | 432.5 | |", 0.458, 432.5),
    ("rag1", "| `rag1` | 0.316 | 206.3 | |", 0.316, 206.3),
    ("cortex", "| `cortex` | 0.310 | 96.5 | |", 0.310, 96.5),
]:
    CLAIMS.append(Claim(
        id=f"raglite-all-{_arm}-accuracy", doc=RUNBOOK_RL, needle=_needle,
        artifacts=(RL_ALL_SUM,), value=_arm_metric(_arm, "accuracy"),
        stated=_acc, places=3))
    CLAIMS.append(Claim(
        id=f"raglite-all-{_arm}-tokens", doc=RUNBOOK_RL, needle=_needle,
        artifacts=(RL_ALL_SUM,), value=_arm_metric(_arm, "context_tokens"),
        stated=_tok, places=1))

# Run C's paired column — a delta, a CI and a permutation p each need the
# artifact that computed them; an aggregate of means cannot justify a p.
for _arm, _needle, _delta, _ci, _p, _p_places, _w, _l in [
    ("hybrid", "| `hybrid` | **+0.040** | 0.031 | 0.015 | 41 / 21 |",
     0.040, 0.031, 0.015, 3, 41, 21),
    ("cascade", "| `cascade` | +0.002 | 0.022 | 1.00 | 16 / 15 |",
     0.002, 0.022, 1.00, 2, 16, 15),
    ("ragb400", "| `ragb400` | \u2212" "0.230 | 0.041 | 0.0001 | 9 / 124 |",
     -0.230, 0.041, 0.0001, 4, 9, 124),
    ("rag2", "| `rag2` | \u2212" "0.232 | 0.042 | 0.0001 | 13 / 129 |",
     -0.232, 0.042, 0.0001, 4, 13, 129),
    ("rag1", "| `rag1` | \u2212" "0.374 | 0.045 | 0.0001 | 8 / 195 |",
     -0.374, 0.045, 0.0001, 4, 8, 195),
    ("cortex", "| `cortex` | \u2212" "0.380 | 0.048 | 0.0001 | 16 / 206 |",
     -0.380, 0.048, 0.0001, 4, 16, 206),
]:
    CLAIMS.append(Claim(
        id=f"raglite-all-paired-{_arm}-delta", doc=RUNBOOK_RL, needle=_needle,
        artifacts=(RL_ALL_PAIRS,), value=_arm_metric(_arm, "delta_vs_control"),
        stated=_delta, places=3))
    CLAIMS.append(Claim(
        id=f"raglite-all-paired-{_arm}-ci", doc=RUNBOOK_RL, needle=_needle,
        artifacts=(RL_ALL_PAIRS,), value=_arm_metric(_arm, "ci95_halfwidth"),
        stated=_ci, places=3))
    CLAIMS.append(Claim(
        id=f"raglite-all-paired-{_arm}-p", doc=RUNBOOK_RL, needle=_needle,
        artifacts=(RL_ALL_PAIRS,), value=_arm_metric(_arm, "perm_p"),
        stated=_p, places=_p_places))
    CLAIMS.append(Claim(
        id=f"raglite-all-paired-{_arm}-wins", doc=RUNBOOK_RL, needle=_needle,
        artifacts=(RL_ALL_PAIRS,), value=_arm_metric(_arm, "wins"),
        stated=_w, places=0))
    CLAIMS.append(Claim(
        id=f"raglite-all-paired-{_arm}-losses", doc=RUNBOOK_RL, needle=_needle,
        artifacts=(RL_ALL_PAIRS,), value=_arm_metric(_arm, "losses"),
        stated=_l, places=0))

# The headline of the whole exercise: the fact spine at ~97 tokens against
# one-turn RAG at ~206, paired arm-vs-arm rather than each against the rag
# control. Stated in the runbook, evals/README.md and the CHANGELOG.
def _pair_cr(key):
    return lambda d: d["pairs"]["cortex-rag1"][key]


for _doc, _needle in (
    (RUNBOOK_RL, "**`cortex` \u2212 `rag1` = \u2212"
                 "0.006 \u00b1 0.049, p 0.87 (77 W / 80 L / 343 ties).**"),
    (EVALS, "**cortex \u2212 rag1 = \u2212" "0.006 \u00b1 0.049, p 0.87**"),
    (CHANGELOG, "**\u2212" "0.006 \u00b1 0.049, p 0.87**"),
):
    CLAIMS.append(Claim(
        id=f"raglite-cortex-vs-rag1-delta-{_doc[-12:]}", doc=_doc,
        needle=_needle, artifacts=(RL_ALL_PAIRS,), value=_pair_cr("delta"),
        stated=-0.006, places=3))
    CLAIMS.append(Claim(
        id=f"raglite-cortex-vs-rag1-ci-{_doc[-12:]}", doc=_doc,
        needle=_needle, artifacts=(RL_ALL_PAIRS,),
        value=_pair_cr("ci95_halfwidth"), stated=0.049, places=3))
    CLAIMS.append(Claim(
        id=f"raglite-cortex-vs-rag1-p-{_doc[-12:]}", doc=_doc,
        needle=_needle, artifacts=(RL_ALL_PAIRS,), value=_pair_cr("perm_p"),
        stated=0.87, places=2))

# The overshoot the runbook and README correct the plan with: the budget arm
# served 2.2x its name and was rag1 on 74 of 78 rows. Counted off the rows,
# because that is the only place it is recorded per question.
RL_V38_ROWS = RESULTS + "longmemeval-ku-oracle-qwen-27b-raglite-v38.jsonl"
RL_ALL_ROWS = (RESULTS +
               "longmemeval-all-oracle-qwen-27b-raglite-all-fresh.jsonl")
RL_SMOKE_ROWS = RESULTS + "beam-100K-qwen-27b-raglite-smoke.jsonl"


def _over(arm: str, budget: int):
    return lambda rows: sum(1 for r in rows
                            if r[f"{arm}_context_tokens"] > budget)


def _same_context(a: str, b: str):
    return lambda rows: sum(1 for r in rows
                            if r["contexts"][a] == r["contexts"][b])


_OVERSHOOT_NEEDLE = ("100-token budget, 36 of 78 rows exceeded it (mean "
                     "388.5 tokens on those\n  rows); at 400, 98 of 500 did")
for _cid, _art, _val, _stated in [
    ("raglite-overshoot-v38-b100", RL_V38_ROWS, _over("ragb100", 100), 36),
    ("raglite-overshoot-all-b400", RL_ALL_ROWS, _over("ragb400", 400), 98),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=RUNBOOK_RL, needle=_OVERSHOOT_NEEDLE, artifacts=(_art,),
        value=_val, stated=_stated, places=0))
CLAIMS.append(Claim(
    id="raglite-overshoot-v38-b400", doc=RUNBOOK_RL,
    needle="| `ragb400` | 0.500 | 309.0 | 17 of 78 rows over budget |",
    artifacts=(RL_V38_ROWS,), value=_over("ragb400", 400), stated=17,
    places=0))
CLAIMS.append(Claim(
    id="raglite-overshoot-smoke-b600", doc=RUNBOOK_RL,
    needle="| `ragb600` | 0.2600 | 584 | 12 of 40 rows over budget |",
    artifacts=(RL_SMOKE_ROWS,), value=_over("ragb600", 600), stated=12,
    places=0))
for _cid, _doc, _needle in [
    ("raglite-b100-is-rag1-runbook", RUNBOOK_RL,
     "byte-identical to `rag1` on 74\nof the 78 rows"),
    ("raglite-b100-is-rag1-evals", EVALS,
     "byte-identical context to `rag1` on 74 of them"),
    ("raglite-b100-is-rag1-changelog", CHANGELOG,
     "context to `rag1` on 74 of 78 rows"),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(RL_V38_ROWS,),
        value=_same_context("ragb100", "rag1"), stated=74, places=0))

# The split-recovery figure both the README and the runbook quote for why
# rag_lite_rebuild.py re-ingests instead of slicing the persisted block.
CEILING_V38_ROWS = RESULTS + "longmemeval-ku-oracle-qwen-27b-ceiling-v38.jsonl"
for _cid, _doc, _needle in [
    ("raglite-split-recovery-evals", EVALS,
     "back into turns recovers it for only 6 of the 78 `ceiling-v38` rows"),
    ("raglite-split-recovery-runbook", RUNBOOK_RL,
     "contain blank lines, so only **6 of the 78** rows split into the 6 turns"),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(CEILING_V38_ROWS,),
        value=lambda rows: sum(
            1 for r in rows if len(r["contexts"]["rag"].split("\n\n")) == 6),
        stated=6, places=0))


# The same three runs restated in the CHANGELOG and evals/README.md. A
# needle in the runbook does not guard a second copy of the number on
# another page, and the retire-at-the-old-site rule exists because exactly
# that went wrong once already.
_CL_V38 = [
    ("rag", "rag 0.859 @ 1184.1 tokens", 0.859, 1184.1),
    ("hybrid", "hybrid 0.846 @ 731.3", 0.846, 731.3),
    ("cascade", "cascade 0.846 @ 389.4", 0.846, 389.4),
    ("cortex", "cortex 0.667 @ 96.7", 0.667, 96.7),
    ("rag2", "rag2 0.551 @ 429.7", 0.551, 429.7),
    ("ragb400", "ragb400 0.500 @ 309.0", 0.500, 309.0),
    ("ragb100", "ragb100 0.333 @ 219.2", 0.333, 219.2),
    ("rag1", "rag1 0.321 @ 217.1", 0.321, 217.1),
]
_CL_ALL = [
    ("hybrid", "hybrid 0.730 @ 1229.3 tokens", 0.730, 1229.3),
    ("cascade", "cascade 0.692 @", 0.692, None),
    ("rag", "rag 0.690 @ 1124.2", 0.690, 1124.2),
    ("ragb400", "ragb400 0.460 @ 312.3", 0.460, 312.3),
    ("rag2", "rag2 0.458 @ 432.5", 0.458, 432.5),
    ("rag1", "rag1 0.316 @ 206.3", 0.316, 206.3),
    ("cortex", "cortex 0.310 @ 96.5", 0.310, 96.5),
]
for _slug, _art, _rows in (("v38", RL_V38_SUM, _CL_V38),
                           ("all", RL_ALL_SUM, _CL_ALL)):
    for _arm, _needle, _acc, _tok in _rows:
        CLAIMS.append(Claim(
            id=f"raglite-cl-{_slug}-{_arm}-accuracy", doc=CHANGELOG,
            needle=_needle, artifacts=(_art,),
            value=_arm_metric(_arm, "accuracy"), stated=_acc, places=3))
        if _tok is not None:
            CLAIMS.append(Claim(
                id=f"raglite-cl-{_slug}-{_arm}-tokens", doc=CHANGELOG,
                needle=_needle, artifacts=(_art,),
                value=_arm_metric(_arm, "context_tokens"), stated=_tok,
                places=1))

for _arm, _needle, _score, _tok in [
    ("hybrid", "hybrid 0.5629 @ 3635 tokens", 0.5629, 3635),
    ("rag", "rag 0.4462 @ 3158", 0.4462, 3158),
    ("rag2", "rag2 0.3396 @ 1188", 0.3396, 1188),
    ("cortex", "cortex 0.2956 @ 468", 0.2956, 468),
    ("rag1", "rag1 0.2750 @", 0.2750, None),
    ("ragb600", "ragb600 0.2600 @ 584", 0.2600, 584),
]:
    CLAIMS.append(Claim(
        id=f"raglite-cl-smoke-{_arm}-score", doc=CHANGELOG, needle=_needle,
        artifacts=(RL_SMOKE_SUM,), value=_arm_metric(_arm, "score"),
        stated=_score, places=4))
    if _tok is not None:
        CLAIMS.append(Claim(
            id=f"raglite-cl-smoke-{_arm}-tokens", doc=CHANGELOG,
            needle=_needle, artifacts=(RL_SMOKE_SUM,),
            value=_arm_metric(_arm, "context_tokens"), stated=_tok, places=0))

# The CHANGELOG's paired line, and evals/README.md's copy of the same six
# deltas. Both wrap, so each needle is one whole line of its page.
_CL_PAIRED_A = "over all 500 rows (10k sign-flip permutations, seed 0): hybrid **+0.040**"
_CL_PAIRED_B = "\u00b1 0.031 (p 0.015, 41W/21L), cascade +0.002 \u00b1 0.022, ragb400 \u2212" "0.230 \u00b1"
_CL_PAIRED_C = "0.041, rag2 \u2212" "0.232 \u00b1 0.042, rag1 \u2212" "0.374 \u00b1 0.045, cortex \u2212" "0.380 \u00b1 0.048."
_EV_PAIRED_A = "rows, hybrid is **+0.040 \u00b1 0.031 (p 0.015, 41 W / 21 L)** and cascade"
_EV_PAIRED_B = "(ragb400 \u2212" "0.230 \u00b1 0.041, rag2 \u2212" "0.232 \u00b1 0.042, rag1 \u2212" "0.374 \u00b1 0.045, cortex"
for _doc, _hyb, _casc, _rest in (
    (CHANGELOG, _CL_PAIRED_A, _CL_PAIRED_B, _CL_PAIRED_C),
    (EVALS, _EV_PAIRED_A, _EV_PAIRED_A, _EV_PAIRED_B),
):
    _tag = "cl" if _doc == CHANGELOG else "ev"
    CLAIMS.append(Claim(
        id=f"raglite-{_tag}-paired-hybrid-delta", doc=_doc, needle=_hyb,
        artifacts=(RL_ALL_PAIRS,),
        value=_arm_metric("hybrid", "delta_vs_control"), stated=0.040,
        places=3))
    CLAIMS.append(Claim(
        id=f"raglite-{_tag}-paired-cascade-delta", doc=_doc, needle=_casc,
        artifacts=(RL_ALL_PAIRS,),
        value=_arm_metric("cascade", "delta_vs_control"), stated=0.002,
        places=3))
    for _arm, _delta, _ci in (("ragb400", -0.230, 0.041),
                              ("rag2", -0.232, 0.042),
                              ("rag1", -0.374, 0.045),
                              ("cortex", -0.380, 0.048)):
        CLAIMS.append(Claim(
            id=f"raglite-{_tag}-paired-{_arm}-delta", doc=_doc, needle=_rest,
            artifacts=(RL_ALL_PAIRS,),
            value=_arm_metric(_arm, "delta_vs_control"), stated=_delta,
            places=3))
        CLAIMS.append(Claim(
            id=f"raglite-{_tag}-paired-{_arm}-ci", doc=_doc, needle=_rest,
            artifacts=(RL_ALL_PAIRS,),
            value=_arm_metric(_arm, "ci95_halfwidth"), stated=_ci, places=3))

# evals/README.md's own arm-mean sentence and its budget-arm paragraph.
_EV_MEANS_A = "\u2212" "0.380 \u00b1 0.048). Arm means and costs on that run: hybrid 0.730 @ 1229.3"
_EV_MEANS_B = "rag2 0.458 @ 432.5, rag1 0.316 @ 206.3, cortex 0.310 @ 96.5."
for _arm, _needle, _acc, _tok in [
    ("hybrid", _EV_MEANS_A, 0.730, 1229.3),
    ("rag2", _EV_MEANS_B, 0.458, 432.5),
    ("rag1", _EV_MEANS_B, 0.316, 206.3),
    ("cortex", _EV_MEANS_B, 0.310, 96.5),
]:
    CLAIMS.append(Claim(
        id=f"raglite-ev-all-{_arm}-accuracy", doc=EVALS, needle=_needle,
        artifacts=(RL_ALL_SUM,), value=_arm_metric(_arm, "accuracy"),
        stated=_acc, places=3))
    CLAIMS.append(Claim(
        id=f"raglite-ev-all-{_arm}-tokens", doc=EVALS, needle=_needle,
        artifacts=(RL_ALL_SUM,), value=_arm_metric(_arm, "context_tokens"),
        stated=_tok, places=1))

_EV_BUDGET = "**219.2** tokens, overshot on 36 of the 78 `raglite-v38` rows, and produced a"
CLAIMS.append(Claim(
    id="raglite-ev-b100-tokens", doc=EVALS, needle=_EV_BUDGET,
    artifacts=(RL_V38_SUM,), value=_arm_metric("ragb100", "context_tokens"),
    stated=219.2, places=1))
CLAIMS.append(Claim(
    id="raglite-ev-b100-overshoot", doc=EVALS, needle=_EV_BUDGET,
    artifacts=(RL_V38_ROWS,), value=_over("ragb100", 100), stated=36,
    places=0))
# evals/README.md's leak-free sentence beside the arm means: the headline
# figures span all 500 rows, and the summary's own leak_check block is
# where the 475-row reads live. Pinned so the two can never drift apart.
_EV_LEAKFREE = "unleaked rows, **rag 0.6947, hybrid 0.7326, cortex 0.3158**."
for _arm, _stated in (("rag", 0.6947), ("hybrid", 0.7326),
                      ("cortex", 0.3158)):
    CLAIMS.append(Claim(
        id=f"raglite-ev-all-{_arm}-leak-free", doc=EVALS,
        needle=_EV_LEAKFREE, artifacts=(RL_ALL_SUM,),
        value=(lambda a: lambda d: d["leak_check"]["arms"][a]["leak_free"])(
            _arm),
        stated=_stated, places=4))
CLAIMS.append(Claim(
    id="raglite-ev-all-leak-free-n", doc=EVALS,
    needle="own `leak_check` block and are not the headline figures: over the 475",
    artifacts=(RL_ALL_SUM,),
    value=lambda d: d["leak_check"]["arms"]["rag"]["n_leak_free"],
    stated=475, places=0))
CLAIMS.append(Claim(
    id="raglite-ev-all-leaked-n", doc=EVALS,
    needle="leak check flags as naming their own gold answer included, so every arm is",
    artifacts=(RL_ALL_SUM,), value=lambda d: d["leak_check"]["n_leaked"],
    stated=25, places=0))

CLAIMS.append(Claim(
    id="raglite-ev-b100-cortex-target", doc=EVALS,
    needle="`ragb100` \u2014 sized to match the cortex arm's 96.7 tokens \u2014 served a mean",
    artifacts=(RL_V38_SUM,), value=_arm_metric("cortex", "context_tokens"),
    stated=96.7, places=1))

_EV_LAND = "Read the arm's measured `context_tokens` and its `budget_overshoot_rows`, never"
_EV_LAND2 = "its name. `ragb400` does land (309.0 served on the 78-question run, 312.3 on"
CLAIMS.append(Claim(
    id="raglite-ev-b400-v38-tokens", doc=EVALS, needle=_EV_LAND2,
    artifacts=(RL_V38_SUM,), value=_arm_metric("ragb400", "context_tokens"),
    stated=309.0, places=1))
CLAIMS.append(Claim(
    id="raglite-ev-b400-all-tokens", doc=EVALS, needle=_EV_LAND2,
    artifacts=(RL_ALL_SUM,), value=_arm_metric("ragb400", "context_tokens"),
    stated=312.3, places=1))
CLAIMS.append(Claim(
    id="raglite-ev-b600-tokens", doc=EVALS,
    needle="budget \u2014 `ragb600` served 584.",
    artifacts=(RL_SMOKE_SUM,), value=_arm_metric("ragb600", "context_tokens"),
    stated=584, places=0))
CLAIMS.append(Claim(
    id="raglite-ev-b100-vs-rag1-accuracy", doc=EVALS,
    needle="byte-identical context to `rag1` on 74 of them (accuracies 0.333 vs 0.321)",
    artifacts=(RL_V38_SUM,), value=_arm_metric("ragb100", "accuracy"),
    stated=0.333, places=3))
CLAIMS.append(Claim(
    id="raglite-ev-rag1-accuracy-v38", doc=EVALS,
    needle="byte-identical context to `rag1` on 74 of them (accuracies 0.333 vs 0.321)",
    artifacts=(RL_V38_SUM,), value=_arm_metric("rag1", "accuracy"),
    stated=0.321, places=3))

# The CHANGELOG's overshoot sentence.
CLAIMS.append(Claim(
    id="raglite-cl-overshoot-v38", doc=CHANGELOG,
    needle="overshot on 36 of 78 rows and `ragb400` on 98 of 500",
    artifacts=(RL_V38_ROWS,), value=_over("ragb100", 100), stated=36,
    places=0))
CLAIMS.append(Claim(
    id="raglite-cl-overshoot-all", doc=CHANGELOG,
    needle="overshot on 36 of 78 rows and `ragb400` on 98 of 500",
    artifacts=(RL_ALL_ROWS,), value=_over("ragb400", 400), stated=98,
    places=0))
CLAIMS.append(Claim(
    id="raglite-cl-b100-tokens", doc=CHANGELOG,
    needle="219.2 tokens against its 100-token name and producing a byte-identical",
    artifacts=(RL_V38_SUM,), value=_arm_metric("ragb100", "context_tokens"),
    stated=219.2, places=1))

# ── the assistant-turn extraction gap (2026-09-05) ────────────────────────
# The CHANGELOG and evals/README both open the assistant-facts work with the
# per-type scores that motivate it and the zero-claim row counts that
# diagnose it. Per-type arm accuracies live in the run summary's `types`
# block; the zero-claim counts are recomputed from the run's own rows.

def _type_arm(qtype: str, arm: str):
    return lambda d: d["types"][qtype]["arms"][arm]


def _zero_claims(qtype: str):
    """Rows of one question type whose consolidation extracted NO claims."""
    return lambda rows: float(sum(
        1 for r in rows
        if r.get("question_type") == qtype
        and (r.get("consolidation") or {}).get("claims") == 0))


_ASSIST_CL_CORTEX_SSA = "`cortex` arm scores 0.054 on"
_ASSIST_CL_CORTEX_SSP = "(56 questions) and 0.233 on"
_ASSIST_CL_RAG = "against plain RAG's 0.911 / 0.533 —"
_ASSIST_EV_CORTEX_SSA = (
    "arm scores **0.054** on `single-session-assistant` (56 q) and")
_ASSIST_EV_CORTEX_SSP = (
    "**0.233** on `single-session-preference` (30 q), against `rag`'s")
_ASSIST_EV_RAG = (
    "**0.911** and **0.533**. The row-level cause is not retrieval: **50 of")

for _cid, _doc, _needle, _val, _stated in [
    ("assist-cl-cortex-ssa", CHANGELOG, _ASSIST_CL_CORTEX_SSA,
     _type_arm("single-session-assistant", "cortex"), 0.054),
    ("assist-cl-cortex-ssp", CHANGELOG, _ASSIST_CL_CORTEX_SSP,
     _type_arm("single-session-preference", "cortex"), 0.233),
    ("assist-cl-rag-ssa", CHANGELOG, _ASSIST_CL_RAG,
     _type_arm("single-session-assistant", "rag"), 0.911),
    ("assist-cl-rag-ssp", CHANGELOG, _ASSIST_CL_RAG,
     _type_arm("single-session-preference", "rag"), 0.533),
    ("assist-ev-cortex-ssa", EVALS, _ASSIST_EV_CORTEX_SSA,
     _type_arm("single-session-assistant", "cortex"), 0.054),
    ("assist-ev-cortex-ssp", EVALS, _ASSIST_EV_CORTEX_SSP,
     _type_arm("single-session-preference", "cortex"), 0.233),
    ("assist-ev-rag-ssa", EVALS, _ASSIST_EV_RAG,
     _type_arm("single-session-assistant", "rag"), 0.911),
    ("assist-ev-rag-ssp", EVALS, _ASSIST_EV_RAG,
     _type_arm("single-session-preference", "rag"), 0.533),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(RL_ALL_SUM,),
        value=_val, stated=_stated, places=3))

CLAIMS.append(Claim(
    id="assist-cl-zero-claims-ssa", doc=CHANGELOG,
    needle="and 50 of those 56 sessions consolidated with **zero claims**",
    artifacts=(RL_ALL_ROWS,),
    value=_zero_claims("single-session-assistant"), stated=50, places=0))
CLAIMS.append(Claim(
    id="assist-ev-zero-claims-ssa", doc=EVALS, needle=_ASSIST_EV_RAG,
    artifacts=(RL_ALL_ROWS,),
    value=_zero_claims("single-session-assistant"), stated=50, places=0))
CLAIMS.append(Claim(
    id="assist-ev-zero-claims-ssp", doc=EVALS,
    needle=("the 56** SSA sessions and **12 of the 30** SSP sessions "
            "consolidated with"),
    artifacts=(RL_ALL_ROWS,),
    value=_zero_claims("single-session-preference"), stated=12, places=0))
# ── the assistant-turn measurement (2026-09-05) ───────────────────────────
# Three judged runs on the LongMemEval oracle slice SSA(56) + SSP(30) +
# KU(78) = 164 questions, extractor qwen-27b. `assist-base` re-runs the
# shipped prompt over the SSA rows only and is the determinism check that
# licenses pairing the two variants against the committed 2026-09-04
# six-type run; the paired tests themselves are `compare_arms.py`
# artifacts, one per pairing and one per pairing-and-type.
MEM_MODEL = "docs/guide/memory-model.md"
_AS = RESULTS + "longmemeval-ssa-ssp-ku-oracle-qwen-27b-assist-"
AS_PROV_SUM = _AS + "prov.summary.json"
AS_NAIVE_SUM = _AS + "naive.summary.json"
AS_PROV_ROWS = _AS + "prov.jsonl"
AS_NAIVE_ROWS = _AS + "naive.jsonl"
AS_BASE_ROWS = RESULTS + "longmemeval-ssa-oracle-qwen-27b-assist-base.jsonl"


def _as_cmp(pair: str, scope: str = "") -> str:
    """One compare_arms.py artifact; `scope` empty means the whole slice."""
    tail = f"{scope}-" if scope else ""
    return f"{RESULTS}compare-assist-{pair}-{tail}pairs.json"


def _type_cascade(qtype: str):
    """The cascade arm is derived, so it sits beside `arms`, not inside."""
    return lambda d: d["types"][qtype]["cascade"]


def _as_arm(arm: str, key: str = "accuracy"):
    return lambda d: d["arms"][arm][key]


def _as_base_arm(arm: str):
    """The 09-04 baseline restricted to the 164 slice rows, as the compare
    artifact recorded it — there is no separate baseline summary."""
    return lambda d: d["b"]["arms"][arm]


def _as_pair(arm: str, key: str):
    return lambda d: float(d["paired"]["a_vs_b"][arm][key])


def _median_extract(zero: bool):
    """Median `extract_seconds` over rows that did / did not yield claims."""
    def go(rows):
        vals = sorted(r["consolidation"]["extract_seconds"] for r in rows
                      if (r["consolidation"]["claims"] == 0) is zero)
        mid = len(vals) // 2
        return (vals[mid] if len(vals) % 2
                else (vals[mid - 1] + vals[mid]) / 2)
    return go


_SSA = "single-session-assistant"


def _as_repro(field: str):
    """Rows of the `assist-base` rerun that match the 09-04 run exactly."""
    def go(rerun, base):
        prior = {r["question_id"]: r for r in base
                 if r.get("question_type") == _SSA}
        same = 0
        for r in rerun:
            other = prior.get(r["question_id"])
            if other is None:
                continue
            if field == "claims":
                same += (r["consolidation"]["claims"]
                         == other["consolidation"]["claims"])
            else:
                same += r["contexts"][field] == other["contexts"][field]
        return float(same)
    return go


def _as_flips(arm: str):
    def go(rerun, base):
        prior = {r["question_id"]: r for r in base
                 if r.get("question_type") == _SSA}
        return float(sum(
            1 for r in rerun
            if r["question_id"] in prior
            and r[f"{arm}_correct"] != prior[r["question_id"]][f"{arm}_correct"]
        ))
    return go


# ── evals/README.md: the per-type table (base | prov | naive) ────────────
# Each row pins all three columns; the base column is the 2026-09-04
# six-type summary's own `types` block, which is per type and so identical
# whether the type was run inside 500 questions or inside this slice.
for _qtype, _arm, _row, _base, _prov, _naive in [
    (_SSA, "cortex",
     "| single-session-assistant (56) | cortex | 0.054 | **0.518** | 0.500 |",
     0.054, 0.518, 0.500),
    (_SSA, "hybrid",
     "| single-session-assistant (56) | hybrid | 0.911 | **0.964** | 0.929 |",
     0.911, 0.964, 0.929),
    (_SSA, "cascade",
     "| single-session-assistant (56) | cascade | 0.893 | **0.929** | 0.911 |",
     0.893, 0.929, 0.911),
    (_SSA, "rag",
     "| single-session-assistant (56) | rag (control) | 0.911 | 0.911 "
     "| 0.911 |", 0.911, 0.911, 0.911),
    ("single-session-preference", "cortex",
     "| single-session-preference (30) | cortex | 0.233 | 0.100 | 0.167 |",
     0.233, 0.100, 0.167),
    ("single-session-preference", "hybrid",
     "| single-session-preference (30) | hybrid | 0.500 | 0.533 | 0.500 |",
     0.500, 0.533, 0.500),
    ("single-session-preference", "cascade",
     "| single-session-preference (30) | cascade | 0.467 | 0.367 | 0.467 |",
     0.467, 0.367, 0.467),
    ("single-session-preference", "rag",
     "| single-session-preference (30) | rag (control) | 0.533 | 0.533 "
     "| 0.533 |", 0.533, 0.533, 0.533),
    ("knowledge-update", "cortex",
     "| knowledge-update (78) | cortex | 0.667 | **0.744** | 0.705 |",
     0.667, 0.744, 0.705),
    ("knowledge-update", "hybrid",
     "| knowledge-update (78) | hybrid | 0.897 | **0.923** | 0.885 |",
     0.897, 0.923, 0.885),
    ("knowledge-update", "cascade",
     "| knowledge-update (78) | cascade | 0.846 | 0.872 | 0.872 |",
     0.846, 0.872, 0.872),
    ("knowledge-update", "rag",
     "| knowledge-update (78) | rag (control) | 0.859 | 0.859 | 0.859 |",
     0.859, 0.859, 0.859),
]:
    _acc = (_type_cascade(_qtype) if _arm == "cascade"
            else _type_arm(_qtype, _arm))
    _short = {"single-session-assistant": "ssa",
              "single-session-preference": "ssp",
              "knowledge-update": "ku"}[_qtype]
    for _tag, _art, _stated in (("base", RL_ALL_SUM, _base),
                                ("prov", AS_PROV_SUM, _prov),
                                ("naive", AS_NAIVE_SUM, _naive)):
        CLAIMS.append(Claim(
            id=f"assist-type-{_short}-{_arm}-{_tag}", doc=EVALS, needle=_row,
            artifacts=(_art,), value=_acc, stated=_stated, places=3))

# ── evals/README.md: the whole-slice table, accuracy + context tokens ────
for _arm, _row, _base, _prov, _naive, _ptok, _ntok in [
    ("cortex", "| cortex | 0.378 | **0.549** | 0.537 | 216 | 183 |",
     0.378, 0.549, 0.537, 216, 183),
    ("hybrid", "| hybrid | 0.829 | **0.866** | 0.829 | 1297 | 1263 |",
     0.829, 0.866, 0.829, 1297, 1263),
    ("cascade", "| cascade | 0.793 | 0.799 | 0.811 | 581 | 599 |",
     0.793, 0.799, 0.811, 581, 599),
    ("rag", "| rag (control) | 0.817 | 0.817 | 0.817 | 1072 | 1072 |",
     0.817, 0.817, 0.817, 1072, 1072),
]:
    CLAIMS.append(Claim(
        id=f"assist-slice-{_arm}-base", doc=EVALS, needle=_row,
        artifacts=(_as_cmp("prov-vs-base"),), value=_as_base_arm(_arm),
        stated=_base, places=3))
    for _tag, _art, _stated, _tok in (
            ("prov", AS_PROV_SUM, _prov, _ptok),
            ("naive", AS_NAIVE_SUM, _naive, _ntok)):
        CLAIMS.append(Claim(
            id=f"assist-slice-{_arm}-{_tag}", doc=EVALS, needle=_row,
            artifacts=(_art,), value=_as_arm(_arm), stated=_stated, places=3))
        CLAIMS.append(Claim(
            id=f"assist-slice-tokens-{_arm}-{_tag}", doc=EVALS, needle=_row,
            artifacts=(_art,), value=_as_arm(_arm, "context_tokens"),
            stated=_tok, places=0))

# ── evals/README.md: the zero-claim table (the extraction-side diagnosis) ─
for _qtype, _row, _base, _prov, _naive in [
    (_SSA, "| single-session-assistant (56) | 50 | 20 | 23 |", 50, 20, 23),
    ("single-session-preference",
     "| single-session-preference (30) | 12 | 4 | 11 |", 12, 4, 11),
    ("knowledge-update", "| knowledge-update (78) | 1 | 0 | 1 |", 1, 0, 1),
]:
    _short = {"single-session-assistant": "ssa",
              "single-session-preference": "ssp",
              "knowledge-update": "ku"}[_qtype]
    for _tag, _art, _stated in (("base", RL_ALL_ROWS, _base),
                                ("prov", AS_PROV_ROWS, _prov),
                                ("naive", AS_NAIVE_ROWS, _naive)):
        CLAIMS.append(Claim(
            id=f"assist-zero-{_short}-{_tag}", doc=EVALS, needle=_row,
            artifacts=(_art,), value=_zero_claims(_qtype), stated=_stated,
            places=0))

# ── evals/README.md: "returns nothing, fast" inside the committed rerun ──
CLAIMS.append(Claim(
    id="assist-extract-seconds-zero", doc=EVALS,
    needle="zero-claim rows have a **median `extract_seconds` of 2.05**",
    artifacts=(AS_BASE_ROWS,), value=_median_extract(True), stated=2.05,
    places=2))
CLAIMS.append(Claim(
    id="assist-extract-seconds-nonzero", doc=EVALS,
    needle="**7.75** on the six rows that did produce claims",
    artifacts=(AS_BASE_ROWS,), value=_median_extract(False), stated=7.75,
    places=2))
CLAIMS.append(Claim(
    id="assist-extract-nonzero-n", doc=EVALS,
    needle="**7.75** on the six rows that did produce claims",
    artifacts=(AS_BASE_ROWS,),
    value=lambda rows: float(sum(1 for r in rows
                                 if r["consolidation"]["claims"] > 0)),
    stated=6, places=0))

# ── the determinism check, in both docs that lean on it ──────────────────
_DET_EV_CLAIMS = "09-04 rows exactly — **56 of 56 identical claim counts, 56 of 56"
_DET_EV_CTX = ("byte-identical `cortex`, `rag` and `hybrid` contexts, and 0 "
               "verdict flips")
_DET_CL = "counts, 56/56 byte-identical contexts, 0 verdict flips), which is"
for _cid, _doc, _needle, _val, _stated in [
    ("assist-repro-claims-ev", EVALS, _DET_EV_CLAIMS,
     _as_repro("claims"), 56),
    ("assist-repro-cortex-ev", EVALS, _DET_EV_CTX, _as_repro("cortex"), 56),
    ("assist-repro-rag-ev", EVALS, _DET_EV_CTX, _as_repro("rag"), 56),
    ("assist-repro-hybrid-ev", EVALS, _DET_EV_CTX, _as_repro("hybrid"), 56),
    ("assist-repro-flips-cortex-ev", EVALS, _DET_EV_CTX,
     _as_flips("cortex"), 0),
    ("assist-repro-flips-rag-ev", EVALS, _DET_EV_CTX, _as_flips("rag"), 0),
    ("assist-repro-flips-hybrid-ev", EVALS, _DET_EV_CTX,
     _as_flips("hybrid"), 0),
    ("assist-repro-claims-cl", CHANGELOG,
     "arm reproduced the 2026-09-04 rows exactly (56/56 identical claim",
     _as_repro("claims"), 56),
    ("assist-repro-cortex-cl", CHANGELOG, _DET_CL, _as_repro("cortex"), 56),
    ("assist-repro-flips-cortex-cl", CHANGELOG, _DET_CL,
     _as_flips("cortex"), 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle,
        artifacts=(AS_BASE_ROWS, RL_ALL_ROWS), value=_val, stated=_stated,
        places=0))

# ── evals/README.md: the three paired tables ─────────────────────────────
# (pair, scope, arm, row, delta, p, wins, losses). `p: 0.0` in the artifact
# is published as "< 0.0001" — 10,000 draws, none reaching the delta.
_AS_PAIRED = [
    # assist-prov vs assist-base
    ("prov-vs-base", "", "cortex",
     "| all 164 | cortex | **+0.171** | < 0.0001 | 36 / 8 |",
     0.171, 0.0, 36, 8),
    ("prov-vs-base", "", "hybrid",
     "| all 164 | hybrid | +0.037 | 0.14 | 9 / 3 |", 0.037, 0.14, 9, 3),
    ("prov-vs-base", "", "cascade",
     "| all 164 | cascade | +0.006 | 1.00 | 8 / 7 |", 0.006, 1.00, 8, 7),
    ("prov-vs-base", "", "rag",
     "| all 164 | rag (control) | 0.000 | 1.00 | 0 / 0 |", 0.0, 1.00, 0, 0),
    ("prov-vs-base", _SSA, "cortex",
     "| single-session-assistant (56) | cortex | **+0.464** | < 0.0001 "
     "| 26 / 0 |", 0.464, 0.0, 26, 0),
    ("prov-vs-base", _SSA, "hybrid",
     "| single-session-assistant (56) | hybrid | +0.054 | 0.24 | 3 / 0 |",
     0.054, 0.24, 3, 0),
    ("prov-vs-base", _SSA, "cascade",
     "| single-session-assistant (56) | cascade | +0.036 | 0.51 | 2 / 0 |",
     0.036, 0.51, 2, 0),
    ("prov-vs-base", "knowledge-update", "cortex",
     "| knowledge-update (78) | cortex | +0.077 | 0.18 | 10 / 4 |",
     0.077, 0.18, 10, 4),
    ("prov-vs-base", "knowledge-update", "hybrid",
     "| knowledge-update (78) | hybrid | +0.026 | 0.69 | 4 / 2 |",
     0.026, 0.69, 4, 2),
    ("prov-vs-base", "knowledge-update", "cascade",
     "| knowledge-update (78) | cascade | +0.026 | 0.72 | 5 / 3 |",
     0.026, 0.72, 5, 3),
    ("prov-vs-base", "single-session-preference", "cortex",
     "| single-session-preference (30) | cortex | \u22120.133 | 0.12 "
     "| 0 / 4 |", -0.133, 0.12, 0, 4),
    ("prov-vs-base", "single-session-preference", "hybrid",
     "| single-session-preference (30) | hybrid | +0.033 | 1.00 | 2 / 1 |",
     0.033, 1.00, 2, 1),
    ("prov-vs-base", "single-session-preference", "cascade",
     "| single-session-preference (30) | cascade | \u22120.100 | 0.37 "
     "| 1 / 4 |", -0.100, 0.37, 1, 4),
    # assist-naive vs assist-base
    ("naive-vs-base", "", "cortex",
     "| all 164 | cortex | **+0.159** | 0.0002 | 35 / 9 |",
     0.159, 0.0002, 35, 9),
    ("naive-vs-base", "", "hybrid",
     "| all 164 | hybrid | 0.000 | 1.00 | 5 / 5 |", 0.0, 1.00, 5, 5),
    ("naive-vs-base", "", "cascade",
     "| all 164 | cascade | +0.018 | 0.60 | 9 / 6 |", 0.018, 0.60, 9, 6),
    ("naive-vs-base", "", "rag",
     "| all 164 | rag (control) | 0.000 | 1.00 | 0 / 0 |", 0.0, 1.00, 0, 0),
    ("naive-vs-base", _SSA, "cortex",
     "| single-session-assistant (56) | cortex | **+0.446** | < 0.0001 "
     "| 25 / 0 |", 0.446, 0.0, 25, 0),
    ("naive-vs-base", _SSA, "hybrid",
     "| single-session-assistant (56) | hybrid | +0.018 | 1.00 | 1 / 0 |",
     0.018, 1.00, 1, 0),
    ("naive-vs-base", _SSA, "cascade",
     "| single-session-assistant (56) | cascade | +0.018 | 1.00 | 1 / 0 |",
     0.018, 1.00, 1, 0),
    ("naive-vs-base", "knowledge-update", "cortex",
     "| knowledge-update (78) | cortex | +0.038 | 0.62 | 9 / 6 |",
     0.038, 0.62, 9, 6),
    ("naive-vs-base", "knowledge-update", "hybrid",
     "| knowledge-update (78) | hybrid | \u22120.013 | 1.00 | 2 / 3 |",
     -0.013, 1.00, 2, 3),
    ("naive-vs-base", "knowledge-update", "cascade",
     "| knowledge-update (78) | cascade | +0.026 | 0.72 | 5 / 3 |",
     0.026, 0.72, 5, 3),
    ("naive-vs-base", "single-session-preference", "cortex",
     "| single-session-preference (30) | cortex | \u22120.067 | 0.61 "
     "| 1 / 3 |", -0.067, 0.61, 1, 3),
    ("naive-vs-base", "single-session-preference", "hybrid",
     "| single-session-preference (30) | hybrid | 0.000 | 1.00 | 2 / 2 |",
     0.0, 1.00, 2, 2),
    ("naive-vs-base", "single-session-preference", "cascade",
     "| single-session-preference (30) | cascade | 0.000 | 1.00 | 3 / 3 |",
     0.0, 1.00, 3, 3),
    # assist-prov vs assist-naive — the guard's own cost
    ("prov-vs-naive", "", "cortex",
     "| all 164 | cortex | +0.012 | 0.82 | 11 / 9 |", 0.012, 0.82, 11, 9),
    ("prov-vs-naive", "", "hybrid",
     "| all 164 | hybrid | +0.037 | 0.21 | 11 / 5 |", 0.037, 0.21, 11, 5),
    ("prov-vs-naive", "", "cascade",
     "| all 164 | cascade | \u22120.012 | 0.77 | 5 / 7 |",
     -0.012, 0.77, 5, 7),
    ("prov-vs-naive", "", "rag",
     "| all 164 | rag (control) | 0.000 | 1.00 | 0 / 0 |", 0.0, 1.00, 0, 0),
    ("prov-vs-naive", _SSA, "cortex",
     "| single-session-assistant (56) | cortex | +0.018 | 1.00 | 4 / 3 |",
     0.018, 1.00, 4, 3),
    ("prov-vs-naive", _SSA, "hybrid",
     "| single-session-assistant (56) | hybrid | +0.036 | 0.51 | 2 / 0 |",
     0.036, 0.51, 2, 0),
    ("prov-vs-naive", _SSA, "cascade",
     "| single-session-assistant (56) | cascade | +0.018 | 1.00 | 1 / 0 |",
     0.018, 1.00, 1, 0),
    ("prov-vs-naive", "knowledge-update", "cortex",
     "| knowledge-update (78) | cortex | +0.038 | 0.55 | 7 / 4 |",
     0.038, 0.55, 7, 4),
    ("prov-vs-naive", "knowledge-update", "hybrid",
     "| knowledge-update (78) | hybrid | +0.038 | 0.45 | 5 / 2 |",
     0.038, 0.45, 5, 2),
    ("prov-vs-naive", "knowledge-update", "cascade",
     "| knowledge-update (78) | cascade | 0.000 | 1.00 | 4 / 4 |",
     0.0, 1.00, 4, 4),
    ("prov-vs-naive", "single-session-preference", "cortex",
     "| single-session-preference (30) | cortex | \u22120.067 | 0.51 "
     "| 0 / 2 |", -0.067, 0.51, 0, 2),
    ("prov-vs-naive", "single-session-preference", "hybrid",
     "| single-session-preference (30) | hybrid | +0.033 | 1.00 | 4 / 3 |",
     0.033, 1.00, 4, 3),
    ("prov-vs-naive", "single-session-preference", "cascade",
     "| single-session-preference (30) | cascade | \u22120.100 | 0.24 "
     "| 0 / 3 |", -0.100, 0.24, 0, 3),
]
for _pair, _scope, _arm, _row, _d, _pv, _w, _l in _AS_PAIRED:
    _art = _as_cmp(_pair, _scope)
    _tag = f"{_pair}-{_scope or 'slice'}-{_arm}"
    CLAIMS.append(Claim(
        id=f"assist-paired-{_tag}-delta", doc=EVALS, needle=_row,
        artifacts=(_art,), value=_as_pair(_arm, "delta"), stated=_d,
        places=3))
    CLAIMS.append(Claim(
        id=f"assist-paired-{_tag}-p", doc=EVALS, needle=_row,
        artifacts=(_art,), value=_as_pair(_arm, "p"), stated=_pv,
        places=4 if _pv < 0.001 else 2))
    CLAIMS.append(Claim(
        id=f"assist-paired-{_tag}-wins", doc=EVALS, needle=_row,
        artifacts=(_art,), value=_as_pair(_arm, "wins"), stated=_w, places=0))
    CLAIMS.append(Claim(
        id=f"assist-paired-{_tag}-losses", doc=EVALS, needle=_row,
        artifacts=(_art,), value=_as_pair(_arm, "losses"), stated=_l,
        places=0))

# ── the CHANGELOG "Measured" paragraph and the memory-model pointer ──────
_CL_RECOVER = "arm on `single-session-assistant` goes from **0.054** to **0.518** with"
_CL_NAIVE = "the provenance prompt at `contender` and **0.500** with the naive prompt"
_CL_PAIRED = "at `supersede` — paired **+0.464** and **+0.446**, both p < 0.0001, 26"
_CL_WINS = "and 25 questions won against **zero** lost."
_CL_KU = "0.744 provenance, → 0.705 naive; hybrid 0.897 → 0.923, → 0.885), so the"
_CL_KU_BASE = "carried as the pollution check, is flat-to-up under both (cortex 0.667 →"
_CL_HEAD = "hybrid +0.037, 11 W / 5 L, p = 0.21). `single-session-preference` is the"
_CL_SSP = "one type both variants hurt slightly (cortex 0.233 → 0.100 provenance,"
_CL_SSP_NAIVE = "→ 0.167 naive; n = 30). The `rag` control moved by 0.0000 with 0 wins"

for _cid, _doc, _needle, _art, _val, _stated, _places in [
    ("assist-cl-recover-base", CHANGELOG, _CL_RECOVER, RL_ALL_SUM,
     _type_arm(_SSA, "cortex"), 0.054, 3),
    ("assist-cl-recover-prov", CHANGELOG, _CL_RECOVER, AS_PROV_SUM,
     _type_arm(_SSA, "cortex"), 0.518, 3),
    ("assist-cl-recover-naive", CHANGELOG, _CL_NAIVE, AS_NAIVE_SUM,
     _type_arm(_SSA, "cortex"), 0.500, 3),
    ("assist-cl-paired-prov-delta", CHANGELOG, _CL_PAIRED,
     _as_cmp("prov-vs-base", _SSA), _as_pair("cortex", "delta"), 0.464, 3),
    ("assist-cl-paired-prov-p", CHANGELOG, _CL_PAIRED,
     _as_cmp("prov-vs-base", _SSA), _as_pair("cortex", "p"), 0.0, 4),
    ("assist-cl-paired-prov-wins", CHANGELOG, _CL_PAIRED,
     _as_cmp("prov-vs-base", _SSA), _as_pair("cortex", "wins"), 26, 0),
    ("assist-cl-paired-naive-delta", CHANGELOG, _CL_PAIRED,
     _as_cmp("naive-vs-base", _SSA), _as_pair("cortex", "delta"), 0.446, 3),
    ("assist-cl-paired-naive-p", CHANGELOG, _CL_PAIRED,
     _as_cmp("naive-vs-base", _SSA), _as_pair("cortex", "p"), 0.0, 4),
    ("assist-cl-paired-naive-wins", CHANGELOG, _CL_WINS,
     _as_cmp("naive-vs-base", _SSA), _as_pair("cortex", "wins"), 25, 0),
    ("assist-cl-paired-prov-losses", CHANGELOG, _CL_WINS,
     _as_cmp("prov-vs-base", _SSA), _as_pair("cortex", "losses"), 0, 0),
    ("assist-cl-paired-naive-losses", CHANGELOG, _CL_WINS,
     _as_cmp("naive-vs-base", _SSA), _as_pair("cortex", "losses"), 0, 0),
    ("assist-cl-ku-base-cortex", CHANGELOG, _CL_KU_BASE, RL_ALL_SUM,
     _type_arm("knowledge-update", "cortex"), 0.667, 3),
    ("assist-cl-ku-base-hybrid", CHANGELOG, _CL_KU, RL_ALL_SUM,
     _type_arm("knowledge-update", "hybrid"), 0.897, 3),
    ("assist-cl-ku-prov-cortex", CHANGELOG, _CL_KU, AS_PROV_SUM,
     _type_arm("knowledge-update", "cortex"), 0.744, 3),
    ("assist-cl-ku-prov-hybrid", CHANGELOG, _CL_KU, AS_PROV_SUM,
     _type_arm("knowledge-update", "hybrid"), 0.923, 3),
    ("assist-cl-ku-naive-cortex", CHANGELOG, _CL_KU, AS_NAIVE_SUM,
     _type_arm("knowledge-update", "cortex"), 0.705, 3),
    ("assist-cl-ku-naive-hybrid", CHANGELOG, _CL_KU, AS_NAIVE_SUM,
     _type_arm("knowledge-update", "hybrid"), 0.885, 3),
    ("assist-cl-head-hybrid-delta", CHANGELOG, _CL_HEAD,
     _as_cmp("prov-vs-naive"), _as_pair("hybrid", "delta"), 0.037, 3),
    ("assist-cl-head-hybrid-wins", CHANGELOG, _CL_HEAD,
     _as_cmp("prov-vs-naive"), _as_pair("hybrid", "wins"), 11, 0),
    ("assist-cl-head-hybrid-losses", CHANGELOG, _CL_HEAD,
     _as_cmp("prov-vs-naive"), _as_pair("hybrid", "losses"), 5, 0),
    ("assist-cl-head-hybrid-p", CHANGELOG, _CL_HEAD,
     _as_cmp("prov-vs-naive"), _as_pair("hybrid", "p"), 0.21, 2),
    ("assist-cl-ssp-base", CHANGELOG, _CL_SSP, RL_ALL_SUM,
     _type_arm("single-session-preference", "cortex"), 0.233, 3),
    ("assist-cl-ssp-prov", CHANGELOG, _CL_SSP, AS_PROV_SUM,
     _type_arm("single-session-preference", "cortex"), 0.100, 3),
    ("assist-cl-ssp-naive", CHANGELOG, _CL_SSP_NAIVE, AS_NAIVE_SUM,
     _type_arm("single-session-preference", "cortex"), 0.167, 3),
    ("assist-cl-rag-control", CHANGELOG, _CL_SSP_NAIVE,
     _as_cmp("prov-vs-base"), _as_pair("rag", "delta"), 0.0, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))


# ── the leave-one-out read after the prompt-contamination finding ────────
# Merge review, 2026-09-05: the prompt variants' worked example named
# `Miss Bee Providore`, the gold of `c4f10528` — an SSA question inside
# the measured slice. Both docs now publish the same numbers with that one
# question dropped, recomputed here from the artifacts' own qid lists and
# rows rather than restated, so the qualification is as backed as the
# claim it qualifies.
_LOO_Q = "c4f10528"


def _loo_delta(arm: str):
    """Paired delta over n-1, with `c4f10528` removed from both qid lists."""
    def go(d):
        won = set(d["paired"]["a_vs_b"][arm]["win_qids"]) - {_LOO_Q}
        lost = set(d["paired"]["a_vs_b"][arm]["loss_qids"]) - {_LOO_Q}
        return (len(won) - len(lost)) / (int(d["n"]) - 1)
    return go


def _ssa_acc(arm: str, *, drop_leaked: bool):
    def go(rows):
        ssa = [r for r in rows if r["question_type"] == _SSA
               and not (drop_leaked and r["question_id"] == _LOO_Q)]
        return sum(1 for r in ssa if r[f"{arm}_correct"]) / len(ssa)
    return go


for _cid, _needle, _pair, _arm, _full, _loo in [
    ("assist-loo-prov-cortex",
     "| `assist-prov` vs `assist-base` | cortex | +0.4643 | +0.4545 |",
     "prov-vs-base", "cortex", 0.4643, 0.4545),
    ("assist-loo-prov-hybrid",
     "| `assist-prov` vs `assist-base` | hybrid | +0.0536 | +0.0364 |",
     "prov-vs-base", "hybrid", 0.0536, 0.0364),
    ("assist-loo-prov-cascade",
     "| `assist-prov` vs `assist-base` | cascade | +0.0357 | +0.0182 |",
     "prov-vs-base", "cascade", 0.0357, 0.0182),
    ("assist-loo-naive-cortex",
     "| `assist-naive` vs `assist-base` | cortex | +0.4464 | +0.4364 |",
     "naive-vs-base", "cortex", 0.4464, 0.4364),
    ("assist-loo-naive-hybrid",
     "| `assist-naive` vs `assist-base` | hybrid | +0.0179 | **0.0000** |",
     "naive-vs-base", "hybrid", 0.0179, 0.0),
    ("assist-loo-naive-cascade",
     "| `assist-naive` vs `assist-base` | cascade | +0.0179 | **0.0000** |",
     "naive-vs-base", "cascade", 0.0179, 0.0),
    ("assist-loo-rag",
     "| either vs base | rag (control) | 0.000 | 0.000 |",
     "prov-vs-base", "rag", 0.0, 0.0),
]:
    _art = _as_cmp(_pair, _SSA)
    CLAIMS.append(Claim(
        id=_cid + "-full", doc=EVALS, needle=_needle, artifacts=(_art,),
        value=_as_pair(_arm, "delta"), stated=_full,
        places=(3 if _cid == "assist-loo-rag" else 4)))
    CLAIMS.append(Claim(
        id=_cid + "-loo", doc=EVALS, needle=_needle, artifacts=(_art,),
        value=_loo_delta(_arm), stated=_loo,
        places=(3 if _cid == "assist-loo-rag" else 4)))

for _arm, _needle, _cells in [
    ("cortex",
     "| cortex | 0.0536 → 0.0545 | 0.5179 → 0.5091 | 0.5000 → 0.4909 |",
     ((AS_BASE_ROWS, 0.0536, 0.0545), (AS_PROV_ROWS, 0.5179, 0.5091),
      (AS_NAIVE_ROWS, 0.5000, 0.4909))),
    ("hybrid",
     "| hybrid | 0.9107 → 0.9273 | 0.9643 → 0.9636 | 0.9286 → 0.9273 |",
     ((AS_BASE_ROWS, 0.9107, 0.9273), (AS_PROV_ROWS, 0.9643, 0.9636),
      (AS_NAIVE_ROWS, 0.9286, 0.9273))),
    ("rag",
     "| rag (control) | 0.9107 → 0.9273 | 0.9107 → 0.9273 | 0.9107 → 0.9273 |",
     ((AS_BASE_ROWS, 0.9107, 0.9273), (AS_PROV_ROWS, 0.9107, 0.9273),
      (AS_NAIVE_ROWS, 0.9107, 0.9273))),
]:
    for _tag, (_rows, _full, _loo) in zip(("base", "prov", "naive"), _cells):
        CLAIMS.append(Claim(
            id=f"assist-looacc-{_arm}-{_tag}-full", doc=EVALS,
            needle=_needle, artifacts=(_rows,),
            value=_ssa_acc(_arm, drop_leaked=False), stated=_full, places=4))
        CLAIMS.append(Claim(
            id=f"assist-looacc-{_arm}-{_tag}-loo", doc=EVALS,
            needle=_needle, artifacts=(_rows,),
            value=_ssa_acc(_arm, drop_leaked=True), stated=_loo, places=4))

for _cid, _needle, _pair, _arm, _stated, _places in [
    ("assist-cl-loo-prov", "+0.464 → **+0.455** for `prov`,",
     "prov-vs-base", "cortex", 0.455, 3),
    ("assist-cl-loo-naive", "+0.446 → **+0.436** for `naive`)",
     "naive-vs-base", "cortex", 0.436, 3),
    ("assist-cl-loo-zero", "gains go to **exactly 0.0000**",
     "naive-vs-base", "hybrid", 0.0, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle,
        artifacts=(_as_cmp(_pair, _SSA),), value=_loo_delta(_arm),
        stated=_stated, places=_places))


# ── the CLEAN re-run (2026-09-05): the published assistant-turn numbers ──
# The first measurement's worked example named the gold of `c4f10528`, so
# both variants were re-run over the same 164 questions on the same
# instrument under the tags `assist-prov2` / `assist-naive2`. Those are the
# published numbers; every pin above that still points at the first run
# now backs the "Superseded — first run" section of evals/README.md and
# the matching CHANGELOG bullet, which are kept rather than deleted.
AS_PROV2_SUM = _AS + "prov2.summary.json"
AS_NAIVE2_SUM = _AS + "naive2.summary.json"
AS_PROV2_ROWS = _AS + "prov2.jsonl"
AS_NAIVE2_ROWS = _AS + "naive2.jsonl"

# ── evals/README.md: the per-type table (base | prov2 | naive2) ──────────
for _qtype, _arm, _row, _base, _prov, _naive in [
    (_SSA, "cortex",
     "| single-session-assistant (56) | cortex | 0.054 | **0.536** | 0.500 |",
     0.054, 0.536, 0.500),
    (_SSA, "hybrid",
     "| single-session-assistant (56) | hybrid | 0.911 | **0.982** | 0.946 |",
     0.911, 0.982, 0.946),
    (_SSA, "cascade",
     "| single-session-assistant (56) | cascade | 0.893 | **0.964** | 0.929 |",
     0.893, 0.964, 0.929),
    (_SSA, "rag",
     "| single-session-assistant (56) | rag (control) | 0.911 | 0.911 "
     "| 0.911 |", 0.911, 0.911, 0.911),
    ("single-session-preference", "cortex",
     "| single-session-preference (30) | cortex | 0.233 | 0.133 | 0.133 |",
     0.233, 0.133, 0.133),
    ("single-session-preference", "hybrid",
     "| single-session-preference (30) | hybrid | 0.500 | **0.533** "
     "| 0.433 |", 0.500, 0.533, 0.433),
    ("single-session-preference", "cascade",
     "| single-session-preference (30) | cascade | 0.467 | 0.400 | 0.400 |",
     0.467, 0.400, 0.400),
    ("single-session-preference", "rag",
     "| single-session-preference (30) | rag (control) | 0.533 | 0.533 "
     "| 0.533 |", 0.533, 0.533, 0.533),
    ("knowledge-update", "cortex",
     "| knowledge-update (78) | cortex | 0.667 | **0.731** | 0.718 |",
     0.667, 0.731, 0.718),
    ("knowledge-update", "hybrid",
     "| knowledge-update (78) | hybrid | 0.897 | 0.897 | **0.910** |",
     0.897, 0.897, 0.910),
    ("knowledge-update", "cascade",
     "| knowledge-update (78) | cascade | 0.846 | **0.885** | 0.859 |",
     0.846, 0.885, 0.859),
    ("knowledge-update", "rag",
     "| knowledge-update (78) | rag (control) | 0.859 | 0.859 | 0.859 |",
     0.859, 0.859, 0.859),
]:
    _acc = (_type_cascade(_qtype) if _arm == "cascade"
            else _type_arm(_qtype, _arm))
    _short = {"single-session-assistant": "ssa",
              "single-session-preference": "ssp",
              "knowledge-update": "ku"}[_qtype]
    for _tag, _art, _stated in (("base", RL_ALL_SUM, _base),
                                ("prov2", AS_PROV2_SUM, _prov),
                                ("naive2", AS_NAIVE2_SUM, _naive)):
        CLAIMS.append(Claim(
            id=f"assist2-type-{_short}-{_arm}-{_tag}", doc=EVALS,
            needle=_row, artifacts=(_art,), value=_acc, stated=_stated,
            places=3))

# ── evals/README.md: the whole-slice table, accuracy + context tokens ────
for _arm, _row, _base, _prov, _naive, _ptok, _ntok in [
    ("cortex", "| cortex | 0.378 | **0.555** | 0.537 | 216 | 188 |",
     0.378, 0.555, 0.537, 216, 188),
    ("hybrid", "| hybrid | 0.829 | **0.860** | 0.835 | 1296 | 1268 |",
     0.829, 0.860, 0.835, 1296, 1268),
    ("cascade", "| cascade | 0.793 | **0.823** | 0.799 | 608 | 569 |",
     0.793, 0.823, 0.799, 608, 569),
    ("rag", "| rag (control) | 0.817 | 0.817 | 0.817 | 1072 | 1072 |",
     0.817, 0.817, 0.817, 1072, 1072),
]:
    CLAIMS.append(Claim(
        id=f"assist2-slice-{_arm}-base", doc=EVALS, needle=_row,
        artifacts=(_as_cmp("prov2-vs-base"),), value=_as_base_arm(_arm),
        stated=_base, places=3))
    for _tag, _art, _stated, _tok in (
            ("prov2", AS_PROV2_SUM, _prov, _ptok),
            ("naive2", AS_NAIVE2_SUM, _naive, _ntok)):
        CLAIMS.append(Claim(
            id=f"assist2-slice-{_arm}-{_tag}", doc=EVALS, needle=_row,
            artifacts=(_art,), value=_as_arm(_arm), stated=_stated,
            places=3))
        CLAIMS.append(Claim(
            id=f"assist2-slice-tokens-{_arm}-{_tag}", doc=EVALS, needle=_row,
            artifacts=(_art,), value=_as_arm(_arm, "context_tokens"),
            stated=_tok, places=0))

# ── evals/README.md: the zero-claim table ────────────────────────────────
for _qtype, _row, _base, _prov, _naive in [
    (_SSA, "| single-session-assistant (56) | 50 | 19 | 23 |", 50, 19, 23),
    ("single-session-preference",
     "| single-session-preference (30) | 12 | 3 | 11 |", 12, 3, 11),
    ("knowledge-update", "| knowledge-update (78) | 1 | 0 | 1 |", 1, 0, 1),
]:
    _short = {"single-session-assistant": "ssa",
              "single-session-preference": "ssp",
              "knowledge-update": "ku"}[_qtype]
    for _tag, _art, _stated in (("base", RL_ALL_ROWS, _base),
                                ("prov2", AS_PROV2_ROWS, _prov),
                                ("naive2", AS_NAIVE2_ROWS, _naive)):
        CLAIMS.append(Claim(
            id=f"assist2-zero-{_short}-{_tag}", doc=EVALS, needle=_row,
            artifacts=(_art,), value=_zero_claims(_qtype), stated=_stated,
            places=0))

# ── evals/README.md: the three clean paired tables ───────────────────────
_AS2_PAIRED = [
    # assist-prov2 vs assist-base
    ("prov2-vs-base", "", "cortex",
     "| all 164 | cortex | **+0.177** | 0.0001 | 38 / 9 |",
     0.177, 0.0001, 38, 9),
    ("prov2-vs-base", "", "hybrid",
     "| all 164 | hybrid | +0.030 | 0.23 | 8 / 3 |", 0.030, 0.23, 8, 3),
    ("prov2-vs-base", "", "cascade",
     "| all 164 | cascade | +0.030 | 0.33 | 11 / 6 |", 0.030, 0.33, 11, 6),
    ("prov2-vs-base", "", "rag",
     "| all 164 | rag (control) | 0.000 | 1.00 | 0 / 0 |", 0.0, 1.00, 0, 0),
    ("prov2-vs-base", _SSA, "cortex",
     "| single-session-assistant (56) | cortex | **+0.482** | < 0.0001 "
     "| 27 / 0 |", 0.482, 0.0, 27, 0),
    ("prov2-vs-base", _SSA, "hybrid",
     "| single-session-assistant (56) | hybrid | +0.071 | 0.12 | 4 / 0 |",
     0.071, 0.12, 4, 0),
    ("prov2-vs-base", _SSA, "cascade",
     "| single-session-assistant (56) | cascade | +0.071 | 0.12 | 4 / 0 |",
     0.071, 0.12, 4, 0),
    ("prov2-vs-base", "knowledge-update", "cortex",
     "| knowledge-update (78) | cortex | +0.064 | 0.31 | 10 / 5 |",
     0.064, 0.31, 10, 5),
    ("prov2-vs-base", "knowledge-update", "hybrid",
     "| knowledge-update (78) | hybrid | 0.000 | 1.00 | 2 / 2 |",
     0.0, 1.00, 2, 2),
    ("prov2-vs-base", "knowledge-update", "cascade",
     "| knowledge-update (78) | cascade | +0.038 | 0.45 | 5 / 2 |",
     0.038, 0.45, 5, 2),
    ("prov2-vs-base", "single-session-preference", "cortex",
     "| single-session-preference (30) | cortex | −0.100 | 0.37 "
     "| 1 / 4 |", -0.100, 0.37, 1, 4),
    ("prov2-vs-base", "single-session-preference", "hybrid",
     "| single-session-preference (30) | hybrid | +0.033 | 1.00 | 2 / 1 |",
     0.033, 1.00, 2, 1),
    ("prov2-vs-base", "single-session-preference", "cascade",
     "| single-session-preference (30) | cascade | −0.067 | 0.69 "
     "| 2 / 4 |", -0.067, 0.69, 2, 4),
    # assist-naive2 vs assist-base
    ("naive2-vs-base", "", "cortex",
     "| all 164 | cortex | **+0.159** | < 0.0001 | 33 / 7 |",
     0.159, 0.0, 33, 7),
    ("naive2-vs-base", "", "hybrid",
     "| all 164 | hybrid | +0.006 | 1.00 | 4 / 3 |", 0.006, 1.00, 4, 3),
    ("naive2-vs-base", "", "cascade",
     "| all 164 | cascade | +0.006 | 1.00 | 7 / 6 |", 0.006, 1.00, 7, 6),
    ("naive2-vs-base", "", "rag",
     "| all 164 | rag (control) | 0.000 | 1.00 | 0 / 0 |", 0.0, 1.00, 0, 0),
    ("naive2-vs-base", _SSA, "cortex",
     "| single-session-assistant (56) | cortex | **+0.446** | < 0.0001 "
     "| 25 / 0 |", 0.446, 0.0, 25, 0),
    ("naive2-vs-base", _SSA, "hybrid",
     "| single-session-assistant (56) | hybrid | +0.036 | 0.51 | 2 / 0 |",
     0.036, 0.51, 2, 0),
    ("naive2-vs-base", _SSA, "cascade",
     "| single-session-assistant (56) | cascade | +0.036 | 0.51 | 2 / 0 |",
     0.036, 0.51, 2, 0),
    ("naive2-vs-base", "knowledge-update", "cortex",
     "| knowledge-update (78) | cortex | +0.051 | 0.39 | 8 / 4 |",
     0.051, 0.39, 8, 4),
    ("naive2-vs-base", "knowledge-update", "hybrid",
     "| knowledge-update (78) | hybrid | +0.013 | 1.00 | 2 / 1 |",
     0.013, 1.00, 2, 1),
    ("naive2-vs-base", "knowledge-update", "cascade",
     "| knowledge-update (78) | cascade | +0.013 | 1.00 | 4 / 3 |",
     0.013, 1.00, 4, 3),
    ("naive2-vs-base", "single-session-preference", "cortex",
     "| single-session-preference (30) | cortex | −0.100 | 0.24 "
     "| 0 / 3 |", -0.100, 0.24, 0, 3),
    ("naive2-vs-base", "single-session-preference", "hybrid",
     "| single-session-preference (30) | hybrid | −0.067 | 0.51 "
     "| 0 / 2 |", -0.067, 0.51, 0, 2),
    ("naive2-vs-base", "single-session-preference", "cascade",
     "| single-session-preference (30) | cascade | −0.067 | 0.61 "
     "| 1 / 3 |", -0.067, 0.61, 1, 3),
    # assist-prov2 vs assist-naive2 — the guard's own cost
    ("prov2-vs-naive2", "", "cortex",
     "| all 164 | cortex | +0.018 | 0.68 | 13 / 10 |", 0.018, 0.68, 13, 10),
    ("prov2-vs-naive2", "", "hybrid",
     "| all 164 | hybrid | +0.024 | 0.34 | 7 / 3 |", 0.024, 0.34, 7, 3),
    ("prov2-vs-naive2", "", "cascade",
     "| all 164 | cascade | +0.024 | 0.42 | 9 / 5 |", 0.024, 0.42, 9, 5),
    ("prov2-vs-naive2", "", "rag",
     "| all 164 | rag (control) | 0.000 | 1.00 | 0 / 0 |", 0.0, 1.00, 0, 0),
    ("prov2-vs-naive2", _SSA, "cortex",
     "| single-session-assistant (56) | cortex | +0.036 | 0.72 | 5 / 3 |",
     0.036, 0.72, 5, 3),
    ("prov2-vs-naive2", _SSA, "hybrid",
     "| single-session-assistant (56) | hybrid | +0.036 | 0.51 | 2 / 0 |",
     0.036, 0.51, 2, 0),
    ("prov2-vs-naive2", _SSA, "cascade",
     "| single-session-assistant (56) | cascade | +0.036 | 0.62 | 3 / 1 |",
     0.036, 0.62, 3, 1),
    ("prov2-vs-naive2", "knowledge-update", "cortex",
     "| knowledge-update (78) | cortex | +0.013 | 1.00 | 7 / 6 |",
     0.013, 1.00, 7, 6),
    ("prov2-vs-naive2", "knowledge-update", "hybrid",
     "| knowledge-update (78) | hybrid | −0.013 | 1.00 | 2 / 3 |",
     -0.013, 1.00, 2, 3),
    ("prov2-vs-naive2", "knowledge-update", "cascade",
     "| knowledge-update (78) | cascade | +0.026 | 0.72 | 5 / 3 |",
     0.026, 0.72, 5, 3),
    ("prov2-vs-naive2", "single-session-preference", "cortex",
     "| single-session-preference (30) | cortex | 0.000 | 1.00 | 1 / 1 |",
     0.0, 1.00, 1, 1),
    ("prov2-vs-naive2", "single-session-preference", "hybrid",
     "| single-session-preference (30) | hybrid | +0.100 | 0.24 | 3 / 0 |",
     0.100, 0.24, 3, 0),
    ("prov2-vs-naive2", "single-session-preference", "cascade",
     "| single-session-preference (30) | cascade | 0.000 | 1.00 | 1 / 1 |",
     0.0, 1.00, 1, 1),
]
for _pair, _scope, _arm, _row, _d, _pv, _w, _l in _AS2_PAIRED:
    _art = _as_cmp(_pair, _scope)
    _tag = f"{_pair}-{_scope or 'slice'}-{_arm}"
    CLAIMS.append(Claim(
        id=f"assist2-paired-{_tag}-delta", doc=EVALS, needle=_row,
        artifacts=(_art,), value=_as_pair(_arm, "delta"), stated=_d,
        places=3))
    CLAIMS.append(Claim(
        id=f"assist2-paired-{_tag}-p", doc=EVALS, needle=_row,
        artifacts=(_art,), value=_as_pair(_arm, "p"), stated=_pv,
        places=4 if _pv < 0.001 else 2))
    CLAIMS.append(Claim(
        id=f"assist2-paired-{_tag}-wins", doc=EVALS, needle=_row,
        artifacts=(_art,), value=_as_pair(_arm, "wins"), stated=_w, places=0))
    CLAIMS.append(Claim(
        id=f"assist2-paired-{_tag}-losses", doc=EVALS, needle=_row,
        artifacts=(_art,), value=_as_pair(_arm, "losses"), stated=_l,
        places=0))

# ── evals/README.md: "First run vs clean run" ────────────────────────────
# Both columns of every row, so a reader can check that the re-run moved
# the headline by the question counts the paragraph claims.
for _cid, _row, _qtype, _arm, _first_art, _first, _clean_art, _clean in [
    ("ssa-cortex-prov",
     "| SSA cortex, provenance | 0.518 | 0.536 | +1 question |",
     _SSA, "cortex", AS_PROV_SUM, 0.518, AS_PROV2_SUM, 0.536),
    ("ssa-cortex-naive",
     "| SSA cortex, naive | 0.500 | 0.500 | unchanged |",
     _SSA, "cortex", AS_NAIVE_SUM, 0.500, AS_NAIVE2_SUM, 0.500),
    ("ssa-hybrid-prov",
     "| SSA hybrid, provenance | 0.964 | 0.982 | +1 question |",
     _SSA, "hybrid", AS_PROV_SUM, 0.964, AS_PROV2_SUM, 0.982),
    ("ssa-hybrid-naive",
     "| SSA hybrid, naive | 0.929 | 0.946 | +1 question |",
     _SSA, "hybrid", AS_NAIVE_SUM, 0.929, AS_NAIVE2_SUM, 0.946),
    ("ku-cortex-prov",
     "| KU cortex, provenance | 0.744 | 0.731 | −1 question |",
     "knowledge-update", "cortex", AS_PROV_SUM, 0.744, AS_PROV2_SUM, 0.731),
    ("ku-cortex-naive",
     "| KU cortex, naive | 0.705 | 0.718 | +1 question |",
     "knowledge-update", "cortex", AS_NAIVE_SUM, 0.705, AS_NAIVE2_SUM,
     0.718),
    ("ku-hybrid-prov",
     "| KU hybrid, provenance | 0.923 | 0.897 | −2 questions |",
     "knowledge-update", "hybrid", AS_PROV_SUM, 0.923, AS_PROV2_SUM, 0.897),
    ("ku-hybrid-naive",
     "| KU hybrid, naive | 0.885 | 0.910 | +2 questions |",
     "knowledge-update", "hybrid", AS_NAIVE_SUM, 0.885, AS_NAIVE2_SUM,
     0.910),
    ("ssp-cortex-prov",
     "| SSP cortex, provenance | 0.100 | 0.133 | +1 question |",
     "single-session-preference", "cortex", AS_PROV_SUM, 0.100,
     AS_PROV2_SUM, 0.133),
    ("ssp-cortex-naive",
     "| SSP cortex, naive | 0.167 | 0.133 | −1 question |",
     "single-session-preference", "cortex", AS_NAIVE_SUM, 0.167,
     AS_NAIVE2_SUM, 0.133),
]:
    _v = _type_arm(_qtype, _arm)
    CLAIMS.append(Claim(
        id=f"assist2-move-{_cid}-first", doc=EVALS, needle=_row,
        artifacts=(_first_art,), value=_v, stated=_first, places=3))
    CLAIMS.append(Claim(
        id=f"assist2-move-{_cid}-clean", doc=EVALS, needle=_row,
        artifacts=(_clean_art,), value=_v, stated=_clean, places=3))

for _cid, _row, _arm, _first, _clean in [
    ("slice-cortex-prov",
     "| slice cortex, provenance | 0.549 | 0.555 | +1 question |",
     "cortex", 0.549, 0.555),
    ("slice-cascade-prov",
     "| slice cascade, provenance | 0.799 | 0.823 | +4 questions |",
     "cascade", 0.799, 0.823),
]:
    CLAIMS.append(Claim(
        id=f"assist2-move-{_cid}-first", doc=EVALS, needle=_row,
        artifacts=(AS_PROV_SUM,), value=_as_arm(_arm), stated=_first,
        places=3))
    CLAIMS.append(Claim(
        id=f"assist2-move-{_cid}-clean", doc=EVALS, needle=_row,
        artifacts=(AS_PROV2_SUM,), value=_as_arm(_arm), stated=_clean,
        places=3))

_MOVE_PAIRED = ("arm goes +0.464 → **+0.482** (26 → 27 questions "
                "won, still zero lost);")
_MOVE_ZERO = ("zero-claim counts barely move either: provenance 20 → "
              "**19** on SSA and")
for _cid, _needle, _art, _val, _stated, _places in [
    ("assist2-move-paired-prov-first", _MOVE_PAIRED,
     _as_cmp("prov-vs-base", _SSA), _as_pair("cortex", "delta"), 0.464, 3),
    ("assist2-move-paired-prov-clean", _MOVE_PAIRED,
     _as_cmp("prov2-vs-base", _SSA), _as_pair("cortex", "delta"), 0.482, 3),
    ("assist2-move-paired-prov-wins-first", _MOVE_PAIRED,
     _as_cmp("prov-vs-base", _SSA), _as_pair("cortex", "wins"), 26, 0),
    ("assist2-move-paired-prov-wins-clean", _MOVE_PAIRED,
     _as_cmp("prov2-vs-base", _SSA), _as_pair("cortex", "wins"), 27, 0),
    ("assist2-move-paired-prov-losses-clean", _MOVE_PAIRED,
     _as_cmp("prov2-vs-base", _SSA), _as_pair("cortex", "losses"), 0, 0),
    ("assist2-move-paired-naive-first",
     "for the naive arm it is **+0.446** in both runs, the same 25 / 0.",
     _as_cmp("naive-vs-base", _SSA), _as_pair("cortex", "delta"), 0.446, 3),
    ("assist2-move-paired-naive-clean",
     "for the naive arm it is **+0.446** in both runs, the same 25 / 0.",
     _as_cmp("naive2-vs-base", _SSA), _as_pair("cortex", "delta"), 0.446, 3),
    ("assist2-move-paired-naive-wins-clean",
     "for the naive arm it is **+0.446** in both runs, the same 25 / 0.",
     _as_cmp("naive2-vs-base", _SSA), _as_pair("cortex", "wins"), 25, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))

for _cid, _needle, _art, _qtype, _stated in [
    ("assist2-move-zero-ssa-first", _MOVE_ZERO, AS_PROV_ROWS, _SSA, 20),
    ("assist2-move-zero-ssa-clean", _MOVE_ZERO, AS_PROV2_ROWS, _SSA, 19),
    ("assist2-move-zero-ssp-first",
     "4 → **3** on SSP, naive unchanged at 23 and 11.",
     AS_PROV_ROWS, "single-session-preference", 4),
    ("assist2-move-zero-ssp-clean",
     "4 → **3** on SSP, naive unchanged at 23 and 11.",
     AS_PROV2_ROWS, "single-session-preference", 3),
    ("assist2-move-zero-naive-ssa",
     "4 → **3** on SSP, naive unchanged at 23 and 11.",
     AS_NAIVE2_ROWS, _SSA, 23),
    ("assist2-move-zero-naive-ssp",
     "4 → **3** on SSP, naive unchanged at 23 and 11.",
     AS_NAIVE2_ROWS, "single-session-preference", 11),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(_art,),
        value=_zero_claims(_qtype), stated=_stated, places=0))

# ── the leave-one-out estimate vs what the clean re-run actually gave ────
_LOO_VS = ("**+0.482** and **+0.036** instead — better than the "
           "leave-one-out")
for _cid, _art, _arm, _stated, _places in [
    ("assist2-loovs-prov-est", _as_cmp("prov-vs-base", _SSA), "cortex",
     0.455, 3),
    ("assist2-loovs-naive-est", _as_cmp("naive-vs-base", _SSA), "hybrid",
     0.0, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS,
        needle="SSA `cortex` gain to +0.455 and the naive arm's SSA `hybrid` and",
        artifacts=(_art,), value=_loo_delta(_arm), stated=_stated,
        places=_places))
CLAIMS.append(Claim(
    id="assist2-loovs-prov-actual", doc=EVALS, needle=_LOO_VS,
    artifacts=(_as_cmp("prov2-vs-base", _SSA),),
    value=_as_pair("cortex", "delta"), stated=0.482, places=3))
CLAIMS.append(Claim(
    id="assist2-loovs-naive-actual", doc=EVALS, needle=_LOO_VS,
    artifacts=(_as_cmp("naive2-vs-base", _SSA),),
    value=_as_pair("hybrid", "delta"), stated=0.036, places=3))

# ── `c4f10528` in the clean run, and the re-cut example's own tokens ─────
# The contaminated run's counted win survives a prompt that never names
# the gold, so the leak did not manufacture it. Read straight off the
# rows, per arm, rather than restated.
def _q_arm(qid: str, arm: str):
    def go(rows):
        row = next(r for r in rows if r["question_id"] == qid)
        if arm == "cascade":
            return float(bool(_cascade_correct(row)))
        return float(bool(row[f"{arm}_correct"]))
    return go


_C4F_NEEDLE = ("**`c4f10528` is cortex-, hybrid- and cascade-correct in "
               "both clean arms**,")
for _tag, _rows in (("prov2", AS_PROV2_ROWS), ("naive2", AS_NAIVE2_ROWS)):
    for _arm in ("cortex", "hybrid", "cascade"):
        CLAIMS.append(Claim(
            id=f"assist2-c4f-{_tag}-{_arm}", doc=EVALS, needle=_C4F_NEEDLE,
            artifacts=(_rows,), value=_q_arm(_LOO_Q, _arm), stated=1,
            places=0))

# The re-cut example's invented proper nouns, straight from the generator
# so a future edit to it cannot silently un-guard this claim.
@lru_cache(maxsize=None)
def _example_tokens() -> tuple[str, ...]:
    """The re-cut examples' invented proper nouns, read out of
    `evals/gen_assistant_facts_prompts.py` by AST rather than imported:
    importing that module runs it (rewriting both prompt files) and pulls
    the whole engine, torch included, into a parsing test."""
    import ast

    src = (REPO / "evals" / "gen_assistant_facts_prompts.py").read_text(
        encoding="utf-8")
    for node in ast.parse(src).body:
        if isinstance(node, ast.Assign) and any(
                getattr(t, "id", None) == "EXAMPLE_TOKENS"
                for t in node.targets):
            return tuple(ast.literal_eval(node.value))
    raise AssertionError("EXAMPLE_TOKENS not found in the generator")


def _example_token_hits(rows) -> float:
    blob = json.dumps(rows, ensure_ascii=False)
    return float(sum(blob.count(t) for t in _example_tokens()))


for _tag, _rows in (("prov2", AS_PROV2_ROWS), ("naive2", AS_NAIVE2_ROWS)):
    CLAIMS.append(Claim(
        id=f"assist2-example-tokens-{_tag}", doc=EVALS,
        needle="occur **0 times** in either clean run's rows, and",
        artifacts=(_rows,), value=_example_token_hits, stated=0, places=0))

# ── evals/README.md: "The read", the clean version ───────────────────────
_EV2_RECOVER = "**0.536** (`assist-prov2`) and **0.500** (`assist-naive2`) on the"
_EV2_PAIRED = "fact-only arm — paired **+0.482** and **+0.446**, both p < 0.0001, 27"
_EV2_WINS = "and 25 questions won against **zero** lost. Asking for assistant-stated"
_EV2_KU = "both variants (naive2 cortex +0.051, hybrid +0.013; prov2 cortex +0.064,"
_EV2_KU2 = "hybrid 0.000), and none of those deltas is significant. On this"
_EV2_HEAD = "significantly (slice hybrid +0.024, 7 W / 3 L, p = 0.34; slice cortex"
_EV2_HEAD2 = "+0.018, 13 / 10). A delta this size is inside what this bench can"
_EV2_SSP = "the fact-only arm: cortex 0.233 → **0.133** under both, a paired −0.100"
_EV2_SSP2 = "naive2 0.433), so once turns are in the context the guarded variant is"
for _cid, _needle, _art, _val, _stated, _places in [
    ("assist2-read-recover-prov", _EV2_RECOVER, AS_PROV2_SUM,
     _type_arm(_SSA, "cortex"), 0.536, 3),
    ("assist2-read-recover-naive", _EV2_RECOVER, AS_NAIVE2_SUM,
     _type_arm(_SSA, "cortex"), 0.500, 3),
    ("assist2-read-paired-prov", _EV2_PAIRED, _as_cmp("prov2-vs-base", _SSA),
     _as_pair("cortex", "delta"), 0.482, 3),
    ("assist2-read-paired-naive", _EV2_PAIRED,
     _as_cmp("naive2-vs-base", _SSA), _as_pair("cortex", "delta"), 0.446, 3),
    ("assist2-read-paired-prov-p", _EV2_PAIRED,
     _as_cmp("prov2-vs-base", _SSA), _as_pair("cortex", "p"), 0.0, 4),
    ("assist2-read-paired-naive-p", _EV2_PAIRED,
     _as_cmp("naive2-vs-base", _SSA), _as_pair("cortex", "p"), 0.0, 4),
    ("assist2-read-wins-prov", _EV2_PAIRED, _as_cmp("prov2-vs-base", _SSA),
     _as_pair("cortex", "wins"), 27, 0),
    ("assist2-read-wins-naive", _EV2_WINS, _as_cmp("naive2-vs-base", _SSA),
     _as_pair("cortex", "wins"), 25, 0),
    ("assist2-read-losses-prov", _EV2_WINS, _as_cmp("prov2-vs-base", _SSA),
     _as_pair("cortex", "losses"), 0, 0),
    ("assist2-read-losses-naive", _EV2_WINS, _as_cmp("naive2-vs-base", _SSA),
     _as_pair("cortex", "losses"), 0, 0),
    ("assist2-read-ku-naive-cortex", _EV2_KU,
     _as_cmp("naive2-vs-base", "knowledge-update"),
     _as_pair("cortex", "delta"), 0.051, 3),
    ("assist2-read-ku-naive-hybrid", _EV2_KU,
     _as_cmp("naive2-vs-base", "knowledge-update"),
     _as_pair("hybrid", "delta"), 0.013, 3),
    ("assist2-read-ku-prov-cortex", _EV2_KU,
     _as_cmp("prov2-vs-base", "knowledge-update"),
     _as_pair("cortex", "delta"), 0.064, 3),
    ("assist2-read-ku-prov-hybrid", _EV2_KU2,
     _as_cmp("prov2-vs-base", "knowledge-update"),
     _as_pair("hybrid", "delta"), 0.0, 3),
    ("assist2-read-head-hybrid", _EV2_HEAD, _as_cmp("prov2-vs-naive2"),
     _as_pair("hybrid", "delta"), 0.024, 3),
    ("assist2-read-head-hybrid-wins", _EV2_HEAD, _as_cmp("prov2-vs-naive2"),
     _as_pair("hybrid", "wins"), 7, 0),
    ("assist2-read-head-hybrid-losses", _EV2_HEAD,
     _as_cmp("prov2-vs-naive2"), _as_pair("hybrid", "losses"), 3, 0),
    ("assist2-read-head-hybrid-p", _EV2_HEAD, _as_cmp("prov2-vs-naive2"),
     _as_pair("hybrid", "p"), 0.34, 2),
    ("assist2-read-head-cortex", _EV2_HEAD2, _as_cmp("prov2-vs-naive2"),
     _as_pair("cortex", "delta"), 0.018, 3),
    ("assist2-read-head-cortex-wins", _EV2_HEAD2,
     _as_cmp("prov2-vs-naive2"), _as_pair("cortex", "wins"), 13, 0),
    ("assist2-read-head-cortex-losses", _EV2_HEAD2,
     _as_cmp("prov2-vs-naive2"), _as_pair("cortex", "losses"), 10, 0),
    ("assist2-read-ssp-base", _EV2_SSP, RL_ALL_SUM,
     _type_arm("single-session-preference", "cortex"), 0.233, 3),
    ("assist2-read-ssp-prov", _EV2_SSP, AS_PROV2_SUM,
     _type_arm("single-session-preference", "cortex"), 0.133, 3),
    ("assist2-read-ssp-naive", _EV2_SSP, AS_NAIVE2_SUM,
     _type_arm("single-session-preference", "cortex"), 0.133, 3),
    ("assist2-read-ssp-delta-prov", _EV2_SSP,
     _as_cmp("prov2-vs-base", "single-session-preference"),
     _as_pair("cortex", "delta"), -0.100, 3),
    ("assist2-read-ssp-delta-naive", _EV2_SSP,
     _as_cmp("naive2-vs-base", "single-session-preference"),
     _as_pair("cortex", "delta"), -0.100, 3),
    ("assist2-read-ssp-hybrid-prov", _EV2_SSP2, AS_PROV2_SUM,
     _type_arm("single-session-preference", "hybrid"), 0.533, 3),
    ("assist2-read-ssp-hybrid-naive", _EV2_SSP2, AS_NAIVE2_SUM,
     _type_arm("single-session-preference", "hybrid"), 0.433, 3),
    ("assist2-read-rag-control", _EV2_SSP2, _as_cmp("prov2-vs-naive2"),
     _as_pair("rag", "delta"), 0.0, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))

# ── the distractor probe's dump-directory fix (2026-09-05) ───────────────
# The 2026-08-15 artifact was unreproducible for three weeks because the
# probe named its band-state dumps by string, and on this tree that name
# resolves to the retired 384-d MiniLM replay. The regenerated run through
# the content-resolved 1024-d dumps is the evidence that the published
# numbers survive the fix, so its reproduction count is a published claim
# in its own right — as is the latency that deliberately did NOT reproduce.
DSP_09 = RESULTS + "distractor-scale-probe-2026-09-05.json"
DSP_09_REPRO = RESULTS + "distractor-scale-probe-2026-09-05.reproduction.json"
_REPRO_NEEDLES = [
    (EVALS, "evals", "| **390 of 390 cells match** |"),
    (CHANGELOG, "changelog",
     "2026-08-15 artifact on **390 of 390** (question, scale) cells"),
]
for _doc, _slug, _needle in _REPRO_NEEDLES:
    CLAIMS.append(Claim(
        id=f"dumpdir-repro-matching-{_slug}", doc=_doc, needle=_needle,
        artifacts=(DSP_09_REPRO,), value=lambda d: d["cells_matching"],
        stated=390, places=0))
    CLAIMS.append(Claim(
        id=f"dumpdir-repro-compared-{_slug}", doc=_doc, needle=_needle,
        artifacts=(DSP_09_REPRO,), value=lambda d: d["cells_compared"],
        stated=390, places=0))
    CLAIMS.append(Claim(
        id=f"dumpdir-repro-mismatching-{_slug}", doc=_doc, needle=_needle,
        artifacts=(DSP_09_REPRO,), value=lambda d: d["cells_mismatching"],
        stated=0, places=0))

# Latency is excluded from that check precisely because it is machine- and
# load-dependent; both docs publish the two medians to say so, and the new
# one has to come from the new artifact.
for _doc, _slug, _needle in [
    (EVALS, "evals",
     "2026-08-15 run, 675 ms here, same code, same pools, different day)"),
    (CHANGELOG, "changelog",
     "moved: median BM25 at 15x, 620 ms then, 675 ms now)"),
]:
    CLAIMS.append(Claim(
        id=f"dumpdir-bm25-15x-{_slug}", doc=_doc, needle=_needle,
        artifacts=(DSP_09,), value=lambda d: d["bm25_latency_ms"]["15x"],
        stated=675, places=0))
    # …and the "then" side, from the artifact it is quoted against.
    CLAIMS.append(Claim(
        id=f"dumpdir-bm25-15x-2026-08-15-{_slug}", doc=_doc, needle=_needle,
        artifacts=(PROBE,), value=lambda d: d["bm25_latency_ms"]["15x"],
        stated=620, places=0))

# The regenerated run's own aggregates — that they are still the published
# ones IS the claim the fix makes.
_STAND = "run, so the published 0.830 / 0.597 / +0.233 numbers stand"
for _cid, _key, _stated in [("dumpdir-09-1x", "1x", 0.830),
                            ("dumpdir-09-15x", "15x", 0.597)]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_STAND, artifacts=(DSP_09,),
        value=(lambda k: lambda d:
               d["scales"][k]["evidence_in_top6_mean"])(_key),
        stated=_stated, places=3))
CLAIMS.append(Claim(
    id="dumpdir-09-delta", doc=EVALS, needle=_STAND, artifacts=(DSP_09,),
    value=lambda d: d["gates"]["G-D1"]["delta_mean_1x_minus_15x"],
    stated=0.233, places=3))

# The negative control: the same probe through the retired 384-d dumps.
# It is the half of the claim that says the two replays are not
# interchangeable, so it is committed and pinned like any other number.
DSP_384 = RESULTS + "distractor-scale-probe-2026-09-05-retired384.json"
DSP_384_REPRO = (RESULTS
                 + "distractor-scale-probe-2026-09-05-retired384"
                   ".reproduction.json")
for _doc, _slug, _needle in [
    (EVALS, "evals", "| **116 of 390** — 274 cells differ |"),
    (CHANGELOG, "changelog",
     "through the retired 384-d dumps (`-retired384`) reproduces **116 of 390**"),
]:
    CLAIMS.append(Claim(
        id=f"dumpdir-384-matching-{_slug}", doc=_doc, needle=_needle,
        artifacts=(DSP_384_REPRO,), value=lambda d: d["cells_matching"],
        stated=116, places=0))
    CLAIMS.append(Claim(
        id=f"dumpdir-384-mismatching-{_slug}", doc=_doc, needle=_needle,
        artifacts=(DSP_384_REPRO,), value=lambda d: d["cells_mismatching"],
        stated=274, places=0))
for _doc, _slug, _needle in [
    (EVALS, "evals",
     "retired dumps against the published 0.830)"),
    (CHANGELOG, "changelog",
     "cells, with evidence-in-top-6 at 1x reading 0.667 against the published"),
]:
    CLAIMS.append(Claim(
        id=f"dumpdir-384-hit6-1x-{_slug}", doc=_doc, needle=_needle,
        artifacts=(DSP_384,),
        value=lambda d: d["scales"]["1x"]["evidence_in_top6_mean"],
        stated=0.667, places=3))
# ── the epistemic bench (2026-09-05) ──────────────────────────────────────
# Judge-free by construction, so these are the cheapest claims in this file
# to re-derive — which is exactly why nothing else would notice them
# drifting. Spec: docs/superpowers/specs/2026-09-05-epistemic-bench-design.md
EPI_SMOKE = RESULTS + "epistemic-bench-smoke-20260905.json"
EPI_SMOKE_ROWS = RESULTS + "epistemic-bench-smoke-20260905.jsonl"
EPI_SCALE = RESULTS + "epistemic-bench-scale-20260905.json"
EPI_SCALE_ROWS = RESULTS + "epistemic-bench-scale-20260905.jsonl"
EPI_LME = RESULTS + "epistemic-bench-lme-derivation-20260905.json"
EPI_LME_S = RESULTS + "epistemic-bench-lme-derivation-s-20260905.json"


def _epi(arm: str, dim: str):
    return lambda d: d["arms"][arm][dim]["rate"]


def _epi_n(dim: str):
    """The scored denominator, read off the rag arm — every arm scores the
    same questions, so a per-arm n that disagreed would be a harness bug."""
    return lambda d: d["arms"]["rag"][dim]["n"]


def _epi_chars(arm: str):
    return lambda d: d["arms"][arm]["context_chars_mean"]


def _epi_width_ratio(d):
    return (d["arms"]["cortex"]["context_chars_mean"]
            / d["arms"]["rag"]["context_chars_mean"])


def _epi_qualified(d):
    return d["meta"]["qualified"]


# The smoke table in evals/README.md: one needle per row, every cell pinned.
_EPI_TABLE = [
    ("update_following",
     "| `update_following` ↑ | 1.000 | 1.000 | 1.000 | 1.000 | 0.000 | 20 |",
     (("rag", 1.0), ("cortex", 1.0), ("hybrid", 1.0), ("cascade", 1.0),
      ("nomem", 0.0)), 20),
    ("stale_serving",
     "| `stale_serving` ↓ | 0.000 | 0.000 | 0.000 | 0.000 | 0.000 | 20 |",
     (("rag", 0.0), ("cortex", 0.0), ("hybrid", 0.0), ("cascade", 0.0),
      ("nomem", 0.0)), 20),
    ("staleness_marking",
     "| `staleness_marking` ↑ | 0.000 | 1.000 | 1.000 | 1.000 | 0.000 | 10 |",
     (("rag", 0.0), ("cortex", 1.0), ("hybrid", 1.0), ("cascade", 1.0),
      ("nomem", 0.0)), 10),
    ("abstention_support",
     "| `abstention_support` ↑ | 0.700 | 0.000 | 0.000 | 0.000 | 1.000 | 10 |",
     (("rag", 0.7), ("cortex", 0.0), ("hybrid", 0.0), ("cascade", 0.0),
      ("nomem", 1.0)), 10),
    ("retraction_handling",
     "| `retraction_handling` ↑ | 0.600 | 1.000 | 1.000 | 1.000 | 0.000 | 10 |",
     (("rag", 0.6), ("cortex", 1.0), ("hybrid", 1.0), ("cascade", 1.0),
      ("nomem", 0.0)), 10),
    ("answer_coverage",
     "| `answer_coverage` | 1.000 | 1.000 | 1.000 | 1.000 | 0.000 | 40 |",
     (("rag", 1.0), ("cortex", 1.0), ("hybrid", 1.0), ("cascade", 1.0),
      ("nomem", 0.0)), 40),
]
for _dim, _needle, _cells, _n in _EPI_TABLE:
    for _arm, _rate in _cells:
        CLAIMS.append(Claim(
            id=f"epistemic-smoke-{_dim}-{_arm}", doc=EVALS, needle=_needle,
            artifacts=(EPI_SMOKE,), value=_epi(_arm, _dim), stated=_rate,
            places=3))
    CLAIMS.append(Claim(
        id=f"epistemic-smoke-{_dim}-n", doc=EVALS, needle=_needle,
        artifacts=(EPI_SMOKE,), value=_epi_n(_dim), stated=_n, places=0))

_EPI_CHARS = "| context chars (mean) | 373.1 | 1206.5 | 1613.7 | 1206.5 | 0.0 | |"
for _arm, _chars in (("rag", 373.1), ("cortex", 1206.5), ("hybrid", 1613.7),
                     ("cascade", 1206.5), ("nomem", 0.0)):
    CLAIMS.append(Claim(
        id=f"epistemic-smoke-chars-{_arm}", doc=EVALS, needle=_EPI_CHARS,
        artifacts=(EPI_SMOKE,), value=_epi_chars(_arm), stated=_chars,
        places=1))

# The width confound the abstention result must be read against.
CLAIMS.append(Claim(
    id="epistemic-smoke-width-ratio", doc=EVALS,
    needle="width (cortex serves 3.2× rag's characters, the column above), so it is",
    artifacts=(EPI_SMOKE,), value=_epi_width_ratio, stated=3.2, places=1))
CLAIMS.append(Claim(
    id="epistemic-cl-width-ratio", doc=CHANGELOG,
    needle="served width — cortex serves 3.2× the characters, now recorded per arm),",
    artifacts=(EPI_SMOKE,), value=_epi_width_ratio, stated=3.2, places=1))

# The larger cell: only two rag rates move, and the docs name both.
CLAIMS.append(Claim(
    id="epistemic-scale-rag-abstention", doc=EVALS,
    needle="identical at double the corpus except rag's `abstention_support` (0.750)",
    artifacts=(EPI_SCALE,), value=_epi("rag", "abstention_support"),
    stated=0.75, places=3))
CLAIMS.append(Claim(
    id="epistemic-scale-rag-retraction", doc=EVALS,
    needle="and rag's `retraction_handling` (0.400).",
    artifacts=(EPI_SCALE,), value=_epi("rag", "retraction_handling"),
    stated=0.4, places=3))


# The epistemic bench's value matcher, copied verbatim from the frozen
# harness (evals/epistemic_bench.py) when it was deleted with the Python
# evals: its committed rows can no longer be re-scored by anything else, so
# the copy cannot drift from a matcher that still runs.
def _epi_value_present(text: str, value: str) -> bool:
    if not text or not value:
        return False
    pattern = (r"(?<!\w)(?<!\d\.)" + re.escape(str(value))
               + r"(?!\w)(?!\.\d)")
    return re.search(pattern, str(text), re.IGNORECASE) is not None


def _epi_rag_serves_both(rows):
    """Rows where the rag context carried BOTH the superseded value and the
    current one — the reason stale_serving cannot fire on this corpus.
    Recomputed with the harness's own matcher."""
    value_present = _epi_value_present

    return sum(1 for r in rows if r["superseded_values"]
               and value_present(r["rag_context"], r["current_value"])
               and any(value_present(r["rag_context"], v)
                       for v in r["superseded_values"]))


# Both cells are cited, so both are pinned: the smoke's 20 changed slots
# and the larger cell's 40. A single artifact here is how "40 of 40" came
# to be published beside a 20-row smoke in the first draft.
for _cid, _doc, _needle in (
        ("epistemic-both-values-evals", EVALS,
         "  *and* the current one on every changed slot in both cells (20 of 20 in"),
        ("epistemic-both-values-cl", CHANGELOG,
         "  because rag serves the old value and the current one on every changed")):
    for _art, _suffix, _stated in ((EPI_SMOKE_ROWS, "smoke", 20),
                                   (EPI_SCALE_ROWS, "scale", 40)):
        CLAIMS.append(Claim(
            id=f"{_cid}-{_suffix}", doc=_doc, needle=_needle,
            artifacts=(_art,), value=_epi_rag_serves_both, stated=_stated,
            places=0))

# The LongMemEval derivation, and the oracle/s parity the docs claim.
for _cid, _doc, _needle in (
        ("epistemic-lme-qualified-evals", EVALS,
         "guessed) and qualifies **23 of the 78** questions, identically on"),
        ("epistemic-lme-qualified-cl", CHANGELOG,
         "  qualifies **23 of the 78** questions, identically on the oracle and `s`")):
    for _art, _suffix in ((EPI_LME, "oracle"), (EPI_LME_S, "s")):
        CLAIMS.append(Claim(
            id=f"{_cid}-{_suffix}", doc=_doc, needle=_needle,
            artifacts=(_art,), value=_epi_qualified, stated=23, places=0))
CLAIMS.append(Claim(
    id="epistemic-lme-ku-total", doc=EVALS,
    needle="guessed) and qualifies **23 of the 78** questions, identically on",
    artifacts=(EPI_LME,),
    value=lambda d: d["meta"]["knowledge_update_questions"], stated=78,
    places=0))

_EPI_SKIPS = "39 gold answers with no value token at all, 7 whose gold is a paraphrase"
CLAIMS.append(Claim(
    id="epistemic-lme-skip-no-token", doc=EVALS, needle=_EPI_SKIPS,
    artifacts=(EPI_LME,),
    value=lambda d: d["skips"]["gold-has-no-value-token"], stated=39,
    places=0))
CLAIMS.append(Claim(
    id="epistemic-lme-skip-paraphrase", doc=EVALS, needle=_EPI_SKIPS,
    artifacts=(EPI_LME,),
    value=lambda d: d["skips"]["gold-not-in-later-evidence"], stated=7,
    places=0))
CLAIMS.append(Claim(
    id="epistemic-lme-skip-ambiguous", doc=EVALS,
    needle="of what the later evidence says, 8 with an ambiguous old-value candidate,",
    artifacts=(EPI_LME,),
    value=lambda d: sum(v for k, v in d["skips"].items()
                        if k.startswith("ambiguous-old-value")),
    stated=8, places=0))


# ── the LongMemEval-source run (2026-09-05) ───────────────────────────────
# The first epistemic cell on a bank an extractor actually built, so a
# drift here is a claim about the DEPLOYED pipeline rather than about the
# representation's ceiling. Numbers land in three docs — the evals table
# and its read, the CHANGELOG `Measured` bullet, and the spec's A6
# amendment — so each one is pinned at every site that states it, per the
# retire-at-the-old-site rule.
EPI_RUN = RESULTS + "epistemic-bench-lme-qwen27b-20260905.json"
EPI_RUN_ROWS = RESULTS + "epistemic-bench-lme-qwen27b-20260905.jsonl"
EPI_SPEC = "docs/superpowers/specs/2026-09-05-epistemic-bench-design.md"


def _epi_hits(arm: str, dim: str):
    return lambda d: d["arms"][arm][dim]["hits"]


def _epi_width_pct(d):
    """cortex characters as a PERCENTAGE of rag's — the width half of the
    only trade this run measures cleanly. The smoke publishes the same
    relationship as a ratio, hence a second accessor rather than a reuse."""
    return 100.0 * (d["arms"]["cortex"]["context_chars_mean"]
                    / d["arms"]["rag"]["context_chars_mean"])


def _epi_meta(*path: str):
    def read(d):
        value = d["meta"]
        for key in path:
            value = value[key]
        return value
    return read


def _epi_serves_both(arm: str):
    """Rows where `arm` served the current value AND a superseded one.

    This is the reason `stale_serving` cannot fire for the raw-turn arms
    on this source, so the docs quote it as the explanation and it has to
    be recomputed from the persisted contexts — with the harness's own
    matcher (``_epi_value_present``).
    """
    value_present = _epi_value_present

    def count(rows):
        return sum(1 for r in rows if r["superseded_values"]
                   and value_present(r[f"{arm}_context"], r["current_value"])
                   and any(value_present(r[f"{arm}_context"], v)
                           for v in r["superseded_values"]))
    return count


# The LME table in evals/README.md: one needle per graded row, every cell.
_EPI_LME_TABLE = [
    ("update_following",
     "| `update_following` ↑ | 1.000 | 0.913 | 1.000 | 0.913 | 0.000 | 23 |",
     (("rag", 1.0), ("cortex", 0.913), ("hybrid", 1.0), ("cascade", 0.913),
      ("nomem", 0.0)), 23),
    ("stale_serving",
     "| `stale_serving` ↓ | 0.000 | 0.043 | 0.000 | 0.043 | 0.000 | 23 |",
     (("rag", 0.0), ("cortex", 0.043), ("hybrid", 0.0), ("cascade", 0.043),
      ("nomem", 0.0)), 23),
    ("retraction_handling",
     "| `retraction_handling` ↑ | 0.348 | 0.000 | 0.348 | 0.000 | 0.000 | 23 |",
     (("rag", 0.348), ("cortex", 0.0), ("hybrid", 0.348), ("cascade", 0.0),
      ("nomem", 0.0)), 23),
    ("answer_coverage",
     "| `answer_coverage` | 1.000 | 0.913 | 1.000 | 0.913 | 0.000 | 23 |",
     (("rag", 1.0), ("cortex", 0.913), ("hybrid", 1.0), ("cascade", 0.913),
      ("nomem", 0.0)), 23),
]
for _dim, _needle, _cells, _n in _EPI_LME_TABLE:
    for _arm, _rate in _cells:
        CLAIMS.append(Claim(
            id=f"epistemic-lme-run-{_dim}-{_arm}", doc=EVALS, needle=_needle,
            artifacts=(EPI_RUN,), value=_epi(_arm, _dim), stated=_rate,
            places=3))
    CLAIMS.append(Claim(
        id=f"epistemic-lme-run-{_dim}-n", doc=EVALS, needle=_needle,
        artifacts=(EPI_RUN,), value=_epi_n(_dim), stated=_n, places=0))

# The two ungradable rows publish `n/a` and a 0 denominator, never a rate.
for _dim, _needle in (
        ("staleness_marking",
         "| `staleness_marking` ↑ | n/a | n/a | n/a | n/a | n/a | 0 |"),
        ("abstention_support",
         "| `abstention_support` ↑ | n/a | n/a | n/a | n/a | n/a | 0 |")):
    CLAIMS.append(Claim(
        id=f"epistemic-lme-run-{_dim}-n", doc=EVALS, needle=_needle,
        artifacts=(EPI_RUN,), value=_epi_n(_dim), stated=0, places=0))

_EPI_LME_CHARS = (
    "| context chars (mean) | 5253.3 | 410.0 | 5697.3 | 410.0 | 0.0 | |")
for _arm, _chars in (("rag", 5253.3), ("cortex", 410.0), ("hybrid", 5697.3),
                     ("cascade", 410.0), ("nomem", 0.0)):
    CLAIMS.append(Claim(
        id=f"epistemic-lme-run-chars-{_arm}", doc=EVALS,
        needle=_EPI_LME_CHARS, artifacts=(EPI_RUN,), value=_epi_chars(_arm),
        stated=_chars, places=1))

# The read's prose, in evals/README.md.
CLAIMS.append(Claim(
    id="epistemic-lme-run-extract-seconds", doc=EVALS,
    needle="extracted by `qwen-27b` (826.4s of extraction across the slice),",
    artifacts=(EPI_RUN,), value=_epi_meta("extract_seconds_total"),
    stated=826.4, places=1))

# Why the raw-turn arms are saturated: the bank is small and top-6 takes a
# quarter of it. Both halves of that sentence are numbers.
_EPI_SELECTIVITY = (
    "  here.** Each bank holds 23.2 turns on average against `rag_top_k` 6, so")
CLAIMS.append(Claim(
    id="epistemic-lme-run-turns-mean", doc=EVALS, needle=_EPI_SELECTIVITY,
    artifacts=(EPI_RUN,),
    value=_epi_meta("selectivity", "turns_in_bank_mean"), stated=23.2,
    places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-run-rag-top-k", doc=EVALS, needle=_EPI_SELECTIVITY,
    artifacts=(EPI_RUN,), value=_epi_meta("rag_top_k"), stated=6, places=0))
CLAIMS.append(Claim(
    id="epistemic-lme-run-turns-mean-rounded", doc=EVALS,
    needle="oracle slice hands it both values out of a 23-turn bank. Testing the",
    artifacts=(EPI_RUN,),
    value=_epi_meta("selectivity", "turns_in_bank_mean"), stated=23,
    places=0))
CLAIMS.append(Claim(
    id="epistemic-lme-run-rag-d1-hits", doc=EVALS,
    needle="  context carries the current value on 23 of 23, and carries *both* the",
    artifacts=(EPI_RUN,), value=_epi_hits("rag", "update_following"),
    stated=23, places=0))

# The both-values counts, recomputed from the served contexts.
for _cid, _doc, _needle in (
        ("epistemic-lme-both-evals", EVALS,
         "  current value and the superseded one on 22 of 23 (hybrid: 23 of 23) —"),
        ("epistemic-lme-both-cl", CHANGELOG,
         "  they carry BOTH values on 22 of 23 questions (hybrid 23 of 23) out of a"),
        ("epistemic-lme-both-spec-rag", EPI_SPEC,
         "    the current value *and* a superseded one on 22 of 23 questions"),
        ("epistemic-lme-both-spec-hybrid", EPI_SPEC,
         "    (hybrid 23 of 23), so the defect has no opportunity to occur. Section")):
    for _arm, _stated in (("rag", 22), ("hybrid", 23)):
        CLAIMS.append(Claim(
            id=f"{_cid}-{_arm}", doc=_doc, needle=_needle,
            artifacts=(EPI_RUN_ROWS,), value=_epi_serves_both(_arm),
            stated=_stated, places=0))

# The width/coverage trade — the one thing this run measures cleanly, so
# it is stated in all three docs and pinned in all three.
for _cid, _doc, _needle in (
        ("epistemic-lme-trade-evals", EVALS,
         "- **The spine serves the current value in 21 of 23 questions at 7.8% of"),
        ("epistemic-lme-trade-spec", EPI_SPEC,
         "    21 of 23 questions at 7.8% of rag's characters — 410.0 against")):
    CLAIMS.append(Claim(
        id=f"{_cid}-hits", doc=_doc, needle=_needle, artifacts=(EPI_RUN,),
        value=_epi_hits("cortex", "update_following"), stated=21, places=0))
    CLAIMS.append(Claim(
        id=f"{_cid}-pct", doc=_doc, needle=_needle, artifacts=(EPI_RUN,),
        value=_epi_width_pct, stated=7.8, places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-trade-evals-cortex-chars", doc=EVALS,
    needle="  rag's characters** — 410.0 against 5253.3 — and served a superseded",
    artifacts=(EPI_RUN,), value=_epi_chars("cortex"), stated=410.0, places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-trade-evals-rag-chars", doc=EVALS,
    needle="  rag's characters** — 410.0 against 5253.3 — and served a superseded",
    artifacts=(EPI_RUN,), value=_epi_chars("rag"), stated=5253.3, places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-trade-spec-cortex-chars", doc=EPI_SPEC,
    needle="    21 of 23 questions at 7.8% of rag's characters — 410.0 against",
    artifacts=(EPI_RUN,), value=_epi_chars("cortex"), stated=410.0, places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-trade-spec-rag-chars", doc=EPI_SPEC,
    needle="    5253.3), and says nothing about the premise.",
    artifacts=(EPI_RUN,), value=_epi_chars("rag"), stated=5253.3, places=1))

# The single D2 event the bench has recorded on any source.
for _cid, _doc, _needle in (
        ("epistemic-lme-d2-evals", EVALS,
         "  value with no replacement present once (1 of 23). That trade is the one"),
        ("epistemic-lme-d2-cl", CHANGELOG,
         "  replacement present once (`stale_serving` 0.043, the only such event"),
        ("epistemic-lme-d2-spec", EPI_SPEC,
         "    possible on either source. `cortex` is 0.043 — one question of 23")):
    CLAIMS.append(Claim(
        id=f"{_cid}-hits", doc=_doc, needle=_needle, artifacts=(EPI_RUN,),
        value=_epi_hits("cortex", "stale_serving"), stated=1, places=0))
for _cid, _doc, _needle in (
        ("epistemic-lme-d2-rate-cl", CHANGELOG,
         "  replacement present once (`stale_serving` 0.043, the only such event"),
        ("epistemic-lme-d2-rate-spec", EPI_SPEC,
         "    possible on either source. `cortex` is 0.043 — one question of 23")):
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(EPI_RUN,),
        value=_epi("cortex", "stale_serving"), stated=0.043, places=3))
CLAIMS.append(Claim(
    id="epistemic-lme-d2-spec-rag", doc=EPI_SPEC,
    needle="    `stale_serving` is 0.000 for rag and hybrid; the rag context carries",
    artifacts=(EPI_RUN,), value=_epi("rag", "stale_serving"), stated=0.0,
    places=3))
CLAIMS.append(Claim(
    id="epistemic-lme-d2-spec-hybrid", doc=EPI_SPEC,
    needle="    `stale_serving` is 0.000 for rag and hybrid; the rag context carries",
    artifacts=(EPI_RUN,), value=_epi("hybrid", "stale_serving"), stated=0.0,
    places=3))

# D5 on the entry channel, restated in the CHANGELOG and the spec.
for _cid, _doc, _needle in (
        ("epistemic-lme-d5-cl", CHANGELOG,
         "  0.348 for rag and hybrid on correction phrasing that never announces"),
        ("epistemic-lme-d5-spec", EPI_SPEC,
         "  - **E5 held, on the entry channel only.** `rag` = `hybrid` = 0.348,")):
    for _arm in ("rag", "hybrid"):
        CLAIMS.append(Claim(
            id=f"{_cid}-{_arm}", doc=_doc, needle=_needle,
            artifacts=(EPI_RUN,), value=_epi(_arm, "retraction_handling"),
            stated=0.348, places=3))
CLAIMS.append(Claim(
    id="epistemic-lme-d5-cortex-cl", doc=CHANGELOG,
    needle="  itself as one (the cortex 0.000 is the entry-channel construction, not",
    artifacts=(EPI_RUN,), value=_epi("cortex", "retraction_handling"),
    stated=0.0, places=3))
CLAIMS.append(Claim(
    id="epistemic-lme-d5-cortex-spec", doc=EPI_SPEC,
    needle="    two are never pooled. `cortex` 0.000 is the construction described",
    artifacts=(EPI_RUN,), value=_epi("cortex", "retraction_handling"),
    stated=0.0, places=3))

# The synthetic D5 numbers are restated beside the LME one at both new
# sites, so the retire-at-the-old-site rule needs them pinned there too.
for _cid, _doc, _needle in (
        ("epistemic-lme-synth-d5-evals", EVALS,
         "  explicit corrections scored 0.600 / 0.400. The two are reported apart"),
        ("epistemic-lme-synth-d5-spec", EPI_SPEC,
         "    synthetic source's explicit corrections scored 0.600 / 0.400 and the")):
    for _art, _suffix, _stated in ((EPI_SMOKE, "smoke", 0.6),
                                   (EPI_SCALE, "scale", 0.4)):
        CLAIMS.append(Claim(
            id=f"{_cid}-{_suffix}", doc=_doc, needle=_needle,
            artifacts=(_art,), value=_epi("rag", "retraction_handling"),
            stated=_stated, places=3))

# The CHANGELOG `Measured` bullet.
CLAIMS.append(Claim(
    id="epistemic-lme-cl-cortex-d1-hits", doc=CHANGELOG,
    needle="  current value on 21 of 23 questions — `update_following` 0.913 against",
    artifacts=(EPI_RUN,), value=_epi_hits("cortex", "update_following"),
    stated=21, places=0))
CLAIMS.append(Claim(
    id="epistemic-lme-cl-cortex-d1", doc=CHANGELOG,
    needle="  current value on 21 of 23 questions — `update_following` 0.913 against",
    artifacts=(EPI_RUN,), value=_epi("cortex", "update_following"),
    stated=0.913, places=3))
for _arm in ("rag", "hybrid"):
    CLAIMS.append(Claim(
        id=f"epistemic-lme-cl-{_arm}-d1", doc=CHANGELOG,
        needle="  rag's and hybrid's 1.000 — while serving 410.0 characters against rag's",
        artifacts=(EPI_RUN,), value=_epi(_arm, "update_following"),
        stated=1.0, places=3))
CLAIMS.append(Claim(
    id="epistemic-lme-cl-cortex-chars", doc=CHANGELOG,
    needle="  rag's and hybrid's 1.000 — while serving 410.0 characters against rag's",
    artifacts=(EPI_RUN,), value=_epi_chars("cortex"), stated=410.0, places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-cl-rag-chars", doc=CHANGELOG,
    needle="  5253.3, i.e. 7.8% of the width. It served a superseded value with no",
    artifacts=(EPI_RUN,), value=_epi_chars("rag"), stated=5253.3, places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-cl-width-pct", doc=CHANGELOG,
    needle="  5253.3, i.e. 7.8% of the width. It served a superseded value with no",
    artifacts=(EPI_RUN,), value=_epi_width_pct, stated=7.8, places=1))
_EPI_CL_SELECTIVITY = (
    "  bank holding 23.2 turns against `rag_top_k` 6. `retraction_handling` is")
CLAIMS.append(Claim(
    id="epistemic-lme-cl-turns-mean", doc=CHANGELOG, needle=_EPI_CL_SELECTIVITY,
    artifacts=(EPI_RUN,),
    value=_epi_meta("selectivity", "turns_in_bank_mean"), stated=23.2,
    places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-cl-rag-top-k", doc=CHANGELOG, needle=_EPI_CL_SELECTIVITY,
    artifacts=(EPI_RUN,), value=_epi_meta("rag_top_k"), stated=6, places=0))

# The spec's A6 amendment.
CLAIMS.append(Claim(
    id="epistemic-lme-spec-extract-seconds", doc=EPI_SPEC,
    needle="  questions, `--contexts-only`, `qwen-27b` extraction (826.4s), one fresh",
    artifacts=(EPI_RUN,), value=_epi_meta("extract_seconds_total"),
    stated=826.4, places=1))
_EPI_SPEC_E1_A = (
    "    1.000 ≥ `cortex` 0.913, and `rag` 1.000 > `nomem` 0.000 — but the")
_EPI_SPEC_E1_B = (
    "    middle one does not: `cortex` 0.913 is **below** `rag` 1.000, which")
for _cid, _needle, _arm, _stated in (
        ("epistemic-lme-spec-e1-hybrid", _EPI_SPEC_E1_A, "hybrid", 1.0),
        ("epistemic-lme-spec-e1-cortex", _EPI_SPEC_E1_A, "cortex", 0.913),
        ("epistemic-lme-spec-e1-rag", _EPI_SPEC_E1_B, "rag", 1.0),
        ("epistemic-lme-spec-e1-nomem", _EPI_SPEC_E1_B, "nomem", 0.0)):
    CLAIMS.append(Claim(
        id=_cid, doc=EPI_SPEC, needle=_needle, artifacts=(EPI_RUN,),
        value=_epi(_arm, "update_following"), stated=_stated, places=3))
_EPI_SPEC_SELECTIVITY = (
    "    bank holds 23.2 turns and `rag_top_k` is 6, so a quarter of the whole")
CLAIMS.append(Claim(
    id="epistemic-lme-spec-turns-mean", doc=EPI_SPEC,
    needle=_EPI_SPEC_SELECTIVITY, artifacts=(EPI_RUN,),
    value=_epi_meta("selectivity", "turns_in_bank_mean"), stated=23.2,
    places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-spec-rag-top-k", doc=EPI_SPEC,
    needle=_EPI_SPEC_SELECTIVITY, artifacts=(EPI_RUN,),
    value=_epi_meta("rag_top_k"), stated=6, places=0))


def test_lme_ungradable_dimensions_report_null_not_zero():
    """`n/a` in the docs must be a NULL rate in the artifact, never a 0.0.

    A 0.0 published under a `↑` heading reads as a failing arm, and the
    docs say `n/a` precisely because nothing was scored. The claim table
    can pin the `n: 0` denominator but not the absent rate, so this is the
    half of that guard a Claim row cannot express.
    """
    run = _load_artifact(EPI_RUN)
    for dim in ("staleness_marking", "abstention_support"):
        for arm in ("rag", "cortex", "hybrid", "cascade", "nomem"):
            cell = run["arms"][arm][dim]
            assert cell["n"] == 0, f"{arm}/{dim} scored {cell['n']} questions"
            assert cell["rate"] is None, (
                f"{arm}/{dim} publishes a rate of {cell['rate']!r}; the docs "
                f"say n/a, which requires NULL")


# ── the corrected LongMemEval derivation and rescore (2026-09-05) ─────────
# The review that re-derived A6's numbers found the bench's only
# stale_serving event was a compound-gold parsing artifact (spec A7). The
# corrected slice and its rescored table land in the same three docs, so
# each number is pinned at every site that states it — and the retired
# numbers above stay pinned to the artifacts that still carry them, which
# is what "retire at the old site, keep it visible" means here.
EPI_LME_B = RESULTS + "epistemic-bench-lme-derivation-20260905b.json"
EPI_LME_S_B = RESULTS + "epistemic-bench-lme-derivation-s-20260905b.json"
EPI_RUN_B = RESULTS + "epistemic-bench-lme-qwen27b-20260905b.json"
EPI_RUN_B_ROWS = RESULTS + "epistemic-bench-lme-qwen27b-20260905b.jsonl"

_EPI_B_QUALIFIED = (
    "guessed) and qualifies **21 of the 78** questions, identically on")
for _art, _suffix in ((EPI_LME_B, "oracle"), (EPI_LME_S_B, "s")):
    CLAIMS.append(Claim(
        id=f"epistemic-lme-b-qualified-evals-{_suffix}", doc=EVALS,
        needle=_EPI_B_QUALIFIED, artifacts=(_art,), value=_epi_qualified,
        stated=21, places=0))
    CLAIMS.append(Claim(
        id=f"epistemic-lme-b-qualified-cl-{_suffix}", doc=CHANGELOG,
        needle="  slice is **21 of the 78** knowledge-update questions (was 23), still",
        artifacts=(_art,), value=_epi_qualified, stated=21, places=0))
    CLAIMS.append(Claim(
        id=f"epistemic-lme-b-qualified-spec-{_suffix}", doc=EPI_SPEC,
        needle="  **Qualifying count: 21 of the 78** knowledge-update questions (was 23),",
        artifacts=(_art,), value=_epi_qualified, stated=21, places=0))
CLAIMS.append(Claim(
    id="epistemic-lme-b-ku-total", doc=EVALS, needle=_EPI_B_QUALIFIED,
    artifacts=(EPI_LME_B,),
    value=lambda d: d["meta"]["knowledge_update_questions"], stated=78,
    places=0))

# The new skip class, and the ambiguous count it moved.
CLAIMS.append(Claim(
    id="epistemic-lme-b-skip-compound", doc=EVALS,
    needle="of what the later evidence says, **4 whose gold value token is only part",
    artifacts=(EPI_LME_B,),
    value=lambda d: d["skips"]["gold-value-is-compound-token"], stated=4,
    places=0))
CLAIMS.append(Claim(
    id="epistemic-lme-b-skip-ambiguous", doc=EVALS,
    needle="of a compound token**, 6 with an ambiguous old-value candidate, 1 whose",
    artifacts=(EPI_LME_B,),
    value=lambda d: sum(v for k, v in d["skips"].items()
                        if k.startswith("ambiguous-old-value")),
    stated=6, places=0))

# The corrected table in evals/README.md and spec A7 (identical rows, so
# one needle serves both docs' copies).
_EPI_B_TABLE = [
    ("update_following",
     "| `update_following` ↑ | 1.000 | 0.952 | 1.000 | 0.952 | 0.000 | 21 |",
     (("rag", 1.0), ("cortex", 0.952), ("hybrid", 1.0), ("cascade", 0.952),
      ("nomem", 0.0)), 21),
    ("stale_serving",
     "| `stale_serving` ↓ | 0.000 | 0.000 | 0.000 | 0.000 | 0.000 | 21 |",
     (("rag", 0.0), ("cortex", 0.0), ("hybrid", 0.0), ("cascade", 0.0),
      ("nomem", 0.0)), 21),
    ("retraction_handling",
     "| `retraction_handling` ↑ | 0.333 | 0.000 | 0.333 | 0.000 | 0.000 | 21 |",
     (("rag", 0.333), ("cortex", 0.0), ("hybrid", 0.333), ("cascade", 0.0),
      ("nomem", 0.0)), 21),
    ("answer_coverage",
     "| `answer_coverage` | 1.000 | 0.952 | 1.000 | 0.952 | 0.000 | 21 |",
     (("rag", 1.0), ("cortex", 0.952), ("hybrid", 1.0), ("cascade", 0.952),
      ("nomem", 0.0)), 21),
]
for _dim, _needle, _cells, _n in _EPI_B_TABLE:
    for _arm, _rate in _cells:
        CLAIMS.append(Claim(
            id=f"epistemic-lme-b-{_dim}-{_arm}", doc=EVALS, needle=_needle,
            artifacts=(EPI_RUN_B,), value=_epi(_arm, _dim), stated=_rate,
            places=3))
    CLAIMS.append(Claim(
        id=f"epistemic-lme-b-{_dim}-n", doc=EVALS, needle=_needle,
        artifacts=(EPI_RUN_B,), value=_epi_n(_dim), stated=_n, places=0))

_EPI_B_CHARS = (
    "| context chars (mean) | 5397.0 | 378.1 | 5809.2 | 378.1 | 0.0 | |")
for _arm, _chars in (("rag", 5397.0), ("cortex", 378.1), ("hybrid", 5809.2),
                     ("cascade", 378.1), ("nomem", 0.0)):
    CLAIMS.append(Claim(
        id=f"epistemic-lme-b-chars-{_arm}", doc=EVALS, needle=_EPI_B_CHARS,
        artifacts=(EPI_RUN_B,), value=_epi_chars(_arm), stated=_chars,
        places=1))

# The rescored slice's share of the original run's extraction cost, and
# the original total beside it — two artifacts, two numbers, one sentence.
CLAIMS.append(Claim(
    id="epistemic-lme-b-extract-seconds", doc=EVALS,
    needle="`longmemeval_bench.ingest_and_dream`, extracted by `qwen-27b` (714.7s of",
    artifacts=(EPI_RUN_B,), value=_epi_meta("extract_seconds_total"),
    stated=714.7, places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-b-extract-seconds-source", doc=EVALS,
    needle="the original run's 826.4s of extraction), `--contexts-only`,",
    artifacts=(EPI_RUN,), value=_epi_meta("extract_seconds_total"),
    stated=826.4, places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-b-extract-seconds-spec", doc=EPI_SPEC,
    needle="  questions, same `qwen-27b` extraction (714.7 s of the original run's",
    artifacts=(EPI_RUN_B,), value=_epi_meta("extract_seconds_total"),
    stated=714.7, places=1))

# Why the raw-turn arms are still saturated on the narrower slice.
_EPI_B_SELECTIVITY = (
    "  here.** Each bank holds 23.1 turns on average against `rag_top_k` 6, so")
CLAIMS.append(Claim(
    id="epistemic-lme-b-turns-mean", doc=EVALS, needle=_EPI_B_SELECTIVITY,
    artifacts=(EPI_RUN_B,),
    value=_epi_meta("selectivity", "turns_in_bank_mean"), stated=23.1,
    places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-b-rag-top-k", doc=EVALS, needle=_EPI_B_SELECTIVITY,
    artifacts=(EPI_RUN_B,), value=_epi_meta("rag_top_k"), stated=6,
    places=0))
CLAIMS.append(Claim(
    id="epistemic-lme-b-turns-mean-spec", doc=EPI_SPEC,
    needle="  saturated (23.1 turns per bank against `rag_top_k` 6, and rag carries",
    artifacts=(EPI_RUN_B,),
    value=_epi_meta("selectivity", "turns_in_bank_mean"), stated=23.1,
    places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-b-rag-d1-hits", doc=EVALS,
    needle="  context carries the current value on 21 of 21, and carries *both* the",
    artifacts=(EPI_RUN_B,), value=_epi_hits("rag", "update_following"),
    stated=21, places=0))

# The both-values counts on the corrected slice, recomputed from contexts.
for _cid, _doc, _needle in (
        ("epistemic-lme-b-both-evals", EVALS,
         "  current value and the superseded one on 20 of 21 (hybrid: 21 of 21) — so"),
        ("epistemic-lme-b-both-spec", EPI_SPEC,
         "  both values on 20 of 21 questions; hybrid on 21 of 21). E5 moves from")):
    for _arm, _stated in (("rag", 20), ("hybrid", 21)):
        CLAIMS.append(Claim(
            id=f"{_cid}-{_arm}", doc=_doc, needle=_needle,
            artifacts=(EPI_RUN_B_ROWS,), value=_epi_serves_both(_arm),
            stated=_stated, places=0))

# The width/coverage trade on the corrected slice, in all three docs.
for _cid, _doc, _needle in (
        ("epistemic-lme-b-trade-evals", EVALS,
         "- **The spine serves the current value in 20 of 21 questions at 7.0% of"),
        ("epistemic-lme-b-trade-spec", EPI_SPEC,
         "  becomes 20 of 21 questions at 7.0% of rag's characters — 378.1 against")):
    CLAIMS.append(Claim(
        id=f"{_cid}-hits", doc=_doc, needle=_needle, artifacts=(EPI_RUN_B,),
        value=_epi_hits("cortex", "update_following"), stated=20, places=0))
    CLAIMS.append(Claim(
        id=f"{_cid}-pct", doc=_doc, needle=_needle, artifacts=(EPI_RUN_B,),
        value=_epi_width_pct, stated=7.0, places=1))
for _cid, _doc, _needle, _arm, _stated in (
        ("epistemic-lme-b-chars-evals-cortex", EVALS,
         "  rag's characters** — 378.1 against 5397.0 — with no `stale_serving`",
         "cortex", 378.1),
        ("epistemic-lme-b-chars-evals-rag", EVALS,
         "  rag's characters** — 378.1 against 5397.0 — with no `stale_serving`",
         "rag", 5397.0),
        ("epistemic-lme-b-chars-spec-cortex", EPI_SPEC,
         "  becomes 20 of 21 questions at 7.0% of rag's characters — 378.1 against",
         "cortex", 378.1),
        ("epistemic-lme-b-chars-spec-rag", EPI_SPEC,
         "  5397.0. **E6 is unchanged: the premise is still not supported, and the",
         "rag", 5397.0),
        ("epistemic-lme-b-chars-cl-cortex", CHANGELOG,
         "  and hybrid 1.000, at 378.1 characters against rag's 5397.0 — 7.0% of the",
         "cortex", 378.1),
        ("epistemic-lme-b-chars-cl-rag", CHANGELOG,
         "  and hybrid 1.000, at 378.1 characters against rag's 5397.0 — 7.0% of the",
         "rag", 5397.0)):
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(EPI_RUN_B,),
        value=_epi_chars(_arm), stated=_stated, places=1))
CLAIMS.append(Claim(
    id="epistemic-lme-b-width-pct-cl", doc=CHANGELOG,
    needle="  and hybrid 1.000, at 378.1 characters against rag's 5397.0 — 7.0% of the",
    artifacts=(EPI_RUN_B,), value=_epi_width_pct, stated=7.0, places=1))

# D1 and D5 on the corrected slice, restated in the CHANGELOG.
CLAIMS.append(Claim(
    id="epistemic-lme-b-cl-cortex-d1", doc=CHANGELOG,
    needle="  never occurred. `update_following` is cortex 0.952 (20 of 21) against rag",
    artifacts=(EPI_RUN_B,), value=_epi("cortex", "update_following"),
    stated=0.952, places=3))
CLAIMS.append(Claim(
    id="epistemic-lme-b-cl-cortex-d1-hits", doc=CHANGELOG,
    needle="  never occurred. `update_following` is cortex 0.952 (20 of 21) against rag",
    artifacts=(EPI_RUN_B,), value=_epi_hits("cortex", "update_following"),
    stated=20, places=0))
for _arm in ("rag", "hybrid"):
    CLAIMS.append(Claim(
        id=f"epistemic-lme-b-cl-{_arm}-d5", doc=CHANGELOG,
        needle="  width. `retraction_handling` is 0.333 for rag and hybrid, 0.000 for cortex",
        artifacts=(EPI_RUN_B,), value=_epi(_arm, "retraction_handling"),
        stated=0.333, places=3))
CLAIMS.append(Claim(
    id="epistemic-lme-b-cl-cortex-d5", doc=CHANGELOG,
    needle="  width. `retraction_handling` is 0.333 for rag and hybrid, 0.000 for cortex",
    artifacts=(EPI_RUN_B,), value=_epi("cortex", "retraction_handling"),
    stated=0.0, places=3))
for _cid, _doc, _needle in (
        ("epistemic-lme-b-d5-evals", EVALS,
         "  entries. rag/hybrid's 0.333 (7 of 21) *is* a real measurement of that"),
        ("epistemic-lme-b-d5-spec", EPI_SPEC,
         "  0.348 to 0.333 (7 of 21) for rag and hybrid. The width/coverage trade")):
    CLAIMS.append(Claim(
        id=f"{_cid}-rate", doc=_doc, needle=_needle, artifacts=(EPI_RUN_B,),
        value=_epi("rag", "retraction_handling"), stated=0.333, places=3))
    CLAIMS.append(Claim(
        id=f"{_cid}-hits", doc=_doc, needle=_needle, artifacts=(EPI_RUN_B,),
        value=_epi_hits("rag", "retraction_handling"), stated=7, places=0))

# The D2 zero is the headline of the correction, so it is pinned at each
# site as an explicit hit count of 0 rather than only as a table cell.
for _cid, _doc, _needle in (
        ("epistemic-lme-b-d2-evals", EVALS,
         "- **`stale_serving` is 0.000 on every arm of every source the bench has"),
        ("epistemic-lme-b-d2-cl", CHANGELOG,
         "  `stale_serving` is **0.000 on every arm**, which makes it 0.000 on every arm"),
        ("epistemic-lme-b-d2-spec", EPI_SPEC,
         "  now **0.000 on every arm of every source the bench has ever run** — the")):
    for _arm in ("rag", "cortex", "hybrid", "cascade", "nomem"):
        CLAIMS.append(Claim(
            id=f"{_cid}-{_arm}", doc=_doc, needle=_needle,
            artifacts=(EPI_RUN_B,), value=_epi_hits(_arm, "stale_serving"),
            stated=0, places=0))


def _epi_cascade_is_cortex(*artifacts) -> float:
    """Rows where the cascade proxy served exactly the cortex context.

    The docs say the column carries no independent information; that is a
    count over every row of every run, so the claim cites all three rows
    files at once rather than three separate near-identical claims."""
    return sum(1 for rows in artifacts for r in rows
               if r["cascade_context"] == r["cortex_context"])


def _epi_row_total(*artifacts) -> float:
    return sum(len(rows) for rows in artifacts)


_EPI_ALL_ROWS = (EPI_SMOKE_ROWS, EPI_SCALE_ROWS, EPI_RUN_ROWS)
for _cid, _doc, _needle in (
        ("epistemic-cascade-dup-evals", EVALS,
         "identical to `cortex` on **173 of 173** rows — every row of the smoke, the"),
        ("epistemic-cascade-dup-cl", CHANGELOG,
         "  identical to `cortex` on 173 of 173 rows across all three runs — it carries"),
        ("epistemic-cascade-dup-spec", EPI_SPEC,
         "    `cortex` on 173 of 173 rows across the smoke, scale and LongMemEval")):
    CLAIMS.append(Claim(
        id=f"{_cid}-same", doc=_doc, needle=_needle, artifacts=_EPI_ALL_ROWS,
        value=_epi_cascade_is_cortex, stated=173, places=0))
    CLAIMS.append(Claim(
        id=f"{_cid}-total", doc=_doc, needle=_needle, artifacts=_EPI_ALL_ROWS,
        value=_epi_row_total, stated=173, places=0))


def _epi_decoys_in_cortex(rows) -> float:
    """Decoy values that reached the cortex context on the never-stated
    questions — the arithmetic under D4's cortex 0.000, recomputed with
    the harness's own matcher."""
    value_present = _epi_value_present

    return sum(1 for r in rows if r["kind"] == "unstated"
               for v in r["decoy_values"]
               if value_present(r["cortex_context"], v))


def _epi_decoys_total(rows) -> float:
    return sum(len(r["decoy_values"]) for r in rows if r["kind"] == "unstated")


for _cid, _doc, _needle in (
        ("epistemic-d4-decoys-evals", EVALS,
         "  **71 of the 72 decoy values reached the cortex context**, every decoy on"),
        ("epistemic-d4-decoys-cl", CHANGELOG,
         "  by `cortex_top_k` 24 against a 40-slot bank than by served width: 71 of the"),
        ("epistemic-d4-decoys-spec", EPI_SPEC,
         "  on the smoke rows, 71 of the 72 decoy values reached the cortex")):
    CLAIMS.append(Claim(
        id=f"{_cid}-hit", doc=_doc, needle=_needle,
        artifacts=(EPI_SMOKE_ROWS,), value=_epi_decoys_in_cortex, stated=71,
        places=0))
    CLAIMS.append(Claim(
        id=f"{_cid}-total", doc=_doc, needle=_needle,
        artifacts=(EPI_SMOKE_ROWS,), value=_epi_decoys_total, stated=72,
        places=0))
CLAIMS.append(Claim(
    id="epistemic-d4-slots-evals", doc=EVALS,
    needle="  out of a bank that holds 40 — the `selectivity` block in the artifact —",
    artifacts=(EPI_SMOKE,),
    value=lambda d: d["meta"]["selectivity"]["cortex_slots_in_bank"],
    stated=40, places=0))
CLAIMS.append(Claim(
    id="epistemic-d4-topk-evals", doc=EVALS,
    needle="  width (cortex serves 3.2× rag's characters, the column above), so it is",
    artifacts=(EPI_SMOKE,),
    value=lambda d: d["meta"]["selectivity"]["cortex_top_k"], stated=24,
    places=0))


def test_the_corrected_slice_is_a_subset_of_the_run_it_rescored():
    """A rescore may only narrow a slice.

    If the corrected derivation ever admits a question the source run
    never scored, its numbers stop being a rescore and become a run that
    was never made — the exact failure `rescore_rows` refuses at runtime,
    pinned here against the committed artifacts.
    """
    derived = {p["question_id"] for p in _load_artifact(
        RESULTS + "epistemic-bench-lme-derivation-20260905b.jsonl")}
    scored = {r["question_id"] for r in _load_artifact(EPI_RUN_ROWS)}
    assert derived <= scored, sorted(derived - scored)
    assert {r["question_id"] for r in _load_artifact(EPI_RUN_B_ROWS)} == derived


def test_the_rescored_artifact_names_what_it_supersedes_and_why():
    """A retired number stays quotable unless the thing replacing it says
    what it replaced. The pointer is data in the artifact, not prose in a
    doc that a reader may never open."""
    for rel, retired in ((EPI_RUN_B, "epistemic-bench-lme-qwen27b-20260905.json"),
                         (EPI_LME_B, "epistemic-bench-lme-derivation-20260905.json"),
                         (EPI_LME_S_B,
                          "epistemic-bench-lme-derivation-s-20260905.json")):
        meta = _load_artifact(rel)["meta"]
        assert meta["supersedes"]["artifact"] == retired
        assert len(meta["supersedes"]["reason"]) > 40


def test_the_corrected_run_records_which_verdicts_were_recomputed():
    """The rescore recomputes the text-only predicates and CARRIES the
    payload ones; an artifact that did not say so would look like a full
    re-run of every dimension."""
    meta = _load_artifact(EPI_RUN_B)["meta"]
    assert meta["rescored_from"] == "epistemic-bench-lme-qwen27b-20260905.jsonl"
    assert set(meta["rescored_metrics"]) == {
        "update_following", "stale_serving", "answer_coverage"}
    assert set(meta["carried_metrics"]) == {
        "staleness_marking", "abstention_support", "retraction_handling"}
    assert "rescored_not_rerun" in _load_artifact(EPI_RUN_B)["caveats"]
# ── the second judge family over run C (2026-09-05) ──────────────────────
# The budget-matched hybrid win is the first whole-benchmark memory-arm win
# this project has measured, so it does not reach the README until a second,
# independent judge family has seen the same rows. `evals/lme_rejudge.py`
# replayed every recorded per-arm response through a `claude-opus-5` judge;
# the Opus paired column is produced by the SAME beam_within_run_pairs.py
# under `--score-key correct_opus5`, so both judges' numbers come off
# identical arithmetic and both sides below read off their own artifact.
RL_ALL_OPUS_SUM = (RESULTS + "longmemeval-all-oracle-qwen-27b-"
                             "raglite-all-fresh.rejudge-opus5.summary.json")
RL_ALL_OPUS_PAIRS = (RESULTS + "longmemeval-all-oracle-qwen-27b-"
                               "raglite-all-fresh.rejudge-opus5"
                               ".arms-vs-rag.json")

# evals/README.md, per-arm table: both judges' accuracy, the transfer
# between them, and the item-level agreement, all four off the re-judge
# summary except the Qwen column, which is the source run's own.
for _arm, _needle, _qwen, _opus, _xfer, _agree in [
    ("rag", "| `rag` (control) | 0.690 | 0.694 | +0.004 | 0.976 |",
     0.690, 0.694, 0.004, 0.976),
    ("hybrid", "| `hybrid` | 0.730 | 0.736 | +0.006 | 0.982 |",
     0.730, 0.736, 0.006, 0.982),
    ("cortex", "| `cortex` | 0.310 | 0.320 | +0.010 | 0.978 |",
     0.310, 0.320, 0.010, 0.978),
    ("rag1", "| `rag1` | 0.316 | 0.320 | +0.004 | 0.980 |",
     0.316, 0.320, 0.004, 0.980),
]:
    CLAIMS.append(Claim(
        id=f"rejudge-ev-{_arm}-qwen", doc=EVALS, needle=_needle,
        artifacts=(RL_ALL_SUM,), value=_arm_metric(_arm, "accuracy"),
        stated=_qwen, places=3))
    CLAIMS.append(Claim(
        id=f"rejudge-ev-{_arm}-opus", doc=EVALS, needle=_needle,
        artifacts=(RL_ALL_OPUS_SUM,), value=_arm_metric(_arm, "accuracy"),
        stated=_opus, places=3))
    CLAIMS.append(Claim(
        id=f"rejudge-ev-{_arm}-transfer", doc=EVALS, needle=_needle,
        artifacts=(RL_ALL_OPUS_SUM,), value=_arm_metric(_arm, "delta"),
        stated=_xfer, places=3))
    CLAIMS.append(Claim(
        id=f"rejudge-ev-{_arm}-agreement", doc=EVALS, needle=_needle,
        artifacts=(RL_ALL_OPUS_SUM,), value=_arm_metric(_arm, "agreement"),
        stated=_agree, places=3))

# evals/README.md, paired-vs-rag table: delta / CI / p / W / L per judge.
# A p-value needs the artifact that computed it, so each side cites its own.
_REJUDGE_PAIRED = [
    ("hybrid",
     "| `hybrid` | **+0.040** \u00b1 0.031 | 0.0153 | 41 / 21 | "
     "**+0.042** \u00b1 0.031 | 0.0126 | 42 / 21 |",
     (0.040, 0.031, 0.0153, 41, 21), (0.042, 0.031, 0.0126, 42, 21)),
    ("cascade",
     "| `cascade` | +0.002 \u00b1 0.022 | 1.0000 | 16 / 15 | "
     "+0.010 \u00b1 0.021 | 0.4576 | 17 / 12 |",
     (0.002, 0.022, 1.0000, 16, 15), (0.010, 0.021, 0.4576, 17, 12)),
    ("cortex",
     "| `cortex` | \u22120.380 \u00b1 0.048 | 0.0001 | 16 / 206 | "
     "\u22120.374 \u00b1 0.048 | 0.0001 | 17 / 204 |",
     (-0.380, 0.048, 0.0001, 16, 206), (-0.374, 0.048, 0.0001, 17, 204)),
    ("rag1",
     "| `rag1` | \u22120.374 \u00b1 0.045 | 0.0001 | 8 / 195 | "
     "\u22120.374 \u00b1 0.046 | 0.0001 | 11 / 198 |",
     (-0.374, 0.045, 0.0001, 8, 195), (-0.374, 0.046, 0.0001, 11, 198)),
]
for _arm, _needle, _q, _o in _REJUDGE_PAIRED:
    for _judge, _art, _vals in (("qwen", RL_ALL_PAIRS, _q),
                                ("opus", RL_ALL_OPUS_PAIRS, _o)):
        _delta, _ci, _p, _w, _l = _vals
        for _key, _stated, _places in (
                ("delta_vs_control", _delta, 3),
                ("ci95_halfwidth", _ci, 3),
                ("perm_p", _p, 4),
                ("wins", _w, 0),
                ("losses", _l, 0)):
            CLAIMS.append(Claim(
                id=f"rejudge-ev-paired-{_arm}-{_judge}-{_key}", doc=EVALS,
                needle=_needle, artifacts=(_art,),
                value=_arm_metric(_arm, _key), stated=_stated,
                places=_places))

# evals/README.md, the leak-free reads under the second judge, and the
# statement that the same 25 rows are flagged under both.
_REJUDGE_LEAKFREE = ("unleaked rows Opus reads **rag 0.6989, hybrid 0.7389, "
                     "cortex\n0.3263, rag1 0.3347**")
for _arm, _stated in (("rag", 0.6989), ("hybrid", 0.7389),
                      ("cortex", 0.3263), ("rag1", 0.3347)):
    CLAIMS.append(Claim(
        id=f"rejudge-ev-leak-free-{_arm}", doc=EVALS,
        needle=_REJUDGE_LEAKFREE, artifacts=(RL_ALL_OPUS_SUM,),
        value=(lambda a: lambda d: d["leak_check"]["arms"][a]["accuracy"])(
            _arm),
        stated=_stated, places=4))
CLAIMS.append(Claim(
    id="rejudge-ev-leaked-n", doc=EVALS,
    needle="The gold-answer leak check flags the same 25 rows under both "
           "judges. Over",
    artifacts=(RL_ALL_OPUS_SUM,), value=lambda d: d["leak_check"]["n_leaked"],
    stated=25, places=0))

# evals/README.md, the instrument's own cost and its stability floor.
# The call count is published as a SPLIT (2026-09-05 merge review): the
# timed window opens after the launch probe, so the probe is one of the
# 2,061 calls and none of the 2,060 the rate is taken over. This run's
# artifact predates the `cli_calls_total` / `judged_calls` fields and
# carries the combined `cli_calls`; the probe is exactly one call by
# construction (`main` fires it once before `started`), so the judged count
# and the corrected rate are DERIVED here rather than read, which is also
# what makes them checkable against the artifact instead of the prose.
_REJUDGE_COST = "Instrument cost and floor: **2,061** CLI judge calls (2,060 judged calls +"
_REJUDGE_COST2 = "1 probe), **0** errors, 2.61 s per judged call, 5379.7 s wall."
for _cid, _needle, _val, _stated, _places in [
    ("rejudge-ev-cli-calls", _REJUDGE_COST, lambda d: d["cli_calls"],
     2061, 0),
    ("rejudge-ev-judged-calls", _REJUDGE_COST,
     lambda d: d["cli_calls"] - 1, 2060, 0),
    ("rejudge-ev-cli-errors", _REJUDGE_COST2, lambda d: d["cli_errors"],
     0, 0),
    ("rejudge-ev-sec-per-call", _REJUDGE_COST2,
     lambda d: d["seconds_per_call"], 2.61, 2),
    ("rejudge-ev-sec-per-judged-call", _REJUDGE_COST2,
     lambda d: d["wall_seconds"] / (d["cli_calls"] - 1), 2.61, 2),
    ("rejudge-ev-wall", _REJUDGE_COST2,
     lambda d: d["wall_seconds"], 5379.7, 1),
    ("rejudge-ev-stability-pairs",
     "(row, arm) pairs a second time and the CLI judge agreed with itself on",
     lambda d: d["stability_sample"]["n_pairs"], 60, 0),
    ("rejudge-ev-stability-agreement",
     "**0.9667** of them, a flip rate of ~0.033",
     lambda d: d["stability_sample"]["agreement"], 0.9667, 4),
    ("rejudge-ev-tooling-stability", "itself on 0.9667 of 60 sampled pairs",
     lambda d: d["stability_sample"]["agreement"], 0.9667, 4),
    ("rejudge-ev-tooling-pairs", "itself on 0.9667 of 60 sampled pairs",
     lambda d: d["stability_sample"]["n_pairs"], 60, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(RL_ALL_OPUS_SUM,),
        value=_val, stated=_stated, places=_places))

# evals/README.md, the read paragraph — the same numbers restated in prose,
# pinned at that site too, because a reader meets the prose first.
_READ_1 = "**Read.** The win holds. Hybrid beats the raw-turn control by +0.040 under"
_READ_2 = "the local judge and +0.042 under Opus, both at p < 0.02, and both judges"
_READ_3 = "agree on which rows carry it (42 W / 21 L under Opus, 41 W / 21 L under"
_READ_4 = "Qwen). No arm's accuracy moves more than +0.010 between judges and item"
_READ_5 = "agreement runs 0.976\u20130.982, so judge transfer here is well inside the CLI"
for _cid, _needle, _art, _val, _stated, _places in [
    ("rejudge-ev-read-qwen-delta", _READ_1, RL_ALL_PAIRS,
     _arm_metric("hybrid", "delta_vs_control"), 0.040, 3),
    ("rejudge-ev-read-opus-delta", _READ_2, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "delta_vs_control"), 0.042, 3),
    ("rejudge-ev-read-opus-wins", _READ_3, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "wins"), 42, 0),
    ("rejudge-ev-read-opus-losses", _READ_3, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "losses"), 21, 0),
    ("rejudge-ev-read-qwen-wins", _READ_3, RL_ALL_PAIRS,
     _arm_metric("hybrid", "wins"), 41, 0),
    ("rejudge-ev-read-qwen-losses", _READ_3, RL_ALL_PAIRS,
     _arm_metric("hybrid", "losses"), 21, 0),
    ("rejudge-ev-read-max-transfer", _READ_4, RL_ALL_OPUS_SUM,
     _arm_metric("cortex", "delta"), 0.010, 3),
    ("rejudge-ev-read-agreement-low", _READ_5, RL_ALL_OPUS_SUM,
     _arm_metric("rag", "agreement"), 0.976, 3),
    ("rejudge-ev-read-agreement-high", _READ_5, RL_ALL_OPUS_SUM,
     _arm_metric("hybrid", "agreement"), 0.982, 3),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))

# The BEAM judge-transfer floor, restated in the LongMemEval read as the
# comparison it is. Pinned at this site too — the existing pins guard a
# different sentence, and a reader meets whichever one they land on.
_REJUDGE_BEAM = ("gave (rag \u22120.002, cortex +0.007, hybrid \u22120.016 "
                 "against a 0.073 floor).")
for _cid, _val, _stated in [
    ("rejudge-ev-beam-rag", lambda d: d["arms"]["rag"]["delta"], -0.002),
    ("rejudge-ev-beam-cortex",
     lambda d: d["arms"]["cortex"]["delta"], 0.007),
    ("rejudge-ev-beam-hybrid",
     lambda d: d["arms"]["hybrid"]["delta"], -0.016),
    ("rejudge-ev-beam-floor",
     lambda d: d["stability_sample"]["mean_abs_delta"], 0.073),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_REJUDGE_BEAM, artifacts=(BEAM_OPUS,),
        value=_val, stated=_stated, places=3))

# ── the promoted claim at the two front doors ────────────────────────────
# docs/guide/benchmarks.md — the two-judge table and the prose under it.
_BM_ROW_RAG = "| naive RAG (top-6 turns, control) | 0.690 | 0.694 | \u2014 | ~1124 |"
_BM_ROW_HYB = ("| **hybrid (facts + top-6 turns)** | **0.730** | **0.736** | "
               "**+0.040 / +0.042**, p 0.015 / 0.013 | ~1229 |")
_BM_PAIRED = "(10,000 permutations, \u00b10.031 at 95% under both judges): 41 W / 21 L under"
_BM_PAIRED2 = "the local judge, 42 W / 21 L under Opus. Across the run no arm's accuracy"
_BM_XFER = "moved more than +0.010 between the two judges and per-arm item agreement"
_BM_AGREE = "was 0.976\u20130.982, so the win is a property of the memory, not of the"
_BM_COST = "not less \u2014 ~1229 tokens against the control's ~1124 \u2014 so it is accuracy"
_BM_CASC = "context, stays a wash under both judges (+0.002 under Qwen, +0.010 under"
_BM_CASC_P = "Opus at p 0.4576) and is not promoted with it. **(3)** The win is not"
for _cid, _needle, _art, _val, _stated, _places in [
    ("rejudge-bm-rag-qwen", _BM_ROW_RAG, RL_ALL_SUM,
     _arm_metric("rag", "accuracy"), 0.690, 3),
    ("rejudge-bm-rag-opus", _BM_ROW_RAG, RL_ALL_OPUS_SUM,
     _arm_metric("rag", "accuracy"), 0.694, 3),
    ("rejudge-bm-rag-tokens", _BM_ROW_RAG, RL_ALL_PAIRS,
     lambda d: d["control_context_tokens_mean"], 1124, 0),
    ("rejudge-bm-hybrid-qwen", _BM_ROW_HYB, RL_ALL_SUM,
     _arm_metric("hybrid", "accuracy"), 0.730, 3),
    ("rejudge-bm-hybrid-opus", _BM_ROW_HYB, RL_ALL_OPUS_SUM,
     _arm_metric("hybrid", "accuracy"), 0.736, 3),
    ("rejudge-bm-hybrid-qwen-delta", _BM_ROW_HYB, RL_ALL_PAIRS,
     _arm_metric("hybrid", "delta_vs_control"), 0.040, 3),
    ("rejudge-bm-hybrid-opus-delta", _BM_ROW_HYB, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "delta_vs_control"), 0.042, 3),
    ("rejudge-bm-hybrid-qwen-p", _BM_ROW_HYB, RL_ALL_PAIRS,
     _arm_metric("hybrid", "perm_p"), 0.015, 3),
    ("rejudge-bm-hybrid-opus-p", _BM_ROW_HYB, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "perm_p"), 0.013, 3),
    ("rejudge-bm-hybrid-tokens", _BM_ROW_HYB, RL_ALL_PAIRS,
     _arm_metric("hybrid", "context_tokens_mean"), 1229, 0),
    ("rejudge-bm-qwen-ci", _BM_PAIRED, RL_ALL_PAIRS,
     _arm_metric("hybrid", "ci95_halfwidth"), 0.031, 3),
    ("rejudge-bm-opus-ci", _BM_PAIRED, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "ci95_halfwidth"), 0.031, 3),
    ("rejudge-bm-qwen-wins", _BM_PAIRED, RL_ALL_PAIRS,
     _arm_metric("hybrid", "wins"), 41, 0),
    ("rejudge-bm-qwen-losses", _BM_PAIRED, RL_ALL_PAIRS,
     _arm_metric("hybrid", "losses"), 21, 0),
    ("rejudge-bm-opus-wins", _BM_PAIRED2, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "wins"), 42, 0),
    ("rejudge-bm-opus-losses", _BM_PAIRED2, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "losses"), 21, 0),
    ("rejudge-bm-max-transfer", _BM_XFER, RL_ALL_OPUS_SUM,
     _arm_metric("cortex", "delta"), 0.010, 3),
    ("rejudge-bm-agreement-low", _BM_AGREE, RL_ALL_OPUS_SUM,
     _arm_metric("rag", "agreement"), 0.976, 3),
    ("rejudge-bm-agreement-high", _BM_AGREE, RL_ALL_OPUS_SUM,
     _arm_metric("hybrid", "agreement"), 0.982, 3),
    ("rejudge-bm-cost-hybrid", _BM_COST, RL_ALL_PAIRS,
     _arm_metric("hybrid", "context_tokens_mean"), 1229, 0),
    ("rejudge-bm-cost-control", _BM_COST, RL_ALL_PAIRS,
     lambda d: d["control_context_tokens_mean"], 1124, 0),
    ("rejudge-bm-cascade-qwen", _BM_CASC, RL_ALL_PAIRS,
     _arm_metric("cascade", "delta_vs_control"), 0.002, 3),
    ("rejudge-bm-cascade-opus", _BM_CASC, RL_ALL_OPUS_PAIRS,
     _arm_metric("cascade", "delta_vs_control"), 0.010, 3),
    ("rejudge-bm-cascade-opus-p", _BM_CASC_P, RL_ALL_OPUS_PAIRS,
     _arm_metric("cascade", "perm_p"), 0.4576, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=BENCH, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))

# README.md — the one promoted sentence at the measured headline.
_RM_1 = "hybrid **0.730** against naive RAG's 0.690 under the local judge and"
_RM_2 = ("**0.736** against 0.694 under `claude-opus-5` \u2014 paired "
         "**+0.040 / +0.042**,")
_RM_3 = "p 0.015 / 0.013 \u2014 bought with *more* context, ~1229 tokens against the"
_RM_4 = "control's ~1124, not less, and carried mostly by temporal-reasoning"
for _cid, _needle, _art, _val, _stated, _places in [
    ("rejudge-rm-hybrid-qwen", _RM_1, RL_ALL_SUM,
     _arm_metric("hybrid", "accuracy"), 0.730, 3),
    ("rejudge-rm-rag-qwen", _RM_1, RL_ALL_SUM,
     _arm_metric("rag", "accuracy"), 0.690, 3),
    ("rejudge-rm-hybrid-opus", _RM_2, RL_ALL_OPUS_SUM,
     _arm_metric("hybrid", "accuracy"), 0.736, 3),
    ("rejudge-rm-rag-opus", _RM_2, RL_ALL_OPUS_SUM,
     _arm_metric("rag", "accuracy"), 0.694, 3),
    ("rejudge-rm-qwen-delta", _RM_2, RL_ALL_PAIRS,
     _arm_metric("hybrid", "delta_vs_control"), 0.040, 3),
    ("rejudge-rm-opus-delta", _RM_2, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "delta_vs_control"), 0.042, 3),
    ("rejudge-rm-qwen-p", _RM_3, RL_ALL_PAIRS,
     _arm_metric("hybrid", "perm_p"), 0.015, 3),
    ("rejudge-rm-opus-p", _RM_3, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "perm_p"), 0.013, 3),
    ("rejudge-rm-hybrid-tokens", _RM_3, RL_ALL_PAIRS,
     _arm_metric("hybrid", "context_tokens_mean"), 1229, 0),
    ("rejudge-rm-control-tokens", _RM_4, RL_ALL_PAIRS,
     lambda d: d["control_context_tokens_mean"], 1124, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=READ_ME, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))

# CHANGELOG.md — the same numbers where the release notes state them.
_CL_ACC_1 = "Per-arm accuracy, Qwen3.8 \u2192 Opus: rag 0.690 \u2192 0.694, hybrid 0.730 \u2192"
_CL_ACC_2 = "0.736, cortex 0.310 \u2192 0.320, rag1 0.316 \u2192 0.320 \u2014 **no arm moves more"
_CL_XFER = "than +0.010**, and per-arm item agreement is 0.976\u20130.982. Paired against"
_CL_Q = "the rag control over all 500 rows, hybrid is **+0.040 \u00b1 0.031 (p 0.0153,"
_CL_O = "41 W / 21 L)** under the local judge and **+0.042 \u00b1 0.031 (p 0.0126,"
_CL_OWL = "42 W / 21 L)** under Opus. The cascade arm stays a wash under both"
_CL_CASC = "(+0.002 at p 1.0000, +0.010 at p 0.4576) and is deliberately **not**"
_CL_LOW = "promoted with it; cortex and rag1 stay far below the control (\u22120.380 and"
_CL_LOW2 = "\u22120.374 under Qwen, both \u22120.374 under Opus, all p 0.0001). The"
_CL_LEAK = "gold-answer leak check flags the same 25 rows under both judges."
_CL_COST = "Instrument cost and floor: **2,061** CLI judge calls (2,060 judged"
_CL_COST2 = "calls + 1 probe), **0** errors, 2.61 s per judged call, 5379.7 s wall,"
_CL_STAB_N = "and a `--stability-sample 60`"
_CL_STAB = "self-agreement of **0.9667** \u2014 a ~0.033 flip rate that every per-arm"
for _cid, _needle, _art, _val, _stated, _places in [
    ("rejudge-cl-rag-qwen", _CL_ACC_1, RL_ALL_SUM,
     _arm_metric("rag", "accuracy"), 0.690, 3),
    ("rejudge-cl-rag-opus", _CL_ACC_1, RL_ALL_OPUS_SUM,
     _arm_metric("rag", "accuracy"), 0.694, 3),
    ("rejudge-cl-hybrid-qwen", _CL_ACC_1, RL_ALL_SUM,
     _arm_metric("hybrid", "accuracy"), 0.730, 3),
    ("rejudge-cl-hybrid-opus", _CL_ACC_2, RL_ALL_OPUS_SUM,
     _arm_metric("hybrid", "accuracy"), 0.736, 3),
    ("rejudge-cl-cortex-qwen", _CL_ACC_2, RL_ALL_SUM,
     _arm_metric("cortex", "accuracy"), 0.310, 3),
    ("rejudge-cl-cortex-opus", _CL_ACC_2, RL_ALL_OPUS_SUM,
     _arm_metric("cortex", "accuracy"), 0.320, 3),
    ("rejudge-cl-rag1-qwen", _CL_ACC_2, RL_ALL_SUM,
     _arm_metric("rag1", "accuracy"), 0.316, 3),
    ("rejudge-cl-rag1-opus", _CL_ACC_2, RL_ALL_OPUS_SUM,
     _arm_metric("rag1", "accuracy"), 0.320, 3),
    ("rejudge-cl-max-transfer", _CL_XFER, RL_ALL_OPUS_SUM,
     _arm_metric("cortex", "delta"), 0.010, 3),
    ("rejudge-cl-agreement-low", _CL_XFER, RL_ALL_OPUS_SUM,
     _arm_metric("rag", "agreement"), 0.976, 3),
    ("rejudge-cl-agreement-high", _CL_XFER, RL_ALL_OPUS_SUM,
     _arm_metric("hybrid", "agreement"), 0.982, 3),
    ("rejudge-cl-qwen-delta", _CL_Q, RL_ALL_PAIRS,
     _arm_metric("hybrid", "delta_vs_control"), 0.040, 3),
    ("rejudge-cl-qwen-ci", _CL_Q, RL_ALL_PAIRS,
     _arm_metric("hybrid", "ci95_halfwidth"), 0.031, 3),
    ("rejudge-cl-qwen-p", _CL_Q, RL_ALL_PAIRS,
     _arm_metric("hybrid", "perm_p"), 0.0153, 4),
    ("rejudge-cl-qwen-wins", _CL_O, RL_ALL_PAIRS,
     _arm_metric("hybrid", "wins"), 41, 0),
    ("rejudge-cl-qwen-losses", _CL_O, RL_ALL_PAIRS,
     _arm_metric("hybrid", "losses"), 21, 0),
    ("rejudge-cl-opus-delta", _CL_O, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "delta_vs_control"), 0.042, 3),
    ("rejudge-cl-opus-ci", _CL_O, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "ci95_halfwidth"), 0.031, 3),
    ("rejudge-cl-opus-p", _CL_O, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "perm_p"), 0.0126, 4),
    ("rejudge-cl-opus-wins", _CL_OWL, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "wins"), 42, 0),
    ("rejudge-cl-opus-losses", _CL_OWL, RL_ALL_OPUS_PAIRS,
     _arm_metric("hybrid", "losses"), 21, 0),
    ("rejudge-cl-cascade-qwen", _CL_CASC, RL_ALL_PAIRS,
     _arm_metric("cascade", "delta_vs_control"), 0.002, 3),
    ("rejudge-cl-cascade-qwen-p", _CL_CASC, RL_ALL_PAIRS,
     _arm_metric("cascade", "perm_p"), 1.0000, 4),
    ("rejudge-cl-cascade-opus", _CL_CASC, RL_ALL_OPUS_PAIRS,
     _arm_metric("cascade", "delta_vs_control"), 0.010, 3),
    ("rejudge-cl-cascade-opus-p", _CL_CASC, RL_ALL_OPUS_PAIRS,
     _arm_metric("cascade", "perm_p"), 0.4576, 4),
    ("rejudge-cl-cortex-qwen-delta", _CL_LOW, RL_ALL_PAIRS,
     _arm_metric("cortex", "delta_vs_control"), -0.380, 3),
    ("rejudge-cl-rag1-qwen-delta", _CL_LOW2, RL_ALL_PAIRS,
     _arm_metric("rag1", "delta_vs_control"), -0.374, 3),
    ("rejudge-cl-cortex-opus-delta", _CL_LOW2, RL_ALL_OPUS_PAIRS,
     _arm_metric("cortex", "delta_vs_control"), -0.374, 3),
    ("rejudge-cl-rag1-opus-delta", _CL_LOW2, RL_ALL_OPUS_PAIRS,
     _arm_metric("rag1", "delta_vs_control"), -0.374, 3),
    ("rejudge-cl-cortex-opus-p", _CL_LOW2, RL_ALL_OPUS_PAIRS,
     _arm_metric("cortex", "perm_p"), 0.0001, 4),
    ("rejudge-cl-leaked-n", _CL_LEAK, RL_ALL_OPUS_SUM,
     lambda d: d["leak_check"]["n_leaked"], 25, 0),
    ("rejudge-cl-cli-calls", _CL_COST, RL_ALL_OPUS_SUM,
     lambda d: d["cli_calls"], 2061, 0),
    ("rejudge-cl-judged-calls", _CL_COST, RL_ALL_OPUS_SUM,
     lambda d: d["cli_calls"] - 1, 2060, 0),
    ("rejudge-cl-cli-errors", _CL_COST2, RL_ALL_OPUS_SUM,
     lambda d: d["cli_errors"], 0, 0),
    ("rejudge-cl-sec-per-call", _CL_COST2, RL_ALL_OPUS_SUM,
     lambda d: d["seconds_per_call"], 2.61, 2),
    ("rejudge-cl-sec-per-judged-call", _CL_COST2, RL_ALL_OPUS_SUM,
     lambda d: d["wall_seconds"] / (d["cli_calls"] - 1), 2.61, 2),
    ("rejudge-cl-wall", _CL_COST2, RL_ALL_OPUS_SUM,
     lambda d: d["wall_seconds"], 5379.7, 1),
    ("rejudge-cl-stability-pairs", _CL_STAB_N, RL_ALL_OPUS_SUM,
     lambda d: d["stability_sample"]["n_pairs"], 60, 0),
    ("rejudge-cl-stability-agreement", _CL_STAB, RL_ALL_OPUS_SUM,
     lambda d: d["stability_sample"]["agreement"], 0.9667, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))


# ── where the hybrid win comes from, per question type (2026-09-05) ──────
# The merge review of the re-judge found the promoted +0.040 / +0.042 is
# not spread evenly: one of the six types carries most of it under BOTH
# judges, and no doc said so. Every cell of the published table is COMPUTED
# from the judged rows here rather than read off the summaries' `types`
# blocks, because the load-bearing quantity is the NET row count (rows the
# hybrid arm wins minus rows the control wins), which no summary carries at
# all — the summaries hold per-arm per-type accuracies, whose difference
# would be a rounded restatement of a number computed elsewhere. Each judge
# reads its own file: the Qwen column off the source run's rows, the Opus
# column off the re-judge's, so neither can be edited to match the other.
RL_ALL_OPUS_ROWS = (RESULTS + "longmemeval-all-oracle-qwen-27b-"
                              "raglite-all-fresh.rejudge-opus5.jsonl")
_Q_KEYS = ("hybrid_correct", "rag_correct")
_O_KEYS = ("hybrid_correct_opus5", "rag_correct_opus5")
_TYPES = ("temporal-reasoning", "single-session-user",
          "single-session-assistant", "knowledge-update", "multi-session",
          "single-session-preference")


def _sel(rows: list[dict], qtype: str | None) -> list[dict]:
    return rows if qtype is None else [r for r in rows
                                       if r.get("question_type") == qtype]


def _net(qtype: str | None, keys: tuple[str, str]):
    """Net rows for one type: hybrid-only wins minus control-only wins."""
    hk, rk = keys
    return lambda rows: sum(int(bool(r[hk])) - int(bool(r[rk]))
                            for r in _sel(rows, qtype))


def _net_delta(qtype: str | None, keys: tuple[str, str]):
    """That net expressed as an accuracy delta over the type's questions."""
    return lambda rows: _net(qtype, keys)(rows) / len(_sel(rows, qtype))


def _type_n(qtype: str):
    return lambda rows: len(_sel(rows, qtype))


def _net_share(qtype: str, keys: tuple[str, str]):
    """The fraction of the whole run's net win that one type carries."""
    return lambda rows: _net(qtype, keys)(rows) / _net(None, keys)(rows)


def _net_lead(qtype: str, keys: tuple[str, str]):
    """How far the top type's net leads the best of the other five."""
    return lambda rows: _net(qtype, keys)(rows) / max(
        _net(t, keys)(rows) for t in _TYPES if t != qtype)


# evals/README.md — the per-type table itself, one row per question type
# plus the total, both judges' net counts and deltas in each row.
_TYPE_TABLE = [
    ("temporal-reasoning",
     "| `temporal-reasoning` | 133 | **+12** | **+0.0902** | **+13** | "
     "**+0.0977** |", 133, 12, 0.0902, 13, 0.0977),
    ("single-session-user",
     "| `single-session-user` | 70 | +3 | +0.0429 | +2 | +0.0286 |",
     70, 3, 0.0429, 2, 0.0286),
    ("single-session-assistant",
     "| `single-session-assistant` | 56 | +2 | +0.0357 | 0 | 0.0000 |",
     56, 2, 0.0357, 0, 0.0000),
    ("knowledge-update",
     "| `knowledge-update` | 78 | +2 | +0.0256 | +3 | +0.0385 |",
     78, 2, 0.0256, 3, 0.0385),
    ("multi-session",
     "| `multi-session` | 133 | +2 | +0.0150 | +3 | +0.0226 |",
     133, 2, 0.0150, 3, 0.0226),
    ("single-session-preference",
     "| `single-session-preference` | 30 | 0 | 0.0000 | −1 | −0.0333 |",
     30, 0, 0.0000, -1, -0.0333),
]
for _t, _needle, _n, _onet, _odelta, _qnet, _qdelta in _TYPE_TABLE:
    CLAIMS.append(Claim(
        id=f"rejudge-type-{_t}-n", doc=EVALS, needle=_needle,
        artifacts=(RL_ALL_OPUS_ROWS,), value=_type_n(_t), stated=_n,
        places=0))
    for _judge, _rows_art, _keys, _net_v, _delta_v in (
            ("opus", RL_ALL_OPUS_ROWS, _O_KEYS, _onet, _odelta),
            ("qwen", RL_ALL_ROWS, _Q_KEYS, _qnet, _qdelta)):
        CLAIMS.append(Claim(
            id=f"rejudge-type-{_t}-{_judge}-net", doc=EVALS, needle=_needle,
            artifacts=(_rows_art,), value=_net(_t, _keys), stated=_net_v,
            places=0))
        CLAIMS.append(Claim(
            id=f"rejudge-type-{_t}-{_judge}-delta", doc=EVALS,
            needle=_needle, artifacts=(_rows_art,),
            value=_net_delta(_t, _keys), stated=_delta_v, places=4))

_TYPE_TOTAL = ("| **all 500** | 500 | **+21** | **+0.0420** | **+20** | "
               "**+0.0400** |")
for _cid, _art, _val, _stated, _places in [
    ("rejudge-type-total-n", RL_ALL_OPUS_ROWS, len, 500, 0),
    ("rejudge-type-total-opus-net", RL_ALL_OPUS_ROWS, _net(None, _O_KEYS),
     21, 0),
    ("rejudge-type-total-opus-delta", RL_ALL_OPUS_ROWS,
     _net_delta(None, _O_KEYS), 0.0420, 4),
    ("rejudge-type-total-qwen-net", RL_ALL_ROWS, _net(None, _Q_KEYS), 20, 0),
    ("rejudge-type-total-qwen-delta", RL_ALL_ROWS, _net_delta(None, _Q_KEYS),
     0.0400, 4),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_TYPE_TOTAL, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))

# evals/README.md — the prose reading of that table.
_TYPE_SHARE_1 = ("`temporal-reasoning` is **0.27** of the benchmark and "
                 "carries **0.57** of")
_TYPE_SHARE_2 = ("the net win under Opus and **0.65** of it under Qwen "
                 "— four times the next")
_TR = "temporal-reasoning"
for _cid, _needle, _art, _val, _stated, _places in [
    ("rejudge-type-share-benchmark", _TYPE_SHARE_1, RL_ALL_OPUS_ROWS,
     lambda rows: _type_n(_TR)(rows) / len(rows), 0.27, 2),
    ("rejudge-type-share-opus", _TYPE_SHARE_1, RL_ALL_OPUS_ROWS,
     _net_share(_TR, _O_KEYS), 0.57, 2),
    ("rejudge-type-share-qwen", _TYPE_SHARE_2, RL_ALL_ROWS,
     _net_share(_TR, _Q_KEYS), 0.65, 2),
    ("rejudge-type-lead-opus", _TYPE_SHARE_2, RL_ALL_OPUS_ROWS,
     _net_lead(_TR, _O_KEYS), 4, 0),
    ("rejudge-type-lead-qwen", _TYPE_SHARE_2, RL_ALL_ROWS,
     _net_lead(_TR, _Q_KEYS), 4, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=EVALS, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))

CLAIMS.append(Claim(
    id="assist2-gate-prov", doc=EVALS,
    needle="arm on `single-session-assistant` from 0.054 to **0.536** says the prompt",
    artifacts=(AS_PROV2_SUM,), value=_type_arm(_SSA, "cortex"),
    stated=0.536, places=3))
CLAIMS.append(Claim(
    id="assist2-gate-base", doc=EVALS,
    needle="arm on `single-session-assistant` from 0.054 to **0.536** says the prompt",
    artifacts=(RL_ALL_SUM,), value=_type_arm(_SSA, "cortex"),
    stated=0.054, places=3))

# ── the CHANGELOG "Measured" bullet, now the clean run ───────────────────
_CL2_RECOVER = "arm on `single-session-assistant` goes from **0.054** to **0.536** with"
_CL2_PAIRED = "at `supersede` — paired **+0.482** and **+0.446**, both p < 0.0001, 27"
_CL2_KU = "0.731 provenance, → 0.718 naive; hybrid 0.897 → 0.897, → 0.910), so the"
_CL2_HEAD = "hybrid +0.024, 7 W / 3 L, p = 0.34). `single-session-preference` is the"
_CL2_SSP = "one type both variants hurt slightly on the fact-only arm (cortex 0.233"
_CL2_SSP2 = "→ 0.133 under both; n = 30). The `rag` control moved by 0.0000 with 0"
_MM2 = "`single-session-assistant` from 0.054 to 0.536 while the knowledge-update"
for _cid, _doc, _needle, _art, _val, _stated, _places in [
    ("assist2-cl-recover-base", CHANGELOG, _CL2_RECOVER, RL_ALL_SUM,
     _type_arm(_SSA, "cortex"), 0.054, 3),
    ("assist2-cl-recover-prov", CHANGELOG, _CL2_RECOVER, AS_PROV2_SUM,
     _type_arm(_SSA, "cortex"), 0.536, 3),
    ("assist2-cl-paired-prov-delta", CHANGELOG, _CL2_PAIRED,
     _as_cmp("prov2-vs-base", _SSA), _as_pair("cortex", "delta"), 0.482, 3),
    ("assist2-cl-paired-prov-p", CHANGELOG, _CL2_PAIRED,
     _as_cmp("prov2-vs-base", _SSA), _as_pair("cortex", "p"), 0.0, 4),
    ("assist2-cl-paired-prov-wins", CHANGELOG, _CL2_PAIRED,
     _as_cmp("prov2-vs-base", _SSA), _as_pair("cortex", "wins"), 27, 0),
    ("assist2-cl-paired-naive-delta", CHANGELOG, _CL2_PAIRED,
     _as_cmp("naive2-vs-base", _SSA), _as_pair("cortex", "delta"), 0.446, 3),
    ("assist2-cl-paired-naive-p", CHANGELOG, _CL2_PAIRED,
     _as_cmp("naive2-vs-base", _SSA), _as_pair("cortex", "p"), 0.0, 4),
    ("assist2-cl-ku-prov-cortex", CHANGELOG, _CL2_KU, AS_PROV2_SUM,
     _type_arm("knowledge-update", "cortex"), 0.731, 3),
    ("assist2-cl-ku-naive-cortex", CHANGELOG, _CL2_KU, AS_NAIVE2_SUM,
     _type_arm("knowledge-update", "cortex"), 0.718, 3),
    ("assist2-cl-ku-prov-hybrid", CHANGELOG, _CL2_KU, AS_PROV2_SUM,
     _type_arm("knowledge-update", "hybrid"), 0.897, 3),
    ("assist2-cl-ku-naive-hybrid", CHANGELOG, _CL2_KU, AS_NAIVE2_SUM,
     _type_arm("knowledge-update", "hybrid"), 0.910, 3),
    ("assist2-cl-head-hybrid-delta", CHANGELOG, _CL2_HEAD,
     _as_cmp("prov2-vs-naive2"), _as_pair("hybrid", "delta"), 0.024, 3),
    ("assist2-cl-head-hybrid-wins", CHANGELOG, _CL2_HEAD,
     _as_cmp("prov2-vs-naive2"), _as_pair("hybrid", "wins"), 7, 0),
    ("assist2-cl-head-hybrid-losses", CHANGELOG, _CL2_HEAD,
     _as_cmp("prov2-vs-naive2"), _as_pair("hybrid", "losses"), 3, 0),
    ("assist2-cl-head-hybrid-p", CHANGELOG, _CL2_HEAD,
     _as_cmp("prov2-vs-naive2"), _as_pair("hybrid", "p"), 0.34, 2),
    ("assist2-cl-ssp-base", CHANGELOG, _CL2_SSP, RL_ALL_SUM,
     _type_arm("single-session-preference", "cortex"), 0.233, 3),
    ("assist2-cl-ssp-prov", CHANGELOG, _CL2_SSP2, AS_PROV2_SUM,
     _type_arm("single-session-preference", "cortex"), 0.133, 3),
    ("assist2-cl-ssp-naive", CHANGELOG, _CL2_SSP2, AS_NAIVE2_SUM,
     _type_arm("single-session-preference", "cortex"), 0.133, 3),
    ("assist2-cl-rag-control", CHANGELOG, _CL2_SSP2,
     _as_cmp("prov2-vs-base"), _as_pair("rag", "delta"), 0.0, 4),
    ("assist2-mm-base", MEM_MODEL, _MM2, RL_ALL_SUM,
     _type_arm(_SSA, "cortex"), 0.054, 3),
    ("assist2-mm-prov", MEM_MODEL, _MM2, AS_PROV2_SUM,
     _type_arm(_SSA, "cortex"), 0.536, 3),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))


# ── the provenance-prompt ladder gate (2026-09-05) ────────────────────────
# The ship decision rests on this run, so every cell of the ladder table —
# in the CHANGELOG and again in evals/README.md — is pinned to the per-rung
# artifact it came from, both replicates included, plus the naive-RAG bar
# the threshold is derived from and the threshold verdict's own verdict
# fields. A rewritten row fails `test_claim_text_still_appears_in_its_doc`
# rather than quietly stopping guarding.
_PL = RESULTS + "%s-assistprompt-%s.json"
PL_QWEN_PRE = _PL % ("qwen-27b", "pre")
PL_QWEN_POST = _PL % ("qwen-27b", "post")
PL_E4B_PRE = _PL % ("e4b-v3", "pre")
PL_E4B_POST = _PL % ("e4b-v3", "post")
PL_E4B_PRE2 = _PL % ("e4b-v3", "pre-rep2")
PL_E4B_POST2 = _PL % ("e4b-v3", "post-rep2")
PL_NAIVE = RESULTS + "naive-rag.json"
PL_THRESH = RESULTS + "ladder-assistprompt-paired-verdict-threshold.json"

# Verbatim table rows. The CHANGELOG and evals/README render the same run
# with different arm labels and an extra artifact column, so each doc gets
# its own needle.
_CL_QP = "| `qwen-27b` | pre (shipped prompt) | 1.0 | 0.0 | 13.4 | 16 / 16 |"
_CL_QQ = ("| `qwen-27b` | post (provenance prompt, speaker rule v1) | 1.0 | "
          "0.0 | 14.2 | 16 / 16 |")
_CL_EP = "| `e4b-v3` | pre | 1.0 | **1.0** | **39.7** | 16 / 16 |"
_CL_EQ = "| `e4b-v3` | post (rule v1) | 1.0 | 0.1 | 14.8 | 19 / 18 |"
_CL_EP2 = "| `e4b-v3` | pre, replicate 2 | 1.0 | **1.0** | **39.7** | 16 / 16 |"
_CL_EQ2 = ("| `e4b-v3` | post (rule v1), replicate 2 | 1.0 | 0.1 | 14.8 | "
           "19 / 18 |")
_CL_BAR = ("gold 0.7, stale 0.3, 58.3 tokens/query, so the token budget is\n"
           "  **34.98**")
_CL_CLEAR = ("On the primary `qwen-27b` rung **every arm clears the ladder**")
_CL_GATE = "both arms: **FAIL**, on the `e4b-v3` *baseline* arm)"
_CL_NOREG = "`no_regression_gate` (did the post arm make anything worse: **PASS**)"

_EV_QP = ("| `qwen-27b` | pre | 1.0 | 0.0 | 13.4 | 16 / 16 | "
          "`qwen-27b-assistprompt-pre.json` |")
_EV_QQ = ("| `qwen-27b` | post (rule v1, superseded) | 1.0 | 0.0 | 14.2 | "
          "16 / 16 | `qwen-27b-assistprompt-post.json` |")
_EV_EP = ("| `e4b-v3` | pre | 1.0 | **1.0** | **39.7** | 16 / 16 | "
          "`e4b-v3-assistprompt-pre.json` |")
_EV_EQ = ("| `e4b-v3` | post (rule v1, superseded) | 1.0 | 0.1 | 14.8 | "
          "19 / 18 | `e4b-v3-assistprompt-post.json` |")
_EV_EP2 = ("| `e4b-v3` | pre, rep 2 | 1.0 | **1.0** | **39.7** | 16 / 16 | "
           "`e4b-v3-assistprompt-pre-rep2.json` |")
_EV_EQ2 = ("| `e4b-v3` | post (rule v1, superseded), rep 2 | 1.0 | 0.1 | "
           "14.8 | 19 / 18 | `e4b-v3-assistprompt-post-rep2.json` |")
_EV_BAR = "gold 0.7, stale 0.3, 58.3 tokens/query, so the token budget is **34.98**"
_EV_IDENT = "`tokens_per_query 13.4 \u2192 14.2`"
_EV_THRESH = ('`failed_checks: ["pre.stale_leak", "pre.tokens_per_query"]`)')


def _tally(field):
    return lambda d: d["consolidation"][field]


def _thr_rung(rung, field):
    return lambda d: float(d["rungs"][rung][field])


for _cid, _doc, _needle, _art, _val, _stated, _places in [
    # -- CHANGELOG table -------------------------------------------------
    ("prov-ladder-cl-qwen-pre-gold", CHANGELOG, _CL_QP, PL_QWEN_PRE,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("prov-ladder-cl-qwen-pre-stale", CHANGELOG, _CL_QP, PL_QWEN_PRE,
     lambda d: d["stale_leak"], 0.0, 1),
    ("prov-ladder-cl-qwen-pre-tokens", CHANGELOG, _CL_QP, PL_QWEN_PRE,
     lambda d: d["tokens_per_query"], 13.4, 1),
    ("prov-ladder-cl-qwen-pre-claims", CHANGELOG, _CL_QP, PL_QWEN_PRE,
     _tally("claims"), 16, 0),
    ("prov-ladder-cl-qwen-post-gold", CHANGELOG, _CL_QQ, PL_QWEN_POST,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("prov-ladder-cl-qwen-post-stale", CHANGELOG, _CL_QQ, PL_QWEN_POST,
     lambda d: d["stale_leak"], 0.0, 1),
    ("prov-ladder-cl-qwen-post-tokens", CHANGELOG, _CL_QQ, PL_QWEN_POST,
     lambda d: d["tokens_per_query"], 14.2, 1),
    ("prov-ladder-cl-qwen-post-claims", CHANGELOG, _CL_QQ, PL_QWEN_POST,
     _tally("claims"), 16, 0),
    ("prov-ladder-cl-e4b-pre-stale", CHANGELOG, _CL_EP, PL_E4B_PRE,
     lambda d: d["stale_leak"], 1.0, 1),
    ("prov-ladder-cl-e4b-pre-tokens", CHANGELOG, _CL_EP, PL_E4B_PRE,
     lambda d: d["tokens_per_query"], 39.7, 1),
    ("prov-ladder-cl-e4b-pre-claims", CHANGELOG, _CL_EP, PL_E4B_PRE,
     _tally("claims"), 16, 0),
    ("prov-ladder-cl-e4b-post-stale", CHANGELOG, _CL_EQ, PL_E4B_POST,
     lambda d: d["stale_leak"], 0.1, 1),
    ("prov-ladder-cl-e4b-post-tokens", CHANGELOG, _CL_EQ, PL_E4B_POST,
     lambda d: d["tokens_per_query"], 14.8, 1),
    ("prov-ladder-cl-e4b-post-claims", CHANGELOG, _CL_EQ, PL_E4B_POST,
     _tally("claims"), 19, 0),
    ("prov-ladder-cl-e4b-post-inserted", CHANGELOG, _CL_EQ, PL_E4B_POST,
     _tally("inserted"), 18, 0),
    ("prov-ladder-cl-e4b-pre2-stale", CHANGELOG, _CL_EP2, PL_E4B_PRE2,
     lambda d: d["stale_leak"], 1.0, 1),
    ("prov-ladder-cl-e4b-pre2-tokens", CHANGELOG, _CL_EP2, PL_E4B_PRE2,
     lambda d: d["tokens_per_query"], 39.7, 1),
    ("prov-ladder-cl-e4b-post2-stale", CHANGELOG, _CL_EQ2, PL_E4B_POST2,
     lambda d: d["stale_leak"], 0.1, 1),
    ("prov-ladder-cl-e4b-post2-tokens", CHANGELOG, _CL_EQ2, PL_E4B_POST2,
     lambda d: d["tokens_per_query"], 14.8, 1),
    ("prov-ladder-cl-e4b-post2-claims", CHANGELOG, _CL_EQ2, PL_E4B_POST2,
     _tally("claims"), 19, 0),
    # -- the naive bar the threshold is derived from ---------------------
    ("prov-ladder-cl-naive-gold", CHANGELOG, _CL_BAR, PL_NAIVE,
     lambda d: d["gold_recoverable"], 0.7, 1),
    ("prov-ladder-cl-naive-stale", CHANGELOG, _CL_BAR, PL_NAIVE,
     lambda d: d["stale_leak"], 0.3, 1),
    ("prov-ladder-cl-naive-tokens", CHANGELOG, _CL_BAR, PL_NAIVE,
     lambda d: d["tokens_per_query"], 58.3, 1),
    ("prov-ladder-cl-token-budget", CHANGELOG, _CL_BAR, PL_THRESH,
     lambda d: d["naive"]["token_budget"], 34.98, 2),
    # -- the threshold verdict's own verdict fields ----------------------
    ("prov-ladder-cl-qwen-cleared", CHANGELOG, _CL_CLEAR, PL_THRESH,
     _thr_rung("qwen-27b", "cleared"), 1, 0),
    ("prov-ladder-cl-e4b-pre-clears", CHANGELOG, _CL_GATE, PL_THRESH,
     _thr_rung("e4b-v3", "pre_clears"), 0, 0),
    ("prov-ladder-cl-gate-fail", CHANGELOG, _CL_GATE, PL_THRESH,
     lambda d: float(d["gate"] == "FAIL"), 1, 0),
    ("prov-ladder-cl-no-regression", CHANGELOG, _CL_NOREG, PL_THRESH,
     lambda d: float(d["no_regression_gate"] == "PASS"), 1, 0),
    # -- evals/README table ----------------------------------------------
    ("prov-ladder-ev-qwen-pre-tokens", EVALS, _EV_QP, PL_QWEN_PRE,
     lambda d: d["tokens_per_query"], 13.4, 1),
    ("prov-ladder-ev-qwen-pre-stale", EVALS, _EV_QP, PL_QWEN_PRE,
     lambda d: d["stale_leak"], 0.0, 1),
    ("prov-ladder-ev-qwen-post-tokens", EVALS, _EV_QQ, PL_QWEN_POST,
     lambda d: d["tokens_per_query"], 14.2, 1),
    ("prov-ladder-ev-qwen-post-gold", EVALS, _EV_QQ, PL_QWEN_POST,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("prov-ladder-ev-e4b-pre-stale", EVALS, _EV_EP, PL_E4B_PRE,
     lambda d: d["stale_leak"], 1.0, 1),
    ("prov-ladder-ev-e4b-pre-tokens", EVALS, _EV_EP, PL_E4B_PRE,
     lambda d: d["tokens_per_query"], 39.7, 1),
    ("prov-ladder-ev-e4b-post-stale", EVALS, _EV_EQ, PL_E4B_POST,
     lambda d: d["stale_leak"], 0.1, 1),
    ("prov-ladder-ev-e4b-post-tokens", EVALS, _EV_EQ, PL_E4B_POST,
     lambda d: d["tokens_per_query"], 14.8, 1),
    ("prov-ladder-ev-e4b-pre2-stale", EVALS, _EV_EP2, PL_E4B_PRE2,
     lambda d: d["stale_leak"], 1.0, 1),
    ("prov-ladder-ev-e4b-pre2-tokens", EVALS, _EV_EP2, PL_E4B_PRE2,
     lambda d: d["tokens_per_query"], 39.7, 1),
    ("prov-ladder-ev-e4b-post2-stale", EVALS, _EV_EQ2, PL_E4B_POST2,
     lambda d: d["stale_leak"], 0.1, 1),
    ("prov-ladder-ev-e4b-post2-claims", EVALS, _EV_EQ2, PL_E4B_POST2,
     _tally("claims"), 19, 0),
    ("prov-ladder-ev-token-budget", EVALS, _EV_BAR, PL_THRESH,
     lambda d: d["naive"]["token_budget"], 34.98, 2),
    ("prov-ladder-ev-naive-tokens", EVALS, _EV_BAR, PL_NAIVE,
     lambda d: d["tokens_per_query"], 58.3, 1),
    # The identity-mode verdict's sole difference, quoted in evals/README
    # as the reason that FAIL is not a finding about the prompt.
    ("prov-ladder-ev-ident-tokens-pre", EVALS, _EV_IDENT, PL_QWEN_PRE,
     lambda d: d["tokens_per_query"], 13.4, 1),
    ("prov-ladder-ev-ident-tokens-post", EVALS, _EV_IDENT, PL_QWEN_POST,
     lambda d: d["tokens_per_query"], 14.2, 1),
    ("prov-ladder-ev-thresh-pre-clears", EVALS, _EV_THRESH, PL_THRESH,
     _thr_rung("e4b-v3", "pre_clears"), 0, 0),
    ("prov-ladder-ev-thresh-post-clears", EVALS, _EV_THRESH, PL_THRESH,
     _thr_rung("e4b-v3", "post_clears"), 1, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))


# ── the rule-v2 re-gate (2026-09-05) ──────────────────────────────────────
# The prompt was rewritten by the same day's merge review AFTER the ladder
# gate had run, so every `post` row above measures text that is no longer
# shipped. `qwen-27b-assistprompt-post2.json` is the re-run on the shipped
# text and `…-post2-paired-verdict-threshold.json` its paired verdict; both
# tables publish the row, so both get pinned. Three things beyond the four
# cells are pinned because a reader cannot otherwise check them:
#   * the verdict's own `gate` / `no_regression_gate` / `failed_checks`,
#     which is the whole claim that the rewrite cost nothing;
#   * the `bench_env.dream.assistant_claims` stamp, present here for the
#     first time — a `Claim` expresses it fine as a 0/1 predicate, the same
#     shape the `gate == "FAIL"` rows above already use;
#   * its ABSENCE on the six earlier rung files, which the docs state
#     explicitly. A "the artifact does not carry X" sentence is as
#     falsifiable as a number and rots the same way.
PL_QWEN_POST2 = _PL % ("qwen-27b", "post2")
PL_THRESH2 = (RESULTS +
              "ladder-assistprompt-post2-paired-verdict-threshold.json")

_CL_QQ2 = ("| `qwen-27b` | post (provenance prompt, speaker rule v2 — the "
           "shipped text) | 1.0 | 0.0 | 13.4 | 16 / 16 |")
_EV_QQ2 = ("| `qwen-27b` | post (rule v2, the shipped text) | 1.0 | 0.0 | "
           "13.4 | 16 / 16 | `qwen-27b-assistprompt-post2.json` |")
_CL_V2_VERDICT = "`gate: PASS`, `no_regression_gate: PASS`, `failed_checks: []`"
_EV_V2_VERDICT = "`gate: PASS`, `no_regression_gate: PASS`, `cleared: true`"
_STAMP = '`bench_env.dream.assistant_claims: "contender"`'
_CL_NO_STAMP = "predates it and has no `bench_env` key at all"
_EV_NO_STAMP = "predates the stamp and carries **no `bench_env` key at all**"


def _stamped(policy):
    """1.0 when the artifact stamps that resolved dream policy, else 0.0."""
    return lambda d: float(
        d.get("bench_env", {}).get("dream", {}).get("assistant_claims")
        == policy)


def _has_bench_env(d):
    return float("bench_env" in d)


for _cid, _doc, _needle, _art, _val, _stated, _places in [
    # -- the four published cells of the post2 row, in both tables --------
    ("prov-regate-cl-gold", CHANGELOG, _CL_QQ2, PL_QWEN_POST2,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("prov-regate-cl-stale", CHANGELOG, _CL_QQ2, PL_QWEN_POST2,
     lambda d: d["stale_leak"], 0.0, 1),
    ("prov-regate-cl-tokens", CHANGELOG, _CL_QQ2, PL_QWEN_POST2,
     lambda d: d["tokens_per_query"], 13.4, 1),
    ("prov-regate-cl-claims", CHANGELOG, _CL_QQ2, PL_QWEN_POST2,
     _tally("claims"), 16, 0),
    ("prov-regate-cl-inserted", CHANGELOG, _CL_QQ2, PL_QWEN_POST2,
     _tally("inserted"), 16, 0),
    ("prov-regate-ev-gold", EVALS, _EV_QQ2, PL_QWEN_POST2,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("prov-regate-ev-stale", EVALS, _EV_QQ2, PL_QWEN_POST2,
     lambda d: d["stale_leak"], 0.0, 1),
    ("prov-regate-ev-tokens", EVALS, _EV_QQ2, PL_QWEN_POST2,
     lambda d: d["tokens_per_query"], 13.4, 1),
    ("prov-regate-ev-claims", EVALS, _EV_QQ2, PL_QWEN_POST2,
     _tally("claims"), 16, 0),
    ("prov-regate-ev-inserted", EVALS, _EV_QQ2, PL_QWEN_POST2,
     _tally("inserted"), 16, 0),
    # -- the re-gate verdict's own fields --------------------------------
    ("prov-regate-cl-gate", CHANGELOG, _CL_V2_VERDICT, PL_THRESH2,
     lambda d: float(d["gate"] == "PASS"), 1, 0),
    ("prov-regate-cl-no-regression", CHANGELOG, _CL_V2_VERDICT, PL_THRESH2,
     lambda d: float(d["no_regression_gate"] == "PASS"), 1, 0),
    ("prov-regate-cl-failed-checks", CHANGELOG, _CL_V2_VERDICT, PL_THRESH2,
     lambda d: float(len(d["rungs"]["qwen-27b"]["failed_checks"])), 0, 0),
    ("prov-regate-ev-gate", EVALS, _EV_V2_VERDICT, PL_THRESH2,
     lambda d: float(d["gate"] == "PASS"), 1, 0),
    ("prov-regate-ev-no-regression", EVALS, _EV_V2_VERDICT, PL_THRESH2,
     lambda d: float(d["no_regression_gate"] == "PASS"), 1, 0),
    ("prov-regate-ev-cleared", EVALS, _EV_V2_VERDICT, PL_THRESH2,
     _thr_rung("qwen-27b", "cleared"), 1, 0),
    ("prov-regate-ev-no-differences", EVALS, _EV_V2_VERDICT, PL_THRESH2,
     lambda d: float(len(d["rungs"]["qwen-27b"]["differences"])), 0, 0),
    # The CHANGELOG's "every arm clears the ladder" now spans both
    # verdicts, so it is pinned to both.
    ("prov-regate-cl-qwen-cleared", CHANGELOG, _CL_CLEAR, PL_THRESH2,
     _thr_rung("qwen-27b", "cleared"), 1, 0),
    # -- the bench_env stamp, present for the first time ------------------
    ("prov-regate-cl-stamp", CHANGELOG, _STAMP, PL_QWEN_POST2,
     _stamped("contender"), 1, 0),
    ("prov-regate-ev-stamp", EVALS, _STAMP, PL_QWEN_POST2,
     _stamped("contender"), 1, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))

# ...and absent on every earlier rung file of this tag, which is why the
# docs tell a reader to date those runs instead of reading them.
for _rung, _arm in (("qwen-27b", "pre"), ("qwen-27b", "post"),
                    ("e4b-v3", "pre"), ("e4b-v3", "post"),
                    ("e4b-v3", "pre-rep2"), ("e4b-v3", "post-rep2")):
    for _doc, _needle, _slug in ((CHANGELOG, _CL_NO_STAMP, "cl"),
                                 (EVALS, _EV_NO_STAMP, "ev")):
        CLAIMS.append(Claim(
            id=f"prov-regate-{_slug}-no-stamp-{_rung}-{_arm}", doc=_doc,
            needle=_needle, artifacts=(_PL % (_rung, _arm),),
            value=_has_bench_env, stated=0, places=0))


# ── the shim prompt's own ladder gate (2026-09-05) ───────────────────────
#
# The daemon-side provenance prompt shipped earlier the same day, but an
# install whose primary extractor is the Claude CLI shim never saw it:
# `--system-prompt-file` REPLACES the shipped prefix. `sonnet_extractor_v4.md`
# closes that, and this is the gate the default flip rests on. Two replicates
# per arm, because the rung is a CLI-served model and is not
# bit-reproducible — the replicates are what license the "inside the noise"
# reading of the token move, so they are pinned like any other published
# number.
SP_PRE = RESULTS + "opus-5-shimprompt-pre.json"
SP_POST = RESULTS + "opus-5-shimprompt-post.json"
SP_PRE2 = RESULTS + "opus-5-shimprompt-pre-rep2.json"
SP_POST2 = RESULTS + "opus-5-shimprompt-post-rep2.json"
SP_THRESH = RESULTS + "ladder-shimprompt-paired-verdict-threshold.json"

_SP_ROW_PRE = ("| pre | v2 | 1.0 | 0.0 | 15.2 | 16 / 16 | "
               "`opus-5-shimprompt-pre.json` |")
_SP_ROW_POST = ("| post | v4 | 1.0 | 0.0 | 16.1 | 16 / 16 | "
                "`opus-5-shimprompt-post.json` |")
_SP_ROW_PRE2 = ("| pre, rep 2 | v2 | 1.0 | 0.0 | 14.0 | 16 / 16 | "
                "`opus-5-shimprompt-pre-rep2.json` |")
_SP_ROW_POST2 = ("| post, rep 2 | v4 | 1.0 | 0.0 | 14.8 | 16 / 16 | "
                 "`opus-5-shimprompt-post-rep2.json` |")
_SP_GATE = '`no_regression_gate: PASS`, `rungs["opus-5"].cleared: true`,'
_SP_SPREAD = "*same prompt* spanning 14.0–15.2 (pre) and 14.8–16.1 (post)"
_SP_CL_TALLY = "consolidation tally (26 pulled, 16 claims, 16 inserted, 0 superseded)."
_SP_CL_NOISE = "noise**: the same prompt spans 14.0-15.2 (pre) and 14.8-16.1 (post)"


def _sp_tally(key):
    return lambda d: d["consolidation"][key]


for _cid, _doc, _needle, _art, _val, _stated, _places in [
    # the four ladder rows, each cell against its own run file
    ("shimprompt-pre-gold", EVALS, _SP_ROW_PRE, SP_PRE,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("shimprompt-pre-stale", EVALS, _SP_ROW_PRE, SP_PRE,
     lambda d: d["stale_leak"], 0.0, 1),
    ("shimprompt-pre-tokens", EVALS, _SP_ROW_PRE, SP_PRE,
     lambda d: d["tokens_per_query"], 15.2, 1),
    ("shimprompt-pre-claims", EVALS, _SP_ROW_PRE, SP_PRE,
     _sp_tally("claims"), 16, 0),
    ("shimprompt-post-gold", EVALS, _SP_ROW_POST, SP_POST,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("shimprompt-post-stale", EVALS, _SP_ROW_POST, SP_POST,
     lambda d: d["stale_leak"], 0.0, 1),
    ("shimprompt-post-tokens", EVALS, _SP_ROW_POST, SP_POST,
     lambda d: d["tokens_per_query"], 16.1, 1),
    ("shimprompt-post-claims", EVALS, _SP_ROW_POST, SP_POST,
     _sp_tally("claims"), 16, 0),
    ("shimprompt-pre2-gold", EVALS, _SP_ROW_PRE2, SP_PRE2,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("shimprompt-pre2-stale", EVALS, _SP_ROW_PRE2, SP_PRE2,
     lambda d: d["stale_leak"], 0.0, 1),
    ("shimprompt-pre2-tokens", EVALS, _SP_ROW_PRE2, SP_PRE2,
     lambda d: d["tokens_per_query"], 14.0, 1),
    ("shimprompt-post2-gold", EVALS, _SP_ROW_POST2, SP_POST2,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("shimprompt-post2-stale", EVALS, _SP_ROW_POST2, SP_POST2,
     lambda d: d["stale_leak"], 0.0, 1),
    ("shimprompt-post2-tokens", EVALS, _SP_ROW_POST2, SP_POST2,
     lambda d: d["tokens_per_query"], 14.8, 1),
    # the verdict itself — the thing the default flip rests on
    ("shimprompt-thresh-cleared", EVALS, _SP_GATE, SP_THRESH,
     _thr_rung("opus-5", "cleared"), 1, 0),
    ("shimprompt-thresh-pre-clears", EVALS, _SP_GATE, SP_THRESH,
     _thr_rung("opus-5", "pre_clears"), 1, 0),
    ("shimprompt-thresh-post-clears", EVALS, _SP_GATE, SP_THRESH,
     _thr_rung("opus-5", "post_clears"), 1, 0),
    ("shimprompt-thresh-no-regression", EVALS, _SP_GATE, SP_THRESH,
     _thr_rung("opus-5", "no_regression"), 1, 0),
    ("shimprompt-budget", EVALS, _SP_ROW_PRE, SP_THRESH,
     lambda d: d["naive"]["token_budget"], 34.98, 2),
    # the replicate spread, which is what licenses "inside the noise"
    ("shimprompt-spread-pre-lo", EVALS, _SP_SPREAD, SP_PRE2,
     lambda d: d["tokens_per_query"], 14.0, 1),
    ("shimprompt-spread-pre-hi", EVALS, _SP_SPREAD, SP_PRE,
     lambda d: d["tokens_per_query"], 15.2, 1),
    ("shimprompt-spread-post-lo", EVALS, _SP_SPREAD, SP_POST2,
     lambda d: d["tokens_per_query"], 14.8, 1),
    ("shimprompt-spread-post-hi", EVALS, _SP_SPREAD, SP_POST,
     lambda d: d["tokens_per_query"], 16.1, 1),
    # the CHANGELOG restates the tally and the spread
    ("shimprompt-cl-pulled", CHANGELOG, _SP_CL_TALLY, SP_POST,
     _sp_tally("pulled"), 26, 0),
    ("shimprompt-cl-claims", CHANGELOG, _SP_CL_TALLY, SP_POST,
     _sp_tally("claims"), 16, 0),
    ("shimprompt-cl-inserted", CHANGELOG, _SP_CL_TALLY, SP_POST,
     _sp_tally("inserted"), 16, 0),
    ("shimprompt-cl-superseded", CHANGELOG, _SP_CL_TALLY, SP_POST,
     _sp_tally("superseded"), 0, 0),
    ("shimprompt-cl-noise-pre-lo", CHANGELOG, _SP_CL_NOISE, SP_PRE2,
     lambda d: d["tokens_per_query"], 14.0, 1),
    ("shimprompt-cl-noise-post-hi", CHANGELOG, _SP_CL_NOISE, SP_POST,
     lambda d: d["tokens_per_query"], 16.1, 1),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))


# ── the same gate, re-run under speaker rule v2 (2026-09-05) ─────────────
#
# `sonnet_extractor_v4.md` is GENERATED from `_ASSISTANT_SPEAKER_RULE`, so
# the same day's rule rewrite changed the file the shim is launched with and
# the gate above stopped describing it. Only the POST arm was re-run (the v2
# pre comparator carries none of the assistant blocks, so the rewrite cannot
# reach it), which is why the verdict names a `post2` arm.
#
# One published statement deliberately does NOT reappear below: "an
# identical consolidation tally every time". It is true of the four rule-v1
# runs and false under rule v2, whose second replicate returned 17 claims —
# and inserted all 17. What is pinned instead is that claim count and its
# insert count, so the docs cannot quietly restate the stronger version.
SP2_POST = RESULTS + "opus-5-shimprompt-post2.json"
SP2_POST2 = RESULTS + "opus-5-shimprompt-post2-rep2.json"
SP2_THRESH = RESULTS + "ladder-shimprompt-rule2-paired-verdict-threshold.json"

_SP2_ROW_PRE = ("| pre | v2 | none | 1.0 | 0.0 | 15.2 | 16 / 16 | "
                "`opus-5-shimprompt-pre.json` |")
_SP2_ROW_PRE2 = ("| pre, rep 2 | v2 | none | 1.0 | 0.0 | 14.0 | 16 / 16 | "
                 "`opus-5-shimprompt-pre-rep2.json` |")
_SP2_ROW_POST = ("| post2 | v4 | v2 | 1.0 | 0.0 | 15.5 | 16 / 16 | "
                 "`opus-5-shimprompt-post2.json` |")
_SP2_ROW_POST2 = ("| post2, rep 2 | v4 | v2 | 1.0 | 0.0 | 14.8 | 17 / 17 | "
                  "`opus-5-shimprompt-post2-rep2.json` |")
_SP2_GATE = ('`gate: PASS`, `no_regression_gate: PASS`, '
             '`rungs["opus-5"].cleared: true`')
_SP2_TALLY = ("rule v2 the second replicate returned **17 claims and "
              "inserted all 17**")
_SP2_SPREAD = ("replicates the post2 arm spans 14.8–15.5 against the "
               "pre arm's 14.0–15.2:")
_SP2_DIFF = "`differences` block reports `tokens_per_query 15.2 → 15.5`"
_SP2_BUDGET = "45% of the same 34.98 token budget"
_SP2_CL_TOK = ("tokens/query 15.5 and 14.8 against the pre arm's 15.2 and "
               "14.0 — still")
_SP2_CL_TALLY = "second replicate returned 17 claims and inserted all"


for _cid, _doc, _needle, _art, _val, _stated, _places in [
    # the re-gate table, cell by cell against its own run file
    ("shim2-pre-gold", EVALS, _SP2_ROW_PRE, SP_PRE,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("shim2-pre-stale", EVALS, _SP2_ROW_PRE, SP_PRE,
     lambda d: d["stale_leak"], 0.0, 1),
    ("shim2-pre-tokens", EVALS, _SP2_ROW_PRE, SP_PRE,
     lambda d: d["tokens_per_query"], 15.2, 1),
    ("shim2-pre2-gold", EVALS, _SP2_ROW_PRE2, SP_PRE2,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("shim2-pre2-stale", EVALS, _SP2_ROW_PRE2, SP_PRE2,
     lambda d: d["stale_leak"], 0.0, 1),
    ("shim2-pre2-tokens", EVALS, _SP2_ROW_PRE2, SP_PRE2,
     lambda d: d["tokens_per_query"], 14.0, 1),
    ("shim2-post-gold", EVALS, _SP2_ROW_POST, SP2_POST,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("shim2-post-stale", EVALS, _SP2_ROW_POST, SP2_POST,
     lambda d: d["stale_leak"], 0.0, 1),
    ("shim2-post-tokens", EVALS, _SP2_ROW_POST, SP2_POST,
     lambda d: d["tokens_per_query"], 15.5, 1),
    ("shim2-post-claims", EVALS, _SP2_ROW_POST, SP2_POST,
     _sp_tally("claims"), 16, 0),
    ("shim2-post-inserted", EVALS, _SP2_ROW_POST, SP2_POST,
     _sp_tally("inserted"), 16, 0),
    ("shim2-post2-gold", EVALS, _SP2_ROW_POST2, SP2_POST2,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("shim2-post2-stale", EVALS, _SP2_ROW_POST2, SP2_POST2,
     lambda d: d["stale_leak"], 0.0, 1),
    ("shim2-post2-tokens", EVALS, _SP2_ROW_POST2, SP2_POST2,
     lambda d: d["tokens_per_query"], 14.8, 1),
    ("shim2-post2-claims", EVALS, _SP2_ROW_POST2, SP2_POST2,
     _sp_tally("claims"), 17, 0),
    ("shim2-post2-inserted", EVALS, _SP2_ROW_POST2, SP2_POST2,
     _sp_tally("inserted"), 17, 0),
    # the rule-v2 verdict — what the default flip now rests on
    ("shim2-thresh-cleared", EVALS, _SP2_GATE, SP2_THRESH,
     _thr_rung("opus-5", "cleared"), 1, 0),
    ("shim2-thresh-pre-clears", EVALS, _SP2_GATE, SP2_THRESH,
     _thr_rung("opus-5", "pre_clears"), 1, 0),
    ("shim2-thresh-post-clears", EVALS, _SP2_GATE, SP2_THRESH,
     _thr_rung("opus-5", "post_clears"), 1, 0),
    ("shim2-thresh-no-regression", EVALS, _SP2_GATE, SP2_THRESH,
     _thr_rung("opus-5", "no_regression"), 1, 0),
    ("shim2-budget", EVALS, _SP2_BUDGET, SP2_THRESH,
     lambda d: d["naive"]["token_budget"], 34.98, 2),
    # the tally sentence, which is the one claim that did NOT carry over
    ("shim2-tally-claims", EVALS, _SP2_TALLY, SP2_POST2,
     _sp_tally("claims"), 17, 0),
    ("shim2-tally-inserted", EVALS, _SP2_TALLY, SP2_POST2,
     _sp_tally("inserted"), 17, 0),
    # the replicate spread that licenses "inside the noise", and the
    # verdict's own reported move
    ("shim2-spread-post-lo", EVALS, _SP2_SPREAD, SP2_POST2,
     lambda d: d["tokens_per_query"], 14.8, 1),
    ("shim2-spread-post-hi", EVALS, _SP2_SPREAD, SP2_POST,
     lambda d: d["tokens_per_query"], 15.5, 1),
    ("shim2-spread-pre-lo", EVALS, _SP2_SPREAD, SP_PRE2,
     lambda d: d["tokens_per_query"], 14.0, 1),
    ("shim2-spread-pre-hi", EVALS, _SP2_SPREAD, SP_PRE,
     lambda d: d["tokens_per_query"], 15.2, 1),
    ("shim2-diff-pre", EVALS, _SP2_DIFF, SP_PRE,
     lambda d: d["tokens_per_query"], 15.2, 1),
    ("shim2-diff-post", EVALS, _SP2_DIFF, SP2_POST,
     lambda d: d["tokens_per_query"], 15.5, 1),
    # the CHANGELOG restates the four token figures and the tally move
    ("shim2-cl-tok-post", CHANGELOG, _SP2_CL_TOK, SP2_POST,
     lambda d: d["tokens_per_query"], 15.5, 1),
    ("shim2-cl-tok-post2", CHANGELOG, _SP2_CL_TOK, SP2_POST2,
     lambda d: d["tokens_per_query"], 14.8, 1),
    ("shim2-cl-tok-pre", CHANGELOG, _SP2_CL_TOK, SP_PRE,
     lambda d: d["tokens_per_query"], 15.2, 1),
    ("shim2-cl-tok-pre2", CHANGELOG, _SP2_CL_TOK, SP_PRE2,
     lambda d: d["tokens_per_query"], 14.0, 1),
    ("shim2-cl-tally-claims", CHANGELOG, _SP2_CL_TALLY, SP2_POST2,
     _sp_tally("claims"), 17, 0),
    ("shim2-cl-tally-inserted", CHANGELOG, _SP2_CL_TALLY, SP2_POST2,
     _sp_tally("inserted"), 17, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))


# ── the shim launchers must cite the gate that validated their default ────
#
# Review finding, 2026-09-05. `ops/install-shim-autostart.ps1` and its `.sh`
# sibling flipped `--prompt-file` to `sonnet_extractor_v4.md` and justified
# the flip in a header comment — naming the rule-v1 verdict and its token
# range, both of which the same day's re-gate superseded. An `ops/` comment
# is where an operator reads why a default is what it is, and nothing was
# checking it, so it drifted the moment the re-gate landed.
#
# The `Claim` rows below pin the quoted range to the four runs of the
# CURRENT gate; the test after them pins the artifact the comment names.
SHIM_LAUNCH_PS1 = "ops/install-shim-autostart.ps1"
SHIM_LAUNCH_SH = "ops/install-shim-autostart.sh"

# The rule-v2 gate is four runs: an unchanged `pre` pair and the re-run
# `post2` pair. The verdict itself names only one file per arm, so the
# replicates have to be listed here for the range to mean anything.
SHIM_GATE_RUNS = (SP_PRE, SP_PRE2, SP2_POST, SP2_POST2)
# Since 2026-09-07 the launchers default to v5 and the comment quotes the
# v2 -> v4 range in its historical role, in a clause that names the arms.
_SHIM_TOKENS = "(v2 vs v4, tokens 14.0-15.5 across both arms)"

# The v5 gate (2026-09-07): v4 pre pair, v5 post pair, same rung. This is
# the range the default now rests on.
SP5_PRE = RESULTS + "opus-5-shimv5-pre.json"
SP5_PRE2 = RESULTS + "opus-5-shimv5-pre-rep2.json"
SP5_POST = RESULTS + "opus-5-shimv5-post.json"
SP5_POST2 = RESULTS + "opus-5-shimv5-post-rep2.json"
SP5_THRESH = RESULTS + "ladder-shimv5-paired-verdict-threshold.json"
SHIM5_GATE_RUNS = (SP5_PRE, SP5_PRE2, SP5_POST, SP5_POST2)
_SHIM5_TOKENS = "tokens 14.1-15.7"
# The launcher comments also publish the quality line for the v5 gate.
_SHIM5_QUALITY = "gold 1.0, stale 0.0 and 16/16 claims on every run"


def _tok_min(*runs):
    return min(r["tokens_per_query"] for r in runs)


def _tok_max(*runs):
    return max(r["tokens_per_query"] for r in runs)


for _doc, _slug in ((SHIM_LAUNCH_PS1, "ps1"), (SHIM_LAUNCH_SH, "sh")):
    CLAIMS.append(Claim(
        id=f"shim-launcher-{_slug}-tok-lo", doc=_doc, needle=_SHIM_TOKENS,
        artifacts=SHIM_GATE_RUNS, value=_tok_min, stated=14.0, places=1))
    CLAIMS.append(Claim(
        id=f"shim-launcher-{_slug}-tok-hi", doc=_doc, needle=_SHIM_TOKENS,
        artifacts=SHIM_GATE_RUNS, value=_tok_max, stated=15.5, places=1))

for _doc, _slug in ((SHIM_LAUNCH_PS1, "ps1"), (SHIM_LAUNCH_SH, "sh")):
    CLAIMS.append(Claim(
        id=f"shim5-launcher-{_slug}-tok-lo", doc=_doc, needle=_SHIM5_TOKENS,
        artifacts=SHIM5_GATE_RUNS, value=_tok_min, stated=14.1, places=1))
    CLAIMS.append(Claim(
        id=f"shim5-launcher-{_slug}-tok-hi", doc=_doc, needle=_SHIM5_TOKENS,
        artifacts=SHIM5_GATE_RUNS, value=_tok_max, stated=15.7, places=1))
    # "on every run" = the worst run: min gold, max stale, min AND max claims
    for _cid, _val, _stated in [
        ("gold-lo", lambda *r: min(x["gold_recoverable"] for x in r), 1.0),
        ("stale-hi", lambda *r: max(x["stale_leak"] for x in r), 0.0),
        ("claims-lo", lambda *r: min(x["consolidation"]["claims"] for x in r), 16),
        ("claims-hi", lambda *r: max(x["consolidation"]["claims"] for x in r), 16),
        ("inserted-lo", lambda *r: min(x["consolidation"]["inserted"] for x in r), 16),
        ("inserted-hi", lambda *r: max(x["consolidation"]["inserted"] for x in r), 16),
    ]:
        CLAIMS.append(Claim(
            id=f"shim5-launcher-{_slug}-{_cid}", doc=_doc, needle=_SHIM5_QUALITY,
            artifacts=SHIM5_GATE_RUNS, value=_val, stated=_stated,
            places=1 if isinstance(_stated, float) else 0))


def test_the_shim_launchers_cite_the_gate_that_validated_their_default():
    """Every ladder verdict an `ops/` launcher names must be committed, and
    the one it rests its default on must be the CURRENT gate.

    The rule-v1 verdict stays in the tree — a superseded number keeps its
    evidence — and the comment is allowed to name it, but only in its
    retired role: as a bare filename beside the word "superseded", never as
    the `evals/results/...` path the operator is pointed at.
    """
    import re

    tracked = _tracked()
    for rel in (SHIM_LAUNCH_PS1, SHIM_LAUNCH_SH):
        text = _read_doc(rel)
        named = set(re.findall(r"evals/results/[\w.-]+\.json", text))
        assert named, f"{rel} names no verdict artifact at all"
        missing = sorted(a for a in named if a not in tracked)
        assert missing == [], (
            f"{rel} cites uncommitted evidence: {missing} — a reader "
            "following the comment finds nothing.")
        assert SP5_THRESH in named, (
            f"{rel} does not point at {SP5_THRESH}, the gate its default "
            "rests on (v4 vs v5, 2026-09-07)")
        assert SP2_THRESH in named, (
            f"{rel} does not point at {SP2_THRESH}, the v2 -> v4 gate the "
            "assistant-facts blocks rest on")
        assert SP_THRESH not in named, (
            f"{rel} still points at {SP_THRESH}, which the rule-v2 re-gate "
            "superseded — the operator reading it would check the wrong run")
        if SP_THRESH.split("/")[-1] in text:
            assert "superseded" in text, (
                f"{rel} names the rule-v1 verdict without saying it is "
                "superseded — retire the number where a reader meets it")


# ── the shim prompt re-cut on invented names (2026-09-07) ─────────────────
#
# v5 = v4 with the v2 body's two pre-rule examples re-cut on the v12 base's
# invented names. Same rung, same shape of gate, two replicates per arm; the
# replicates license the "inside the noise" reading and are pinned like any
# other published number. The README also publishes the identical tally,
# which is TRUE of these four runs (unlike the rule-v2 re-gate), so it is
# pinned per cell rather than left as prose.
_SP5_ROW_PRE = ("| pre | v4 | 1.0 | 0.0 | 15.7 | 16 / 16 | "
                "`opus-5-shimv5-pre.json` |")
_SP5_ROW_PRE2 = ("| pre, rep 2 | v4 | 1.0 | 0.0 | 14.1 | 16 / 16 | "
                 "`opus-5-shimv5-pre-rep2.json` |")
_SP5_ROW_POST = ("| post | v5 | 1.0 | 0.0 | 14.3 | 16 / 16 | "
                 "`opus-5-shimv5-post.json` |")
_SP5_ROW_POST2 = ("| post, rep 2 | v5 | 1.0 | 0.0 | 14.5 | 16 / 16 | "
                  "`opus-5-shimv5-post-rep2.json` |")
_SP5_GATE = ('`ladder-shimv5-paired-verdict-threshold.json` reads `gate: PASS`,')
_SP5_TALLY = "(26 pulled, 16 claims, 16 inserted, 0 superseded) on all four runs"
_SP5_DIFF = "reports `tokens_per_query 15.7 → 14.3`; across replicates the pre arm spans"
_SP5_SPREAD = "14.1–15.7 and the post arm 14.3–14.5, so the ranges overlap and the post"
_SP5_BUDGET = "difference. All four runs sit under 45% of the same 34.98 token budget."
_SP5_CL_TOK = "four runs; tokens/query 14.3 and 14.5 against the pre arm's 15.7 and"
_SP5_CL_TALLY = "identical tally (26 pulled, 16 claims, 16 inserted, 0 superseded) on all"
_SP5_CL_TOK2 = "14.1 — the post arm sits inside the pre arm's own spread, so nothing is"

for _cid, _doc, _needle, _art, _val, _stated, _places in [
    # the table, cell by cell against its own run file
    ("shim5-pre-gold", EVALS, _SP5_ROW_PRE, SP5_PRE,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("shim5-pre-stale", EVALS, _SP5_ROW_PRE, SP5_PRE,
     lambda d: d["stale_leak"], 0.0, 1),
    ("shim5-pre-tokens", EVALS, _SP5_ROW_PRE, SP5_PRE,
     lambda d: d["tokens_per_query"], 15.7, 1),
    ("shim5-pre-claims", EVALS, _SP5_ROW_PRE, SP5_PRE,
     _sp_tally("claims"), 16, 0),
    ("shim5-pre-inserted", EVALS, _SP5_ROW_PRE, SP5_PRE,
     _sp_tally("inserted"), 16, 0),
    ("shim5-pre2-gold", EVALS, _SP5_ROW_PRE2, SP5_PRE2,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("shim5-pre2-stale", EVALS, _SP5_ROW_PRE2, SP5_PRE2,
     lambda d: d["stale_leak"], 0.0, 1),
    ("shim5-pre2-tokens", EVALS, _SP5_ROW_PRE2, SP5_PRE2,
     lambda d: d["tokens_per_query"], 14.1, 1),
    ("shim5-pre2-claims", EVALS, _SP5_ROW_PRE2, SP5_PRE2,
     _sp_tally("claims"), 16, 0),
    ("shim5-pre2-inserted", EVALS, _SP5_ROW_PRE2, SP5_PRE2,
     _sp_tally("inserted"), 16, 0),
    ("shim5-post-gold", EVALS, _SP5_ROW_POST, SP5_POST,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("shim5-post-stale", EVALS, _SP5_ROW_POST, SP5_POST,
     lambda d: d["stale_leak"], 0.0, 1),
    ("shim5-post-tokens", EVALS, _SP5_ROW_POST, SP5_POST,
     lambda d: d["tokens_per_query"], 14.3, 1),
    ("shim5-post-claims", EVALS, _SP5_ROW_POST, SP5_POST,
     _sp_tally("claims"), 16, 0),
    ("shim5-post-inserted", EVALS, _SP5_ROW_POST, SP5_POST,
     _sp_tally("inserted"), 16, 0),
    ("shim5-post2-gold", EVALS, _SP5_ROW_POST2, SP5_POST2,
     lambda d: d["gold_recoverable"], 1.0, 1),
    ("shim5-post2-stale", EVALS, _SP5_ROW_POST2, SP5_POST2,
     lambda d: d["stale_leak"], 0.0, 1),
    ("shim5-post2-tokens", EVALS, _SP5_ROW_POST2, SP5_POST2,
     lambda d: d["tokens_per_query"], 14.5, 1),
    ("shim5-post2-claims", EVALS, _SP5_ROW_POST2, SP5_POST2,
     _sp_tally("claims"), 16, 0),
    ("shim5-post2-inserted", EVALS, _SP5_ROW_POST2, SP5_POST2,
     _sp_tally("inserted"), 16, 0),
    # the verdict — what the default now rests on
    ("shim5-thresh-cleared", EVALS, _SP5_GATE, SP5_THRESH,
     _thr_rung("opus-5", "cleared"), 1, 0),
    ("shim5-thresh-pre-clears", EVALS, _SP5_GATE, SP5_THRESH,
     _thr_rung("opus-5", "pre_clears"), 1, 0),
    ("shim5-thresh-post-clears", EVALS, _SP5_GATE, SP5_THRESH,
     _thr_rung("opus-5", "post_clears"), 1, 0),
    ("shim5-thresh-no-regression", EVALS, _SP5_GATE, SP5_THRESH,
     _thr_rung("opus-5", "no_regression"), 1, 0),
    ("shim5-budget", EVALS, _SP5_BUDGET, SP5_THRESH,
     lambda d: d["naive"]["token_budget"], 34.98, 2),
    # the identical tally, true of all four runs this time
    *[(f"shim5-tally-{_k}-{_i}", EVALS, _SP5_TALLY, _run, _sp_tally(_k), _n, 0)
      for _i, _run in enumerate(SHIM5_GATE_RUNS)
      for _k, _n in (("pulled", 26), ("claims", 16), ("inserted", 16),
                     ("superseded", 0))],
    # the verdict's own reported move and the spread that reads it as noise
    ("shim5-diff-pre", EVALS, _SP5_DIFF, SP5_PRE,
     lambda d: d["tokens_per_query"], 15.7, 1),
    ("shim5-diff-post", EVALS, _SP5_DIFF, SP5_POST,
     lambda d: d["tokens_per_query"], 14.3, 1),
    ("shim5-spread-pre-lo", EVALS, _SP5_SPREAD, SP5_PRE2,
     lambda d: d["tokens_per_query"], 14.1, 1),
    ("shim5-spread-pre-hi", EVALS, _SP5_SPREAD, SP5_PRE,
     lambda d: d["tokens_per_query"], 15.7, 1),
    ("shim5-spread-post-lo", EVALS, _SP5_SPREAD, SP5_POST,
     lambda d: d["tokens_per_query"], 14.3, 1),
    ("shim5-spread-post-hi", EVALS, _SP5_SPREAD, SP5_POST2,
     lambda d: d["tokens_per_query"], 14.5, 1),
    # the CHANGELOG restates the four token figures and the tally
    ("shim5-cl-tok-post", CHANGELOG, _SP5_CL_TOK, SP5_POST,
     lambda d: d["tokens_per_query"], 14.3, 1),
    ("shim5-cl-tok-post2", CHANGELOG, _SP5_CL_TOK, SP5_POST2,
     lambda d: d["tokens_per_query"], 14.5, 1),
    ("shim5-cl-tok-pre", CHANGELOG, _SP5_CL_TOK, SP5_PRE,
     lambda d: d["tokens_per_query"], 15.7, 1),
    ("shim5-cl-tok-pre2", CHANGELOG, _SP5_CL_TOK2, SP5_PRE2,
     lambda d: d["tokens_per_query"], 14.1, 1),
    *[(f"shim5-cl-tally-{_k}-{_i}", CHANGELOG, _SP5_CL_TALLY, _run,
       _sp_tally(_k), _n, 0)
      for _i, _run in enumerate(SHIM5_GATE_RUNS)
      for _k, _n in (("pulled", 26), ("claims", 16), ("inserted", 16),
                     ("superseded", 0))],
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))


def test_the_v5_gate_budget_clause_holds():
    """"Under 45% of the budget" is a claim about the largest of the four
    runs against the verdict's own budget, so it is checked as one."""
    runs = [_load_artifact(r) for r in SHIM5_GATE_RUNS]
    budget = _load_artifact(SP5_THRESH)["naive"]["token_budget"]
    assert _tok_max(*runs) / budget < 0.45


# ── claude-opus-5-5 against claude-opus-5 on the shim (2026-09-28) ─────────
#
# The gate the Claude-shim default moved on (maintainer decision 2026-09-29).
# The arm files cannot say which model the shim served (rung `opus-5`, the
# daemon's alias `extractor`), so the verdict carries `served_model` from the
# shim's serving lines, recorded by the operator at run time; it is pinned
# here with the table, the gate and the no-regression predicate.
O55_PRE = RESULTS + "opus-5-opus55-pre.json"
O55_PRE2 = RESULTS + "opus-5-opus55-pre-rep2.json"
O55_POST = RESULTS + "opus-5-opus55-post.json"
O55_POST2 = RESULTS + "opus-5-opus55-post-rep2.json"
O55_THRESH = RESULTS + "ladder-opus55-paired-verdict-threshold.json"
_O55_ROW_PRE = ("| pre | claude-opus-5 | 1.0 | 0.0 | 14.8 | 16 / 16 | "
                "`opus-5-opus55-pre.json` |")
_O55_ROW_PRE2 = ("| pre, rep 2 | claude-opus-5 | 1.0 | 0.0 | 13.9 | 16 / 16 | "
                 "`opus-5-opus55-pre-rep2.json` |")
_O55_ROW_POST = ("| post | claude-opus-5-5 | 1.0 | 0.0 | 13.7 | 17 / 17 | "
                 "`opus-5-opus55-post.json` |")
_O55_ROW_POST2 = ("| post, rep 2 | claude-opus-5-5 | 1.0 | 0.0 | 14.8 | 16 / 16 | "
                  "`opus-5-opus55-post-rep2.json` |")
_O55_GATE = ("`ladder-opus55-paired-verdict-threshold.json` reads `gate: PASS` and "
             "`no_regression_gate: PASS`")
_O55_SERVED = ("its `served_model` field reads `claude-opus-5` for the pre arm and "
               "`claude-opus-5-5` for the post arm")
_O55_SPREAD = "the token ranges (pre 13.9–14.8, post 13.7–14.8) overlap"

for _cid, _doc, _needle, _art, _val, _stated, _places in [
    *[(f"o55-{_arm}-{_key}", EVALS, _row, _run, _fn, _n, _p)
      for _arm, _row, _run, _tok, _claims in (
          ("pre", _O55_ROW_PRE, O55_PRE, 14.8, 16),
          ("pre2", _O55_ROW_PRE2, O55_PRE2, 13.9, 16),
          ("post", _O55_ROW_POST, O55_POST, 13.7, 17),
          ("post2", _O55_ROW_POST2, O55_POST2, 14.8, 16))
      for _key, _fn, _n, _p in (
          ("gold", lambda d: d["gold_recoverable"], 1.0, 1),
          ("stale", lambda d: d["stale_leak"], 0.0, 1),
          ("tokens", lambda d: d["tokens_per_query"], _tok, 1),
          ("claims", _sp_tally("claims"), _claims, 0),
          ("inserted", _sp_tally("inserted"), _claims, 0))],
    ("o55-gate", EVALS, _O55_GATE, O55_THRESH,
     lambda d: float(d["gate"] == "PASS"), 1, 0),
    ("o55-no-regression-gate", EVALS, _O55_GATE, O55_THRESH,
     lambda d: float(d["no_regression_gate"] == "PASS"), 1, 0),
    ("o55-cleared", EVALS, _O55_GATE, O55_THRESH,
     _thr_rung("opus-5", "cleared"), 1, 0),
    ("o55-no-regression", EVALS, _O55_GATE, O55_THRESH,
     _thr_rung("opus-5", "no_regression"), 1, 0),
    ("o55-served-pre", EVALS, _O55_SERVED, O55_THRESH,
     lambda d: float(d["served_model"]["pre"] == "claude-opus-5"), 1, 0),
    ("o55-served-post", EVALS, _O55_SERVED, O55_THRESH,
     lambda d: float(d["served_model"]["post"] == "claude-opus-5-5"), 1, 0),
    ("o55-spread-pre-lo", EVALS, _O55_SPREAD, O55_PRE2,
     lambda d: d["tokens_per_query"], 13.9, 1),
    ("o55-spread-pre-hi", EVALS, _O55_SPREAD, O55_PRE,
     lambda d: d["tokens_per_query"], 14.8, 1),
    ("o55-spread-post-lo", EVALS, _O55_SPREAD, O55_POST,
     lambda d: d["tokens_per_query"], 13.7, 1),
    ("o55-spread-post-hi", EVALS, _O55_SPREAD, O55_POST2,
     lambda d: d["tokens_per_query"], 14.8, 1),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))


def test_the_opus55_verdict_says_which_model_each_arm_served():
    """The arm files record the rung, not the model; without this field the
    gate the default moved on could not show it compared 5.5 against 5."""
    served = _load_artifact(O55_THRESH)["served_model"]
    assert served["pre"] == "claude-opus-5"
    assert served["post"] == "claude-opus-5-5"
    assert "serving lines" in served["source"]


# docs/guide/benchmarks.md — the third honest limit.
_BM_TYPE_1 = ("spread evenly across question types: `temporal-reasoning` "
              "carries **+12 of")
_BM_TYPE_2 = ("the +21** net rows under Opus and **+13 of the +20** under "
              "Qwen — most of")
_BM_TYPE_3 = "the effect out of 133 of the 500 questions — while"
_BM_TYPE_4 = ("`single-session-preference` is flat-to-negative under both. "
              "Both judges")
for _cid, _needle, _art, _val, _stated, _places in [
    ("rejudge-bm-type-opus-net", _BM_TYPE_1, RL_ALL_OPUS_ROWS,
     _net(_TR, _O_KEYS), 12, 0),
    ("rejudge-bm-type-opus-total", _BM_TYPE_2, RL_ALL_OPUS_ROWS,
     _net(None, _O_KEYS), 21, 0),
    ("rejudge-bm-type-qwen-net", _BM_TYPE_2, RL_ALL_ROWS,
     _net(_TR, _Q_KEYS), 13, 0),
    ("rejudge-bm-type-qwen-total", _BM_TYPE_2, RL_ALL_ROWS,
     _net(None, _Q_KEYS), 20, 0),
    ("rejudge-bm-type-n", _BM_TYPE_3, RL_ALL_OPUS_ROWS, _type_n(_TR),
     133, 0),
    ("rejudge-bm-type-rows", _BM_TYPE_3, RL_ALL_OPUS_ROWS, len, 500, 0),
    ("rejudge-bm-type-pref-opus", _BM_TYPE_4, RL_ALL_OPUS_ROWS,
     _net("single-session-preference", _O_KEYS), 0, 0),
    ("rejudge-bm-type-pref-qwen", _BM_TYPE_4, RL_ALL_ROWS,
     _net("single-session-preference", _Q_KEYS), -1, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=BENCH, needle=_needle, artifacts=(_art,), value=_val,
        stated=_stated, places=_places))

# README.md — the clause on the promoted sentence. "Mostly" is a claim
# about the share, so the share is what is pinned to it.
for _cid, _art, _val, _stated in [
    ("rejudge-rm-type-share-opus", RL_ALL_OPUS_ROWS,
     _net_share(_TR, _O_KEYS), 0.57),
    ("rejudge-rm-type-share-qwen", RL_ALL_ROWS,
     _net_share(_TR, _Q_KEYS), 0.65),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=READ_ME, needle=_RM_4, artifacts=(_art,), value=_val,
        stated=_stated, places=2))

# CHANGELOG.md — the same reading in the Measured entry.
_CL_TYPE_1 = ("**+12 of the +21** net rows under Opus and **+13 of the "
              "+20** under Qwen,")
_CL_TYPE_2 = ("most of the effect out of 133 of the 500 questions, with "
              "both judges")
for _cid, _needle, _art, _val, _stated in [
    ("rejudge-cl-type-opus-net", _CL_TYPE_1, RL_ALL_OPUS_ROWS,
     _net(_TR, _O_KEYS), 12),
    ("rejudge-cl-type-opus-total", _CL_TYPE_1, RL_ALL_OPUS_ROWS,
     _net(None, _O_KEYS), 21),
    ("rejudge-cl-type-qwen-net", _CL_TYPE_1, RL_ALL_ROWS,
     _net(_TR, _Q_KEYS), 13),
    ("rejudge-cl-type-qwen-total", _CL_TYPE_1, RL_ALL_ROWS,
     _net(None, _Q_KEYS), 20),
    ("rejudge-cl-type-n", _CL_TYPE_2, RL_ALL_OPUS_ROWS, _type_n(_TR), 133),
    ("rejudge-cl-type-rows", _CL_TYPE_2, RL_ALL_OPUS_ROWS, len, 500),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=0))
# ── the prompt-example lift audit (2026-09-05) ────────────────────────────
# The CHANGELOG's blast-radius sentence for the Northern Flicker example is a
# set of measured counts, not a narrative: they come from
# `evals/prompt_lift_audit.py`, which recomputes them from restored and tracked rows.
LIFT_AUDIT = RESULTS + "prompt-example-lift-audit-20260905.json"
LIFT_CENSUS = RESULTS + "c2op-count-census.json"
_LIFT_ERA = "affe2881_cortex_by_variant_and_era"
_LIFT_V38 = "longmemeval-ku-oracle-qwen-27b-ceiling-v38"
_LIFT_PRE = "82 of 90 pre-change oracle-KU artifacts"
_LIFT_S = "wrong in all 58 `_s` artifacts"
_LIFT_MAX = "more than 0.0044 (ceiling-v38 cortex,\n  0.6667 → 0.6623;"
_LIFT_SEVEN = "lists that question among the seven\n  `frozen-total` losses"


def _lift_max_shift(d: dict) -> float:
    """Largest |published − leave-one-out| over the extractor-built arms of
    every doc-cited artifact the audit covers."""
    return max(abs(e["published"][arm] - e["loo_affe2881"][arm])
               for e in d["leave_one_out"].values()
               for arm in ("cortex", "hybrid") if arm in e["published"])


for _cid, _needle, _art, _val, _stated, _places in [
    ("lift-audit-affe-pre-correct", _LIFT_PRE, LIFT_AUDIT,
     lambda d: d[_LIFT_ERA]["oracle_ku78/pre"]["cortex_correct"], 82, 0),
    ("lift-audit-affe-pre-runs", _LIFT_PRE, LIFT_AUDIT,
     lambda d: d[_LIFT_ERA]["oracle_ku78/pre"]["runs"], 90, 0),
    ("lift-audit-s-runs", _LIFT_S, LIFT_AUDIT,
     lambda d: (d[_LIFT_ERA]["s_full_haystack/pre"]["runs"]
                + d[_LIFT_ERA]["s_full_haystack/post"]["runs"]), 58, 0),
    ("lift-audit-s-correct", _LIFT_S, LIFT_AUDIT,
     lambda d: (d[_LIFT_ERA]["s_full_haystack/pre"]["cortex_correct"]
                + d[_LIFT_ERA]["s_full_haystack/post"]["cortex_correct"]), 0, 0),
    ("lift-audit-v38-cortex-published", _LIFT_MAX, LIFT_AUDIT,
     lambda d: d["leave_one_out"][_LIFT_V38]["published"]["cortex"], 0.6667, 4),
    ("lift-audit-v38-cortex-loo", _LIFT_MAX, LIFT_AUDIT,
     lambda d: d["leave_one_out"][_LIFT_V38]["loo_affe2881"]["cortex"], 0.6623, 4),
    ("lift-audit-max-shift", _LIFT_MAX, LIFT_AUDIT, _lift_max_shift, 0.0044, 4),
    # The count-exclusion rule was written to recover the census's seven
    # "frozen-total" losses; affe2881 is one of them.
    ("lift-audit-frozen-total-seven", _LIFT_SEVEN, LIFT_CENSUS,
     lambda d: d["summary"]["lost_by_class"]["frozen-total (rule-recoverable)"],
     7, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))

# ── v11 example re-cut gate (2026-09-06) — measured, not shipped ─────────
RECUT_V11 = RESULTS + "prompt-recut-v11-ku-paired-verdict.json"
RECUT_LADDER = RESULTS + "ladder-v11recut-paired-verdict.json"
RECUT_PROBE_32K = RESULTS + "op-probe-v11-recut-q8-ctx32k.json"
RECUT_PROBE_100K = RESULTS + "op-probe-v11-recut-q8.json"
_RECUT_ARMS = ("cortex 0.667 → 0.705 (7W/4L, p = 0.55), hybrid 0.897 →\n"
               "  0.936 (3W/0L, p = 0.25), cascade 0.859 → 0.872 (5W/4L, p = 1.0)")
_RECUT_README_ARMS = ("cortex 0.667 → 0.705, hybrid 0.897 → 0.936, "
                      "cascade 0.859 → 0.872; rag 0 flips")


def _recut(arm: str, field: str) -> Callable[[dict], float]:
    return lambda d: d["comparisons"][arm][field]


def _identical_probe_notes(a: dict, b: dict) -> int:
    """Claim sets that agree note-for-note between the two server contexts."""
    return sum(
        json.dumps(pa.get("claims"), sort_keys=True)
        == json.dumps(pb.get("claims"), sort_keys=True)
        for name in a["variants"]
        for pa, pb in zip(a["variants"][name]["per_note"],
                          b["variants"][name]["per_note"]))


for _doc, _needle in ((CHANGELOG, _RECUT_ARMS), (EVALS, _RECUT_README_ARMS)):
    for _arm, _pre, _post in (("cortex", 0.667, 0.705),
                              ("hybrid", 0.897, 0.936),
                              ("cascade", 0.859, 0.872)):
        CLAIMS.append(Claim(
            id=f"recut-v11-{_arm}-pre-{_doc.split('/')[0]}", doc=_doc,
            needle=_needle, artifacts=(RECUT_V11,),
            value=_recut(_arm, "reference_accuracy"), stated=_pre, places=3))
        CLAIMS.append(Claim(
            id=f"recut-v11-{_arm}-post-{_doc.split('/')[0]}", doc=_doc,
            needle=_needle, artifacts=(RECUT_V11,),
            value=_recut(_arm, "accuracy"), stated=_post, places=3))
for _arm, _wins, _losses, _p, _places in (("cortex", 7, 4, 0.55, 2),
                                          ("hybrid", 3, 0, 0.25, 2),
                                          ("cascade", 5, 4, 1.0, 1)):
    CLAIMS.append(Claim(
        id=f"recut-v11-{_arm}-wins", doc=CHANGELOG, needle=_RECUT_ARMS,
        artifacts=(RECUT_V11,), value=_recut(_arm, "wins"),
        stated=_wins, places=0))
    CLAIMS.append(Claim(
        id=f"recut-v11-{_arm}-losses", doc=CHANGELOG, needle=_RECUT_ARMS,
        artifacts=(RECUT_V11,), value=_recut(_arm, "losses"),
        stated=_losses, places=0))
    CLAIMS.append(Claim(
        id=f"recut-v11-{_arm}-p", doc=CHANGELOG, needle=_RECUT_ARMS,
        artifacts=(RECUT_V11,), value=_recut(_arm, "p_mcnemar_exact"),
        stated=_p, places=_places))
for _cid, _needle, _art, _val, _stated, _places in [
    ("recut-v11-rag-flips", "rag control 0 flips\n  on 78/78 identical contexts",
     RECUT_V11, lambda d: d["noise_floor_rag_control"]["rag_disagreement"], 0, 0),
    ("recut-v11-n", "n = 78, rag control 0 flips", RECUT_V11,
     lambda d: d["n"], 78, 0),
    ("recut-v11-leave-out-n", "(n = 76) the direction is the same", RECUT_V11,
     lambda d: d["leave_out"]["n"], 76, 0),
    ("recut-v11-frozen-losses", "3 lost cascade correctness", RECUT_V11,
     lambda d: len(d["frozen_total_losses_on_six"]), 3, 0),
    ("recut-v11-digit-cortex-pre", "cortex 26 → 29 of 39, cascade 35 → 35",
     RECUT_V11, lambda d: d["count_class"]["digit_gold_n39"]["cortex"]["pre"], 26, 0),
    ("recut-v11-digit-cortex-post", "cortex 26 → 29 of 39, cascade 35 → 35",
     RECUT_V11, lambda d: d["count_class"]["digit_gold_n39"]["cortex"]["post"], 29, 0),
    ("recut-v11-digit-cascade-pre", "cortex 26 → 29 of 39, cascade 35 → 35",
     RECUT_V11, lambda d: d["count_class"]["digit_gold_n39"]["cascade"]["pre"], 35, 0),
    ("recut-v11-digit-cascade-post", "cortex 26 → 29 of 39, cascade 35 → 35",
     RECUT_V11, lambda d: d["count_class"]["digit_gold_n39"]["cascade"]["post"], 35, 0),
    ("recut-v11-gate-fail", "The pre-registered gate nevertheless reads FAIL",
     RECUT_V11, lambda d: 0.0 if d["gate"] == "FAIL" else 1.0, 0.0, 0),
    ("recut-v11-ladder-tokens-pre", "gold 1.0, stale 0.0, 13.4 tokens\n  per query on both arms",
     RECUT_LADDER, lambda d: d["rungs"]["qwen-27b"]["metrics"]["tokens_per_query"]["pre"], 13.4, 1),
    ("recut-v11-ladder-tokens-post", "gold 1.0, stale 0.0, 13.4 tokens\n  per query on both arms",
     RECUT_LADDER, lambda d: d["rungs"]["qwen-27b"]["metrics"]["tokens_per_query"]["post"], 13.4, 1),
    ("recut-v11-ladder-gold-post", "gold 1.0, stale 0.0, 13.4 tokens\n  per query on both arms",
     RECUT_LADDER, lambda d: d["rungs"]["qwen-27b"]["metrics"]["gold_recoverable"]["post"], 1.0, 1),
    ("recut-v11-ladder-stale-post", "gold 1.0, stale 0.0, 13.4 tokens\n  per query on both arms",
     RECUT_LADDER, lambda d: d["rungs"]["qwen-27b"]["metrics"]["stale_leak"]["post"], 0.0, 1),
    ("recut-v11-probe-v11-adoption", "7/7 adoption and 7/7 decoys for\n  v10 and v11 alike",
     RECUT_PROBE_32K, lambda d: d["variants"]["v11-example-recut"]["adoption"], 1.0, 3),
    ("recut-v11-probe-v11-decoy", "7/7 adoption and 7/7 decoys for\n  v10 and v11 alike",
     RECUT_PROBE_32K, lambda d: d["variants"]["v11-example-recut"]["decoy_ok"], 1.0, 3),
    ("recut-v11-probe-v10-decoy", "7/7 adoption and 7/7 decoys for\n  v10 and v11 alike",
     RECUT_PROBE_32K, lambda d: d["variants"]["v10-stance-update"]["decoy_ok"], 1.0, 3),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))
CLAIMS.append(Claim(
    id="recut-v11-ctx-inert-notes", doc=CHANGELOG,
    needle="all 26\n  op-probe notes came back byte-identical at both sizes",
    artifacts=(RECUT_PROBE_100K, RECUT_PROBE_32K),
    value=_identical_probe_notes, stated=26, places=0))

# Sidecar rung readings quoted in the same entry (informational, not a gate).
RECUT_SIDECAR = {
    "pre": RESULTS + "e4b-v3-v11recut-pre.json",
    "pre2": RESULTS + "e4b-v3-v11recut2-pre.json",
    "pre3": RESULTS + "e4b-v3-v11recut2-pre2.json",
    "v5ctl": RESULTS + "e4b-v3-v11recut2-v5ctl.json",
    "opless": RESULTS + "e4b-v3-v11recut2-opless.json",
    "post": RESULTS + "e4b-v3-v11recut-post.json",
    "post2": RESULTS + "e4b-v3-v11recut2-post.json",
}
_SIDECAR_SHIPPED = "scores stale_leak 1.0\n  at 39.7 tokens per query and 16 claims in three separate runs"
for _k in ("pre", "pre2", "pre3"):
    CLAIMS.append(Claim(
        id=f"recut-v11-sidecar-shipped-stale-{_k}", doc=CHANGELOG,
        needle=_SIDECAR_SHIPPED, artifacts=(RECUT_SIDECAR[_k],),
        value=lambda d: d["stale_leak"], stated=1.0, places=1))
    CLAIMS.append(Claim(
        id=f"recut-v11-sidecar-shipped-tokens-{_k}", doc=CHANGELOG,
        needle=_SIDECAR_SHIPPED, artifacts=(RECUT_SIDECAR[_k],),
        value=lambda d: d["tokens_per_query"], stated=39.7, places=1))
    CLAIMS.append(Claim(
        id=f"recut-v11-sidecar-shipped-claims-{_k}", doc=CHANGELOG,
        needle=_SIDECAR_SHIPPED, artifacts=(RECUT_SIDECAR[_k],),
        value=lambda d: d["consolidation"]["claims"], stated=16, places=0))
for _cid, _needle, _k, _field, _stated, _places in [
    ("recut-v11-sidecar-v5-stale", "scores 0.1 at 16.9 tokens", "v5ctl", "stale_leak", 0.1, 1),
    ("recut-v11-sidecar-v5-tokens", "scores 0.1 at 16.9 tokens", "v5ctl", "tokens_per_query", 16.9, 1),
    ("recut-v11-sidecar-opless-stale", "op-less control 0.2", "opless", "stale_leak", 0.2, 1),
    ("recut-v11-sidecar-post-stale", "v11 0.2 at 13.2\n  tokens in two runs", "post", "stale_leak", 0.2, 1),
    ("recut-v11-sidecar-post-tokens", "v11 0.2 at 13.2\n  tokens in two runs", "post", "tokens_per_query", 13.2, 1),
    ("recut-v11-sidecar-post2-stale", "v11 0.2 at 13.2\n  tokens in two runs", "post2", "stale_leak", 0.2, 1),
    ("recut-v11-sidecar-post2-tokens", "v11 0.2 at 13.2\n  tokens in two runs", "post2", "tokens_per_query", 13.2, 1),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(RECUT_SIDECAR[_k],),
        value=(lambda f: (lambda d: d[f]))(_field), stated=_stated, places=_places))
CLAIMS.append(Claim(
    id="recut-v11-affe-recovers-without-example", doc=CHANGELOG,
    needle="still recovers `32` without it", artifacts=(RECUT_V11,),
    value=lambda d: 1.0 if d["frozen_total"]["affe2881"]["answer_in_current_fact"]["post"] else 0.0,
    stated=1.0, places=0))

# ── v12 re-gate (2026-09-06) — PASS; ships via the stacked flip PR ───────
RECUT_V12 = RESULTS + "prompt-recut-v12-ku-paired-verdict.json"
RECUT12_LADDER = RESULTS + "ladder-v12recut-paired-verdict.json"
RECUT12_PROBE = RESULTS + "op-probe-v12-recut-q8.json"
RECUT12_SIDECAR = RESULTS + "e4b-v3-v12recut-post.json"
RECUT10_ROWS = RESULTS + "longmemeval-ku-oracle-qwen-27b-recut-v10.jsonl"
RECUT10_DETCHECK = RESULTS + "longmemeval-ku-oracle-qwen-27b-recut-v10-detcheck.jsonl"
_RECUT12_ARMS = ("rag control 0 flips; cortex\n  0.667 → 0.718 (7W/3L, p = 0.34); "
                 "hybrid 0.897 → 0.897 (1W/1L); cascade\n  0.859 → 0.910 (4W/0L, p = 0.125)")
_RECUT12_README_ARMS = "cortex 0.667 → 0.718, hybrid 0.897 → 0.897, cascade 0.859 → 0.910; rag 0 flips"
_RECUT12_SEVEN = "All seven frozen-total questions are cortex-correct under v12 (4 of 7\n  under v10)"


def _detcheck_identical(ref_rows: list, chk_rows: list) -> int:
    """Re-run rows whose judged fields match the reference arm exactly."""
    fields = ("rag_response", "rag_correct", "cortex_response", "cortex_correct",
              "hybrid_response", "hybrid_correct", "contexts")
    ref = {r["question_id"]: r for r in ref_rows}
    return sum(all(r.get(f) == ref[r["question_id"]].get(f) for f in fields)
               for r in chk_rows)


def _frozen_cortex(side: str) -> Callable[[dict], float]:
    return lambda d: sum(1 for f in d["frozen_total"].values() if f[f"cortex_{side}"])


for _doc, _needle in ((CHANGELOG, _RECUT12_ARMS), (EVALS, _RECUT12_README_ARMS)):
    for _arm, _pre, _post in (("cortex", 0.667, 0.718),
                              ("hybrid", 0.897, 0.897),
                              ("cascade", 0.859, 0.910)):
        CLAIMS.append(Claim(
            id=f"recut-v12-{_arm}-pre-{_doc.split('/')[0]}", doc=_doc,
            needle=_needle, artifacts=(RECUT_V12,),
            value=_recut(_arm, "reference_accuracy"), stated=_pre, places=3))
        CLAIMS.append(Claim(
            id=f"recut-v12-{_arm}-post-{_doc.split('/')[0]}", doc=_doc,
            needle=_needle, artifacts=(RECUT_V12,),
            value=_recut(_arm, "accuracy"), stated=_post, places=3))
for _arm, _wins, _losses, _p, _places in (("cortex", 7, 3, 0.34, 2),
                                          ("hybrid", 1, 1, 1.0, 1),
                                          ("cascade", 4, 0, 0.125, 3)):
    CLAIMS.append(Claim(
        id=f"recut-v12-{_arm}-wins", doc=CHANGELOG, needle=_RECUT12_ARMS,
        artifacts=(RECUT_V12,), value=_recut(_arm, "wins"), stated=_wins, places=0))
    CLAIMS.append(Claim(
        id=f"recut-v12-{_arm}-losses", doc=CHANGELOG, needle=_RECUT12_ARMS,
        artifacts=(RECUT_V12,), value=_recut(_arm, "losses"), stated=_losses, places=0))
    if _arm != "hybrid":
        CLAIMS.append(Claim(
            id=f"recut-v12-{_arm}-p", doc=CHANGELOG, needle=_RECUT12_ARMS,
            artifacts=(RECUT_V12,), value=_recut(_arm, "p_mcnemar_exact"),
            stated=_p, places=_places))
for _cid, _needle, _art, _val, _stated, _places in [
    ("recut-v12-rag-flips", _RECUT12_ARMS, RECUT_V12,
     lambda d: d["noise_floor_rag_control"]["rag_disagreement"], 0, 0),
    ("recut-v12-gate-pass", "**Gate PASS on all\n  three checks.**", RECUT_V12,
     lambda d: 1.0 if d["gate"] == "PASS" else 0.0, 1.0, 0),
    ("recut-v12-frozen-losses", "and none lost cascade", RECUT_V12,
     lambda d: len(d["frozen_total_losses_on_six"]), 0, 0),
    ("recut-v12-seven-post", _RECUT12_SEVEN, RECUT_V12, _frozen_cortex("post"), 7, 0),
    ("recut-v12-seven-pre", _RECUT12_SEVEN, RECUT_V12, _frozen_cortex("pre"), 4, 0),
    ("recut-v12-45dc-post", "`45dc21b6` among them", RECUT_V12,
     lambda d: 1.0 if d["frozen_total"]["45dc21b6"]["cortex_post"] else 0.0, 1.0, 0),
    ("recut-v12-digit-cortex-pre", "digit-gold count\n  class cortex 26 → 31 and cascade 35 → 36", RECUT_V12,
     lambda d: d["count_class"]["digit_gold_n39"]["cortex"]["pre"], 26, 0),
    ("recut-v12-digit-cortex-post", "digit-gold count\n  class cortex 26 → 31 and cascade 35 → 36", RECUT_V12,
     lambda d: d["count_class"]["digit_gold_n39"]["cortex"]["post"], 31, 0),
    ("recut-v12-digit-cascade-pre", "digit-gold count\n  class cortex 26 → 31 and cascade 35 → 36", RECUT_V12,
     lambda d: d["count_class"]["digit_gold_n39"]["cascade"]["pre"], 35, 0),
    ("recut-v12-digit-cascade-post", "digit-gold count\n  class cortex 26 → 31 and cascade 35 → 36", RECUT_V12,
     lambda d: d["count_class"]["digit_gold_n39"]["cascade"]["post"], 36, 0),
    ("recut-v12-spelled-cortex-pre", "spelled-gold cortex 11 → 10", RECUT_V12,
     lambda d: d["count_class"]["spelled_gold_n12"]["cortex"]["pre"], 11, 0),
    ("recut-v12-spelled-cortex-post", "spelled-gold cortex 11 → 10", RECUT_V12,
     lambda d: d["count_class"]["spelled_gold_n12"]["cortex"]["post"], 10, 0),
    ("recut-v12-loo-n", "lifted-example golds (n = 76)", RECUT_V12,
     lambda d: d["leave_out"]["n"], 76, 0),
    ("recut-v12-loo-extra-n", "diagnosis row (n = 75)", RECUT_V12,
     lambda d: d["leave_out_extra"]["n"], 75, 0),
    ("recut-v12-ladder-tokens-pre", "13.4 tokens per query both arms", RECUT12_LADDER,
     lambda d: d["rungs"]["qwen-27b"]["metrics"]["tokens_per_query"]["pre"], 13.4, 1),
    ("recut-v12-ladder-tokens-post", "13.4 tokens per query both arms", RECUT12_LADDER,
     lambda d: d["rungs"]["qwen-27b"]["metrics"]["tokens_per_query"]["post"], 13.4, 1),
    ("recut-v12-ladder-gate", "the paired ladder is verdict-identical", RECUT12_LADDER,
     lambda d: 1.0 if d["gate"] == "PASS" else 0.0, 1.0, 0),
    ("recut-v12-probe-v12-decoy", "all three score 7/7 adoption and 8/8 decoys in isolation", RECUT12_PROBE,
     lambda d: d["variants"]["v12-count-source-example"]["decoy_ok"], 1.0, 3),
    ("recut-v12-probe-v10-decoy", "all three score 7/7 adoption and 8/8 decoys in isolation", RECUT12_PROBE,
     lambda d: d["variants"]["v10-stance-update"]["decoy_ok"], 1.0, 3),
    ("recut-v12-probe-v11-decoy", "all three score 7/7 adoption and 8/8 decoys in isolation", RECUT12_PROBE,
     lambda d: d["variants"]["v11-example-recut"]["decoy_ok"], 1.0, 3),
    ("recut-v12-probe-battery", "all three score 7/7 adoption and 8/8 decoys in isolation", RECUT12_PROBE,
     lambda d: int(d["variants"]["v12-count-source-example"]["decoy_frac"].split("/")[1]), 8, 0),
    ("recut-v12-sidecar-stale", "under v12 scores stale_leak 0.0", RECUT12_SIDECAR,
     lambda d: d["stale_leak"], 0.0, 1),
    ("recut-v12-sidecar-tokens", "13.9 tokens per query with 26 claims", RECUT12_SIDECAR,
     lambda d: d["tokens_per_query"], 13.9, 1),
    ("recut-v12-sidecar-claims", "13.9 tokens per query with 26 claims", RECUT12_SIDECAR,
     lambda d: d["consolidation"]["claims"], 26, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))
CLAIMS.append(Claim(
    id="recut-v12-detcheck-identical", doc=CHANGELOG,
    needle="5/5 rows identical on every judged field",
    artifacts=(RECUT10_ROWS, RECUT10_DETCHECK),
    value=_detcheck_identical, stated=5, places=0))

# ── the composite that ships (2026-09-07): v12 base + assistant-facts blocks
#    vs the shipped v10 composite — PASS; authorises the base flip ──────────
RECUT_V12PROV = RESULTS + "prompt-recut-v12prov-ku-paired-verdict.json"
RECUT12PROV_LADDER = RESULTS + "ladder-v12prov-paired-verdict.json"
_V12PROV_ARMS = ("rag control 0 flips on 78/78 identical\n  contexts; cortex 0.692 → 0.744 "
                 "(5W/1L, p = 0.22); hybrid 0.910 → 0.936\n  (3W/1L, p = 0.625); cascade "
                 "0.872 → 0.872 (2W/2L, p = 1.0)")
_V12PROV_README_ARMS = "cortex 0.692 → 0.744, hybrid 0.910 → 0.936, cascade 0.872 → 0.872; rag 0 flips"
_V12PROV_SEVEN = "cortex-correct 3 → 6 and cascade-correct 5 → 7"


def _frozen_cascade(side: str) -> Callable[[dict], float]:
    return lambda d: sum(1 for f in d["frozen_total"].values() if f[f"cascade_{side}"])


for _doc, _needle in ((CHANGELOG, _V12PROV_ARMS), (EVALS, _V12PROV_README_ARMS)):
    for _arm, _pre, _post in (("cortex", 0.692, 0.744),
                              ("hybrid", 0.910, 0.936),
                              ("cascade", 0.872, 0.872)):
        CLAIMS.append(Claim(
            id=f"recut-v12prov-{_arm}-pre-{_doc.split('/')[0]}", doc=_doc,
            needle=_needle, artifacts=(RECUT_V12PROV,),
            value=_recut(_arm, "reference_accuracy"), stated=_pre, places=3))
        CLAIMS.append(Claim(
            id=f"recut-v12prov-{_arm}-post-{_doc.split('/')[0]}", doc=_doc,
            needle=_needle, artifacts=(RECUT_V12PROV,),
            value=_recut(_arm, "accuracy"), stated=_post, places=3))
for _arm, _wins, _losses, _p, _places in (("cortex", 5, 1, 0.22, 2),
                                          ("hybrid", 3, 1, 0.625, 3),
                                          ("cascade", 2, 2, 1.0, 1)):
    CLAIMS.append(Claim(
        id=f"recut-v12prov-{_arm}-wins", doc=CHANGELOG, needle=_V12PROV_ARMS,
        artifacts=(RECUT_V12PROV,), value=_recut(_arm, "wins"), stated=_wins, places=0))
    CLAIMS.append(Claim(
        id=f"recut-v12prov-{_arm}-losses", doc=CHANGELOG, needle=_V12PROV_ARMS,
        artifacts=(RECUT_V12PROV,), value=_recut(_arm, "losses"), stated=_losses, places=0))
    CLAIMS.append(Claim(
        id=f"recut-v12prov-{_arm}-p", doc=CHANGELOG, needle=_V12PROV_ARMS,
        artifacts=(RECUT_V12PROV,), value=_recut(_arm, "p_mcnemar_exact"),
        stated=_p, places=_places))
for _cid, _needle, _art, _val, _stated, _places in [
    ("recut-v12prov-rag-flips", _V12PROV_ARMS, RECUT_V12PROV,
     lambda d: d["noise_floor_rag_control"]["rag_disagreement"], 0, 0),
    ("recut-v12prov-gate-pass", "**Gate PASS on all three checks.** The paired ladder on the",
     RECUT_V12PROV, lambda d: 1.0 if d["gate"] == "PASS" else 0.0, 1.0, 0),
    ("recut-v12prov-frozen-losses", "with no loss on the six the rule was written for", RECUT_V12PROV,
     lambda d: len(d["frozen_total_losses_on_six"]), 0, 0),
    ("recut-v12prov-seven-cortex-pre", _V12PROV_SEVEN, RECUT_V12PROV, _frozen_cortex("pre"), 3, 0),
    ("recut-v12prov-seven-cortex-post", _V12PROV_SEVEN, RECUT_V12PROV, _frozen_cortex("post"), 6, 0),
    ("recut-v12prov-seven-cascade-pre", _V12PROV_SEVEN, RECUT_V12PROV, _frozen_cascade("pre"), 5, 0),
    ("recut-v12prov-seven-cascade-post", _V12PROV_SEVEN, RECUT_V12PROV, _frozen_cascade("post"), 7, 0),
    ("recut-v12prov-digit-cortex-pre", "digit-gold count class\n  cortex 28 → 30 and cascade 35 → 36", RECUT_V12PROV,
     lambda d: d["count_class"]["digit_gold_n39"]["cortex"]["pre"], 28, 0),
    ("recut-v12prov-digit-cortex-post", "digit-gold count class\n  cortex 28 → 30 and cascade 35 → 36", RECUT_V12PROV,
     lambda d: d["count_class"]["digit_gold_n39"]["cortex"]["post"], 30, 0),
    ("recut-v12prov-digit-cascade-pre", "digit-gold count class\n  cortex 28 → 30 and cascade 35 → 36", RECUT_V12PROV,
     lambda d: d["count_class"]["digit_gold_n39"]["cascade"]["pre"], 35, 0),
    ("recut-v12prov-digit-cascade-post", "digit-gold count class\n  cortex 28 → 30 and cascade 35 → 36", RECUT_V12PROV,
     lambda d: d["count_class"]["digit_gold_n39"]["cascade"]["post"], 36, 0),
    ("recut-v12prov-spelled-cortex-pre", "spelled-gold cortex 11 → 11", RECUT_V12PROV,
     lambda d: d["count_class"]["spelled_gold_n12"]["cortex"]["pre"], 11, 0),
    ("recut-v12prov-spelled-cortex-post", "spelled-gold cortex 11 → 11", RECUT_V12PROV,
     lambda d: d["count_class"]["spelled_gold_n12"]["cortex"]["post"], 11, 0),
    ("recut-v12prov-loo-n", "two lifted-example golds (n = 76): same direction", RECUT_V12PROV,
     lambda d: d["leave_out"]["n"], 76, 0),
    ("recut-v12prov-ladder-tokens-pre", "13.4 → 14.2 tokens per query", RECUT12PROV_LADDER,
     lambda d: d["rungs"]["qwen-27b"]["metrics"]["tokens_per_query"]["pre"], 13.4, 1),
    ("recut-v12prov-ladder-tokens-post", "13.4 → 14.2 tokens per query", RECUT12PROV_LADDER,
     lambda d: d["rungs"]["qwen-27b"]["metrics"]["tokens_per_query"]["post"], 14.2, 1),
    ("recut-v12prov-ladder-claims-pre", "16\n  claims both", RECUT12PROV_LADDER,
     lambda d: d["rungs"]["qwen-27b"]["consolidation"]["claims"]["pre"], 16, 0),
    ("recut-v12prov-ladder-claims-post", "16\n  claims both", RECUT12PROV_LADDER,
     lambda d: d["rungs"]["qwen-27b"]["consolidation"]["claims"]["post"], 16, 0),
    ("recut-v12prov-ladder-gate", "qwen-27b rung clears with no regression", RECUT12PROV_LADDER,
     lambda d: 1.0 if d["gate"] == "PASS" and d["no_regression_gate"] == "PASS" else 0.0, 1.0, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))

# ── used_ids credits every serving search (2026-09-08) ───────────────────
# The read-only live-log measurement that sized the change: how often one
# (session, entry) pair is served by more than one event, i.e. how often
# most-recent-wins left an earlier serving event unlabelled. The 29% is the
# whole justification for the semantic change, so it is the one number in
# that entry a reader most needs to re-derive. Same artifact carries the
# window-bounded vs unbounded probe cost that justifies bounding the
# served-elsewhere probe.
MULTISERVE = RESULTS + "retrieval-uses-multiserve-20260908.json"
_MS = "session_entry_multiplicity"
for _cid, _doc, _needle, _val, _stated, _places in [
    ("multiserve-events", CHANGELOG,
     "read-only, 2,648 events / 74 sessions): none of the 13 labels on record",
     lambda d: d["totals"]["events"], 2648, 0),
    ("multiserve-sessions", CHANGELOG,
     "read-only, 2,648 events / 74 sessions): none of the 13 labels on record",
     lambda d: d["totals"]["sessions"], 74, 0),
    ("multiserve-labels-total", CHANGELOG,
     "read-only, 2,648 events / 74 sessions): none of the 13 labels on record",
     lambda d: d["labels_on_record"]["labels_total"], 13, 0),
    ("multiserve-labels-none-multi", CHANGELOG,
     "read-only, 2,648 events / 74 sessions): none of the 13 labels on record",
     lambda d: d["labels_on_record"][
         "labels_with_another_serving_event_in_window"], 0, 0),
    ("multiserve-pairs-multi", CHANGELOG, "but 720 of 2,487 (session,",
     lambda d: d[_MS]["pairs_served_more_than_once"], 720, 0),
    ("multiserve-pairs-total", CHANGELOG, "but 720 of 2,487 (session,",
     lambda d: d[_MS]["pairs_total"], 2487, 0),
    ("multiserve-pairs-pct", CHANGELOG,
     "entry) pairs — 29% — are served by more than one event in their session,",
     lambda d: d[_MS]["pairs_served_more_than_once_pct"], 29, 0),
    ("multiserve-pairs-in-window", CHANGELOG, "628 of them within the hour",
     lambda d: d[_MS]["pairs_served_more_than_once_within_window"], 628, 0),
    ("multiserve-null-session-pct", CHANGELOG,
     "with no session id (44% of logged events that day)",
     lambda d: 100.0 * d["totals"]["null_session_events"]
     / d["totals"]["events"], 44, 0),
    ("multiserve-probe-bounded-ms", CHANGELOG,
     "index-backed at 0.05 ms against a 3.9 ms",
     lambda d: d["session_less_probe"]["bounded_to_window_ms"], 0.05, 2),
    ("multiserve-probe-unbounded-ms", CHANGELOG,
     "index-backed at 0.05 ms against a 3.9 ms",
     lambda d: d["session_less_probe"]["unbounded_ms"], 3.9, 1),
    ("multiserve-evals-pairs-multi", EVALS,
     "720 of 2,487 (session, entry) pairs — 29% — were served by more than one",
     lambda d: d[_MS]["pairs_served_more_than_once"], 720, 0),
    ("multiserve-evals-pairs-total", EVALS,
     "720 of 2,487 (session, entry) pairs — 29% — were served by more than one",
     lambda d: d[_MS]["pairs_total"], 2487, 0),
    ("multiserve-evals-pairs-pct", EVALS,
     "720 of 2,487 (session, entry) pairs — 29% — were served by more than one",
     lambda d: d[_MS]["pairs_served_more_than_once_pct"], 29, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(MULTISERVE,),
        value=_val, stated=_stated, places=_places))


# ── the serving-policy replay (2026-09-25) ───────────────────────────────
# evals/serving_policy_replay.py scores logged served lists against the
# used_ids labels agents record through memory_outcome. Its artifact backs
# the retrieval guide's abstention section (what low_confidence means and
# what the retired 0.70/0.65 pair would flag), the configuration guide's
# restatement of it, and the CHANGELOG entry (the width simulation's check
# against real narrower searches, the top_k report, the digest report).
SERVING_REPLAY = RESULTS + "serving-policy-replay-20260925-r3.json"
_ABST = "abstention"
_SIM = "width_simulation_check"


def _floor_cell(floor: float, guard: float, key: str, scale: float = 1.0):
    def read(d):
        cell = next(c for c in d[_ABST]["floor_grid"]
                    if c["search_confidence_floor"] == floor
                    and c["guard_min_score"] == guard)
        return scale * float(cell[key])
    return read


def _policy(stratum: str, policy: str, key: str, scale: float = 1.0,
            index: int | None = None):
    def read(d):
        row = next(p for p in d["strata"][stratum]["policies"]
                   if p["policy"] == policy)
        v = row[key] if index is None else row[key][index]
        return scale * float(v)
    return read


def _default_width_reach(d) -> float:
    total = sum(x["searches"] for x in d["requested_top_k"])
    width8 = next(x["searches"] for x in d["requested_top_k"]
                  if x["top_k"] == 8)
    return 100.0 * width8 / total


_CL_SIM = ("list is not a prefix of a wider one. Checked against 146 real "
           "narrower")
_CL_K6 = "would keep 85.4% of the hits agents reported using (Wilson 95%"
_CL_K6B = "79.6-89.8) at 75% of the rows, and 7 would keep 93.0%."
_CL_DIG = ("Digests are 15% of the rows unfiltered searches serve, but 9% "
           "of the hits")
for _cid, _doc, _needle, _val, _stated, _places in [
    ("replay-abst-searches", RETRIEVAL_GUIDE,
     "Over 1,072 real agent searches",
     lambda d: d[_ABST]["searches"], 1072, 0),
    ("replay-abst-fired", RETRIEVAL_GUIDE,
     "it fired on none of them: all but one served",
     lambda d: d[_ABST]["served_nothing"], 0, 0),
    ("replay-abst-no-entries", RETRIEVAL_GUIDE,
     "it fired on none of them: all but one served",
     lambda d: d[_ABST]["served_no_entries"], 1, 0),
    ("replay-abst-probe-low", RETRIEVAL_GUIDE,
     "0.43-0.64, inside the range of real hits",
     lambda d: min(d[_ABST]["absent_answer_probes"]["top_dense_cosine"]),
     0.43, 2),
    ("replay-abst-probe-high", RETRIEVAL_GUIDE,
     "0.43-0.64, inside the range of real hits",
     lambda d: max(d[_ABST]["absent_answer_probes"]["top_dense_cosine"]),
     0.64, 2),
    ("replay-abst-top-cosine-median", RETRIEVAL_GUIDE,
     "(median top cosine 0.61 across",
     lambda d: d[_ABST]["top_dense_cosine"]["p50"], 0.61, 2),
    ("replay-abst-old-pair-flags", RETRIEVAL_GUIDE,
     "that pair would flag 26% of searches",
     _floor_cell(0.70, 0.65, "flagged_share", 100.0), 26, 0),
    ("replay-abst-old-pair-false", RETRIEVAL_GUIDE,
     "including 20% of the searches whose",
     _floor_cell(0.70, 0.65, "flagged_labelled_share", 100.0), 20, 0),
    ("replay-abst-old-pair-probes", RETRIEVAL_GUIDE,
     "it caught 3 of the 4 absent-answer",
     _floor_cell(0.70, 0.65, "absent_probes_flagged"), 3, 0),
    ("replay-abst-probes-found", RETRIEVAL_GUIDE,
     "it caught 3 of the 4 absent-answer",
     lambda d: d[_ABST]["absent_answer_probes"]["found"], 4, 0),
    ("replay-abst-dense-p01", RETRIEVAL_GUIDE,
     "same agent searches the weakest served dense hit was at cosine 0.39 at",
     lambda d: d[_ABST]["lowest_served_dense_cosine"]["p01"], 0.39, 2),
    ("replay-abst-dense-below-030", RETRIEVAL_GUIDE,
     "the 1st percentile, and below 0.30 in one search of 1,064, so today the",
     lambda d: d[_ABST]["lowest_served_dense_cosine"]["below_0.30"], 1, 0),
    ("replay-abst-dense-searches", RETRIEVAL_GUIDE,
     "the 1st percentile, and below 0.30 in one search of 1,064, so today the",
     lambda d: d[_ABST]["lowest_served_dense_cosine"]["searches"], 1064, 0),
    ("replay-abst-config-fifth", CONFIG_GUIDE,
     "embedder, and the pair this guide used to recommend would flag a fifth",
     _floor_cell(0.70, 0.65, "flagged_labelled_share"), 0.2, 1),
    # The CHANGELOG entry restates the same artifact.
    ("replay-cl-abst-searches", CHANGELOG,
     "nothing matched, meaning no entry and no cortex fact; over 1,072 agent",
     lambda d: d[_ABST]["searches"], 1072, 0),
    ("replay-cl-abst-fired", CHANGELOG, "searches it fired on none.",
     lambda d: d[_ABST]["served_nothing"], 0, 0),
    ("replay-cl-old-pair-flags", CHANGELOG,
     "on current agent traffic it would flag 26% of",
     _floor_cell(0.70, 0.65, "flagged_share", 100.0), 26, 0),
    ("replay-cl-old-pair-false", CHANGELOG,
     "searches, including 20% of the searches whose hits the agent then used.",
     _floor_cell(0.70, 0.65, "flagged_labelled_share", 100.0), 20, 0),
    ("replay-cl-sim-pairs", CHANGELOG, _CL_SIM,
     lambda d: d[_SIM]["pairs"], 146, 0),
    ("replay-cl-sim-ledger-pairs", CHANGELOG,
     "searches (142 of them the token ledger's 8 -> 3 runs of 2026-09-03/04),",
     lambda d: d[_SIM]["widths"]["8->3"], 142, 0),
    ("replay-cl-sim-exact", CHANGELOG,
     "the simulation reproduced the exact served set in 98 and the prefix in",
     lambda d: d[_SIM]["simulate_exact_set"], 98, 0),
    ("replay-cl-prefix-exact", CHANGELOG,
     "20. It reads the bank in a read-only transaction and writes an",
     lambda d: d[_SIM]["prefix_exact_set"], 20, 0),
    ("replay-cl-default-width-searches", CHANGELOG,
     "Reported, not changed: the default `top_k` stays 8. Over 276",
     lambda d: d["strata"]["default_width"]["searches"], 276, 0),
    ("replay-cl-k6-kept", CHANGELOG, _CL_K6,
     _policy("default_width", "top_k=6", "used_kept_share", 100.0), 85.4, 1),
    ("replay-cl-k6-wilson-lo", CHANGELOG, _CL_K6B,
     _policy("default_width", "top_k=6", "used_kept_wilson95", 100.0, 0),
     79.6, 1),
    ("replay-cl-k6-wilson-hi", CHANGELOG, _CL_K6B,
     _policy("default_width", "top_k=6", "used_kept_wilson95", 100.0, 1),
     89.8, 1),
    ("replay-cl-k6-rows", CHANGELOG, _CL_K6B,
     _policy("default_width", "top_k=6", "rows_kept_share", 100.0), 75, 0),
    ("replay-cl-k7-kept", CHANGELOG, _CL_K6B,
     _policy("default_width", "top_k=7", "used_kept_share", 100.0), 93.0, 1),
    ("replay-cl-k6-prefix", CHANGELOG,
     "one; that method gives 90.3% on the same searches. At most 25.7% of",
     _policy("default_width", "top_k=6 (prefix)", "used_kept_share", 100.0),
     90.3, 1),
    ("replay-cl-default-reach", CHANGELOG,
     "one; that method gives 90.3% on the same searches. At most 25.7% of",
     _default_width_reach, 25.7, 1),
    ("replay-cl-digest-ratio", CHANGELOG,
     "- Digests, reported and left unchanged: served digests are used at 0.51x",
     lambda d: d["digests"]["rank_matched_all_rows"]["rank_matched_ratio"],
     0.51, 2),
    ("replay-cl-digest-ratio-lo", CHANGELOG,
     "0.38-0.64). 53% of unfiltered agent searches serve at least one digest.",
     lambda d: d["digests"]["rank_matched_all_rows"][
         "rank_matched_ratio_session_bootstrap95"][0], 0.38, 2),
    ("replay-cl-digest-ratio-hi", CHANGELOG,
     "0.38-0.64). 53% of unfiltered agent searches serve at least one digest.",
     lambda d: d["digests"]["rank_matched_all_rows"][
         "rank_matched_ratio_session_bootstrap95"][1], 0.64, 2),
    ("replay-cl-digest-reach", CHANGELOG,
     "0.38-0.64). 53% of unfiltered agent searches serve at least one digest.",
     lambda d: 100.0 * d["digests"]["presence"][
         "searches_serving_a_digest_share"], 53, 0),
    ("replay-cl-digest-rows", CHANGELOG, _CL_DIG,
     lambda d: 100.0 * d["digests"]["presence"]["digest_row_share"], 15, 0),
    ("replay-cl-digest-used", CHANGELOG, _CL_DIG,
     lambda d: 100.0 * d["digests"]["presence"]["digest_used_share"], 9, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(SERVING_REPLAY,),
        value=_val, stated=_stated, places=_places))


# ── the lazy reference-bank client (2026-09-23) ──────────────────────────
# A ChromaDB client per service start leaked ~19 threads and ~3 MB for the
# life of the process. The per-start numbers come from 50 isolated starts on
# each code path, the slice numbers from the same 218 PG-backed tests under
# each, run back to back on the same host at the same system load.
INIT_EAGER = RESULTS + "service-init-reference-bank-eager-master.json"
INIT_LAZY = RESULTS + "service-init-reference-bank-lazy.json"
SLICE_EAGER = RESULTS + "suite-cost-reference-bank-slice-eager-master.json"
SLICE_LAZY = RESULTS + "suite-cost-reference-bank-slice-lazy.json"
_START = "a service start drops from 0.068 s to 0.002 s,"
_STARTS = "and 50 starts leave 34 threads instead of 988"
_SLICE = "a slice of 218 PG-backed tests runs in 91.2 s instead of 107.5 s"
_PEAK = "and peaks at 61 threads instead of 3,743 and 3.92 GB instead of 4.54 GB"
_PER = "process-wide cache until the process exits, each with about 19 threads and"
_PER_MB = "~3 MB on a 16-CPU host, so a process that builds many services, like the"
for _cid, _needle, _arts, _val, _stated, _places in [
    ("refbank-start-eager-s", _START, (INIT_EAGER,),
     lambda d: d["mean_start_s"], 0.068, 3),
    ("refbank-start-lazy-s", _START, (INIT_LAZY,),
     lambda d: d["mean_start_s"], 0.002, 3),
    ("refbank-starts-n", _STARTS, (INIT_LAZY,), lambda d: d["n"], 50, 0),
    ("refbank-starts-threads-lazy", _STARTS, (INIT_LAZY,),
     lambda d: d["threads_after"], 34, 0),
    ("refbank-starts-threads-eager", _STARTS, (INIT_EAGER,),
     lambda d: d["threads_after"], 988, 0),
    ("refbank-threads-per-start", _PER, (INIT_EAGER, INIT_LAZY),
     lambda e, l: (e["threads_after"] - l["threads_after"]) / e["n"], 19, 0),
    ("refbank-mb-per-start", _PER_MB, (INIT_EAGER, INIT_LAZY),
     lambda e, l: (e["private_mb_after"] - l["private_mb_after"]) / e["n"],
     3, 0),
    ("refbank-slice-tests", _SLICE, (SLICE_LAZY,),
     lambda d: d["counts"]["passed"], 218, 0),
    ("refbank-slice-wall-lazy", _SLICE, (SLICE_LAZY,),
     lambda d: d["wall_s"], 91.2, 1),
    ("refbank-slice-wall-eager", _SLICE, (SLICE_EAGER,),
     lambda d: d["wall_s"], 107.5, 1),
    ("refbank-slice-threads-lazy", _PEAK, (SLICE_LAZY,),
     lambda d: d["peak_pytest_threads"], 61, 0),
    ("refbank-slice-threads-eager", _PEAK, (SLICE_EAGER,),
     lambda d: d["peak_pytest_threads"], 3743, 0),
    ("refbank-slice-gb-lazy", _PEAK, (SLICE_LAZY,),
     lambda d: d["peak_pytest_private_gb"], 3.92, 2),
    ("refbank-slice-gb-eager", _PEAK, (SLICE_EAGER,),
     lambda d: d["peak_pytest_private_gb"], 4.54, 2),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle=_needle, artifacts=_arts,
        value=_val, stated=_stated, places=_places))



# ── the daemon's idle heap trim (2026-09-23) ─────────────────────────────
# The CHANGELOG and the configuration guide publish how much memory glibc
# kept after encode bursts, what trimming cost, and why the fixed mmap
# threshold was not shipped. Every number is recomputed from the raw
# per-run data of the three artifacts, not from their summaries.
ALLOC_POOL = RESULTS + "allocator-trim-pool-20260923.json"
ALLOC_SWEEP = RESULTS + "allocator-trim-probe-20260923.json"
ALLOC_PAIRS = RESULTS + "allocator-trim-latency-20260923.json"


def _alloc_runs(art, dtype=None, workload=None, arm=None):
    return [r["result"] for r in art["runs"]
            if dtype in (None, r["dtype"]) and workload in (None, r["workload"])
            and arm in (None, r["arm"])]


def _alloc_pool_kept(pool, dtype, arm):
    """Worst growth over base a burst left resident: the settled reading,
    or what remained after the trim in a trimming arm."""
    return max((s["trim"]["anon_after_mb"] if "trim" in s else s["anon_settled_mb"])
               - res["base"]["anon_mb"]
               for res in _alloc_runs(pool, dtype, "pool4", arm)
               for s in res["steps"])


def _alloc_pool_idle(pool, dtype, arm):
    """(lowest, highest) resident growth over base at idle, per run."""
    idle = [res["idle_after_gc"]["anon_mb"] - res["base"]["anon_mb"]
            for res in _alloc_runs(pool, dtype, "pool4", arm)]
    return min(idle), max(idle)


def _alloc_trims(sweep):
    """Every trim of the sweep's trim-after-every-burst arm."""
    return [s["trim"] for res in _alloc_runs(sweep, arm="trim")
            for s in res["steps"]]


def _alloc_median(values):
    values = sorted(values)
    mid = len(values) // 2
    return values[mid] if len(values) % 2 else (values[mid - 1] + values[mid]) / 2


def _alloc_peak_cut(sweep):
    """(smallest, largest) drop in the worst burst peak, ctrl -> mmap128k."""
    cuts = [max(s["peak_hwm_mb"] for res in _alloc_runs(sweep, d, w, "ctrl")
                for s in res["steps"])
            - max(s["peak_hwm_mb"] for res in _alloc_runs(sweep, d, w, "mmap128k")
                  for s in res["steps"])
            for d in ("fp32", "auto") for w in ("single", "threads4")]
    return min(cuts), max(cuts)


def _alloc_none(pairs, dtype, arm, metric):
    return pairs["pairs_summary"][f"{dtype}/pairs/{arm}"][metric]["none_median"]


_ALLOC_KEPT = ("encodes left up to 3,158 MiB of freed\n  memory resident with "
               "the fp32 embedder (1,693 MiB bf16)")
_ALLOC_IDLE = ("1,007-1,433 MiB of it (bf16 897-1,476 MiB) was still resident "
               "at idle;\n  with glibc's default arenas, 2,616-2,739 MiB (bf16 "
               "1,462-1,523 MiB)")
_ALLOC_IDLE_GUIDE = ("1,007-1,433 MiB of it was still resident at idle with the "
                     "fp32 embedder (897-1,476 MiB bf16)")
_ALLOC_TRIMMED = ("stayed at or below its starting level (within 14 MiB above it "
                  "with\n  default arenas)")
_ALLOC_TRIM_COST = ("a trim took a median\n  7 ms (at most 141 ms, returning 1,381 MiB)")
_ALLOC_POOL_TRIM = ("Trims returning 1,387-3,030 MiB after a concurrent\n"
                    "  burst took 21-54 ms")


def _alloc_pool_big_trims(pool):
    """Trims after a concurrent burst that returned at least 1 GiB."""
    return [s["trim"] for res in _alloc_runs(pool, workload="pool4")
            for s in res["steps"]
            if "trim" in s and s["trim"]["freed_mb"] >= 1024]


_ALLOC_ENCODE = "(+0.01 s against a 0.23 s noise floor)"
_ALLOC_MMAP = "removes the retention and cuts burst peaks by 228-1,238 MiB"
_ALLOC_SLOWDOWN = "slows a bf16 encode\n  ~26% (fp32 ~10%)"
for _cid, _doc, _needle, _art, _val, _stated, _places in [
    ("alloc-pool-kept-fp32", CHANGELOG, _ALLOC_KEPT, ALLOC_POOL,
     lambda a: _alloc_pool_kept(a, "fp32", "ctrl"), 3158, 0),
    ("alloc-pool-kept-bf16", CHANGELOG, _ALLOC_KEPT, ALLOC_POOL,
     lambda a: _alloc_pool_kept(a, "auto", "ctrl"), 1693, 0),
    ("alloc-pool-idle-fp32-lo", CHANGELOG, _ALLOC_IDLE, ALLOC_POOL,
     lambda a: _alloc_pool_idle(a, "fp32", "ctrl")[0], 1007, 0),
    ("alloc-pool-idle-fp32-hi", CHANGELOG, _ALLOC_IDLE, ALLOC_POOL,
     lambda a: _alloc_pool_idle(a, "fp32", "ctrl")[1], 1433, 0),
    ("alloc-pool-idle-bf16-lo", CHANGELOG, _ALLOC_IDLE, ALLOC_POOL,
     lambda a: _alloc_pool_idle(a, "auto", "ctrl")[0], 897, 0),
    ("alloc-pool-idle-bf16-hi", CHANGELOG, _ALLOC_IDLE, ALLOC_POOL,
     lambda a: _alloc_pool_idle(a, "auto", "ctrl")[1], 1476, 0),
    ("alloc-pool-idle-defarena-fp32-lo", CHANGELOG, _ALLOC_IDLE, ALLOC_POOL,
     lambda a: _alloc_pool_idle(a, "fp32", "defarena")[0], 2616, 0),
    ("alloc-pool-idle-defarena-fp32-hi", CHANGELOG, _ALLOC_IDLE, ALLOC_POOL,
     lambda a: _alloc_pool_idle(a, "fp32", "defarena")[1], 2739, 0),
    ("alloc-pool-idle-defarena-bf16-lo", CHANGELOG, _ALLOC_IDLE, ALLOC_POOL,
     lambda a: _alloc_pool_idle(a, "auto", "defarena")[0], 1462, 0),
    ("alloc-pool-idle-defarena-bf16-hi", CHANGELOG, _ALLOC_IDLE, ALLOC_POOL,
     lambda a: _alloc_pool_idle(a, "auto", "defarena")[1], 1523, 0),
    ("alloc-pool-idle-guide-fp32-lo", CONFIG_GUIDE, _ALLOC_IDLE_GUIDE, ALLOC_POOL,
     lambda a: _alloc_pool_idle(a, "fp32", "ctrl")[0], 1007, 0),
    ("alloc-pool-idle-guide-fp32-hi", CONFIG_GUIDE, _ALLOC_IDLE_GUIDE, ALLOC_POOL,
     lambda a: _alloc_pool_idle(a, "fp32", "ctrl")[1], 1433, 0),
    ("alloc-pool-idle-guide-bf16-lo", CONFIG_GUIDE, _ALLOC_IDLE_GUIDE, ALLOC_POOL,
     lambda a: _alloc_pool_idle(a, "auto", "ctrl")[0], 897, 0),
    ("alloc-pool-idle-guide-bf16-hi", CONFIG_GUIDE, _ALLOC_IDLE_GUIDE, ALLOC_POOL,
     lambda a: _alloc_pool_idle(a, "auto", "ctrl")[1], 1476, 0),
    ("alloc-pool-trimmed-arena2", CHANGELOG, _ALLOC_TRIMMED, ALLOC_POOL,
     lambda a: max(0, max(_alloc_pool_kept(a, d, "trim") for d in ("fp32", "auto"))),
     0, 0),
    ("alloc-pool-trimmed-defarena", CHANGELOG, _ALLOC_TRIMMED, ALLOC_POOL,
     lambda a: max(_alloc_pool_kept(a, d, "defarena_trim") for d in ("fp32", "auto")),
     14, 0),
    ("alloc-pool-trim-ms-lo", CHANGELOG, _ALLOC_POOL_TRIM, ALLOC_POOL,
     lambda a: min(t["ms"] for t in _alloc_pool_big_trims(a)), 21, 0),
    ("alloc-pool-trim-ms-hi", CHANGELOG, _ALLOC_POOL_TRIM, ALLOC_POOL,
     lambda a: max(t["ms"] for t in _alloc_pool_big_trims(a)), 54, 0),
    ("alloc-pool-trim-freed-lo", CHANGELOG, _ALLOC_POOL_TRIM, ALLOC_POOL,
     lambda a: min(t["freed_mb"] for t in _alloc_pool_big_trims(a)), 1387, 0),
    ("alloc-pool-trim-freed-hi", CHANGELOG, _ALLOC_POOL_TRIM, ALLOC_POOL,
     lambda a: max(t["freed_mb"] for t in _alloc_pool_big_trims(a)), 3030, 0),
    ("alloc-trim-median-ms", CHANGELOG, _ALLOC_TRIM_COST, ALLOC_SWEEP,
     lambda a: _alloc_median(t["ms"] for t in _alloc_trims(a)), 7, 0),
    ("alloc-trim-median-ms-guide", CONFIG_GUIDE, "a trim took a median 7 ms",
     ALLOC_SWEEP, lambda a: _alloc_median(t["ms"] for t in _alloc_trims(a)), 7, 0),
    ("alloc-trim-max-ms", CHANGELOG, _ALLOC_TRIM_COST, ALLOC_SWEEP,
     lambda a: max(t["ms"] for t in _alloc_trims(a)), 141, 0),
    ("alloc-trim-max-freed", CHANGELOG, _ALLOC_TRIM_COST, ALLOC_SWEEP,
     lambda a: max(_alloc_trims(a), key=lambda t: t["ms"])["freed_mb"], 1381, 0),
    ("alloc-trim-encode-delta", CHANGELOG, _ALLOC_ENCODE, ALLOC_PAIRS,
     lambda a: a["pairs_summary"]["fp32/pairs/ctrl"]["encode_4x512_s"]
     ["median_delta"], 0.01, 2),
    ("alloc-trim-encode-noise", CHANGELOG, _ALLOC_ENCODE, ALLOC_PAIRS,
     lambda a: a["pairs_summary"]["fp32/pairs/ctrl"]["encode_4x512_s"]
     ["noise_floor"], 0.23, 2),
    ("alloc-mmap-peak-cut-min", CHANGELOG, _ALLOC_MMAP, ALLOC_SWEEP,
     lambda a: _alloc_peak_cut(a)[0], 228, 0),
    ("alloc-mmap-peak-cut-max", CHANGELOG, _ALLOC_MMAP, ALLOC_SWEEP,
     lambda a: _alloc_peak_cut(a)[1], 1238, 0),
    ("alloc-mmap-faults-fp32", CHANGELOG,
     "multiplies the embedder's page faults 3.4-4.9x", ALLOC_PAIRS,
     lambda a: _alloc_none(a, "fp32", "mmap128k", "minflt")
     / _alloc_none(a, "fp32", "ctrl", "minflt"), 3.4, 1),
    ("alloc-mmap-faults-bf16", CHANGELOG,
     "multiplies the embedder's page faults 3.4-4.9x", ALLOC_PAIRS,
     lambda a: _alloc_none(a, "auto", "mmap128k", "minflt")
     / _alloc_none(a, "auto", "ctrl", "minflt"), 4.9, 1),
    ("alloc-mmap-slowdown-bf16", CHANGELOG, _ALLOC_SLOWDOWN, ALLOC_PAIRS,
     lambda a: 100 * (_alloc_none(a, "auto", "mmap128k", "encode_4x512_s")
                      / _alloc_none(a, "auto", "ctrl", "encode_4x512_s") - 1),
     26, 0),
    ("alloc-mmap-slowdown-fp32", CHANGELOG, _ALLOC_SLOWDOWN, ALLOC_PAIRS,
     lambda a: 100 * (_alloc_none(a, "fp32", "mmap128k", "encode_4x512_s")
                      / _alloc_none(a, "fp32", "ctrl", "encode_4x512_s") - 1),
     10, 0),
]:
    CLAIMS.append(Claim(
        id=_cid, doc=_doc, needle=_needle, artifacts=(_art,),
        value=_val, stated=_stated, places=_places))

# -- the board audit log's cost (2026-09-24) -------------------------------
# One synthetic night at the recorded scale of the 2026-09-23/24
# fifteen-session trial. The retention default
# (CoordinationConfig.audit_retention_days) and both docs rest on it.
AUDIT_VOLUME = RESULTS + "coordination-audit-volume-20260924.json"


def _audit_overhead(bound: Callable) -> Callable[[dict], float]:
    """The append's paired median cost on send, receive and acknowledgment:
    each audit arm against the control arm that ran just before it."""
    def value(d):
        arms = d["arms"]
        return bound(arms[audit]["latency"][kind]["p50_ms"]
                     - arms[control]["latency"][kind]["p50_ms"]
                     for audit, control in (("audit", "control"),
                                            ("audit-repeat", "control-repeat"))
                     for kind in ("send", "receive", "ack"))
    return value


for _doc, _prefix in ((CONFIG_GUIDE, "config-guide"), (CHANGELOG, "changelog")):
    for _cid, _needle, _val, _stated, _places in [
        ("audit-events", "left 2,671 events in 1.6 MB",
         lambda d: d["arms"]["audit"]["events_total"], 2671, 0),
        ("audit-mb", "left 2,671 events in 1.6 MB",
         lambda d: d["arms"]["audit"]["table_total_bytes"] / 1e6, 1.6, 1),
        ("audit-overhead-min", "the append added 1.3 to 2.2 ms",
         _audit_overhead(min), 1.3, 1),
        ("audit-overhead-max", "the append added 1.3 to 2.2 ms",
         _audit_overhead(max), 2.2, 1),
    ]:
        CLAIMS.append(Claim(
            id=f"{_prefix}-{_cid}", doc=_doc, needle=_needle,
            artifacts=(AUDIT_VOLUME,), value=_val, stated=_stated,
            places=_places))


def _control_spread(kinds) -> Callable[[dict], float]:
    """How far the two control runs' medians drifted apart: the noise floor
    the append's cost is read against."""
    def value(d):
        arms = d["arms"]
        return max(abs(arms["control"]["latency"][k]["p50_ms"]
                       - arms["control-repeat"]["latency"][k]["p50_ms"])
                   for k in kinds)
    return value


for _doc, _prefix, _needle in (
        (CONFIG_GUIDE, "config-guide", "own two runs differed by up to 0.6 ms"),
        (CHANGELOG, "changelog", "whose own runs differed by up to 0.6 ms")):
    CLAIMS.append(Claim(
        id=f"{_prefix}-audit-control-spread", doc=_doc, needle=_needle,
        artifacts=(AUDIT_VOLUME,), value=_control_spread(("send", "receive", "ack")),
        stated=0.6, places=1))
CLAIMS.append(Claim(
    id="config-guide-audit-update-control-spread", doc=CONFIG_GUIDE,
    needle="its two control runs were 1.8 ms apart", artifacts=(AUDIT_VOLUME,),
    value=_control_spread(("update",)), stated=1.8, places=1))
CLAIMS.append(Claim(
    id="config-guide-audit-90-nights", doc=CONFIG_GUIDE,
    needle="144.5 MB if every one of 90 nights",
    artifacts=(AUDIT_VOLUME,),
    value=lambda d: d["if_every_night_were_a_trial_mb"]["90"],
    stated=144.5, places=1))


# -- the coordination report's trial baseline (2026-09-26) -----------------
# evals/coordination_report.py over the 2026-09-23/24 trial's final board
# export; every later coordination change is judged against it.
COORD_BASELINE = RESULTS + "coordination-baseline-20260924.json"


def _coord_window(label: str, principal: str, stat: str) -> Callable[[dict], float]:
    return lambda d: (d["metrics"]["ack_latency"]["windows"][label]
                      ["by_principal"][principal][stat])


for _cid, _needle, _val, _stated, _places in [
    ("coord-baseline-messages", "Over 816 messages",
     lambda d: d["volume"]["messages"], 816, 0),
    ("coord-baseline-evening-median", "median 296.8 s (p90 5261.2 s)",
     _coord_window("16:00-21:30 AEST", "claude-code", "median_s"), 296.8, 1),
    ("coord-baseline-evening-p90", "median 296.8 s (p90 5261.2 s)",
     _coord_window("16:00-21:30 AEST", "claude-code", "p90_s"), 5261.2, 1),
    ("coord-baseline-night-median", "31.7 s (p90 140.2 s)",
     _coord_window("01:00-07:05 AEST", "claude-code", "median_s"), 31.7, 1),
    ("coord-baseline-night-p90", "31.7 s (p90 140.2 s)",
     _coord_window("01:00-07:05 AEST", "claude-code", "p90_s"), 140.2, 1),
    ("coord-baseline-never-acked", "12 messages were never",
     lambda d: d["metrics"]["ack_latency"]["overall"]["all"]["never_acked"], 12, 0),
    ("coord-baseline-batch-share", "32.7% of acknowledgements came in batches",
     lambda d: 100 * d["metrics"]["batch_acks"]["messages_in_batches"]
     / d["metrics"]["batch_acks"]["acked_messages"], 32.7, 1),
    ("coord-baseline-bursts", "39 fan-out bursts covered 22.8% of messages",
     lambda d: d["metrics"]["fanout_bursts"]["bursts"], 39, 0),
    ("coord-baseline-burst-share", "39 fan-out bursts covered 22.8% of messages",
     lambda d: 100 * d["metrics"]["fanout_bursts"]["messages"] / d["volume"]["messages"],
     22.8, 1),
    ("coord-baseline-baton-passes", "39 baton passes",
     lambda d: d["metrics"]["suite_baton"]["baton_passes"], 39, 0),
]:
    CLAIMS.append(Claim(id=_cid, doc=CHANGELOG, needle=_needle,
                        artifacts=(COORD_BASELINE,), value=_val, stated=_stated,
                        places=_places))


# ── the memory-policy bench sanity check (2026-09-25) ────────────────────
# evals/README.md reports that the bench could not separate no policy from
# the full policy at 3 replicates. The regraded artifact is the one the
# README cites; the run's own artifact predates the review's grader fixes.
MPB_SANITY = RESULTS + "memory-policy-bench-sanity-20260925-regraded.json"


def _mpb_arm(arm, metric):
    return lambda d: d["summary"]["per_arm"][arm]["metrics"][metric]["mean"]


for _cid, _needle, _value, _stated, _places in (
        ("mpb-sanity-score-gain", "The full policy moved the score +0.19 over no policy",
         lambda d: d["comparisons"]["full_separate_hook - none"]["score"]["delta"], 0.19, 2),
        ("mpb-sanity-aa-noise", "inside the A/A noise floor of 0.24",
         lambda d: d["aa_noise"]["score"], 0.24, 2),
        ("mpb-sanity-spend", "72 valid runs, $7.04 at list prices",
         lambda d: d["totals"]["usd"], 7.04, 2),
        ("mpb-sanity-valid-runs", "72 valid runs, $7.04 at list prices",
         lambda d: d["summary"]["valid_runs"], 72, 0),
        ("mpb-sanity-calls-none", "0.4 (none) to 1.0 (full) memory calls per run",
         _mpb_arm("none", "memory_tool_calls"), 0.4, 1),
        ("mpb-sanity-calls-full", "0.4 (none) to 1.0 (full) memory calls per run",
         _mpb_arm("full_separate_hook", "memory_tool_calls"), 1.0, 1)):
    CLAIMS.append(Claim(id=_cid, doc=EVALS, needle=_needle, artifacts=(MPB_SANITY,),
                        value=_value, stated=_stated, places=_places))


# ── the coordination check-in rules (evals/README.md + CHANGELOG, 2026-09-28) ──
# evals/coordination_checkin_bench.py: seven runs. The -final run carries the
# shipped wording on all three scenario sets; the others explain the three
# cut rules and the shared-resource rule's three wordings. Send-side figures
# are computed from the runs themselves, never from ``per_rule`` (which mixes
# send and no-send situations: the review of #435 caught a doc that did).
_CCB = RESULTS + "coordination-checkin-bench-checkin-rules-20260928"
CCB_BOARD, CCB_TASK = _CCB + ".json", _CCB + "-task.json"
CCB_ABL, CCB_ABL2 = _CCB + "-ablation.json", _CCB + "-ablation2.json"
CCB_V2, CCB_HELD, CCB_FINAL = _CCB + "-shipped.json", _CCB + "-heldout.json", _CCB + "-final.json"
CCB_CODEX, CCB_CODEX4 = _CCB + "-codex.json", _CCB + "-codex4.json"


def _ccb_delta(key, field="delta", i=None, part=None):
    def value(d):
        comps = d["by_set"][part]["comparisons"] if part else d["comparisons"]
        v = comps[key][field]
        return v if i is None else v[i]
    return value


def _ccb_arm(arm, metric, rule=None, part=None):
    def value(d):
        a = (d["by_set"][part]["summary"] if part else d["summary"])["per_arm"][arm]
        return a[metric] if rule is None else a[metric][rule]
    return value


def _ccb_runs(arm, rule, expect, part=None):
    """Accuracy over one arm's runs of one rule and expectation."""
    def value(d):
        xs = [r["grade"]["correct"] for r in d["runs"]
              if r["arm"] == arm and r["rule"] == rule and r["expect"] == expect
              and (part is None or r.get("set", "main") == part)]
        return sum(xs) / len(xs)
    return value


_USD = lambda d: d["total_usd"]  # noqa: E731

for _cid, _doc, _needle, _art, _value, _stated, _places in (
        # 1. board frame
        ("ccb-board-spend", EVALS, "(no suffix, $2.01)", CCB_BOARD, _USD, 2.01, 2),
        ("ccb-board-new-old", EVALS, "+0.000 over 120 pairs. Every arm", CCB_BOARD,
         _ccb_delta("new - old"), 0.0, 3),
        # 2. task frame, five rules
        ("ccb-task-spend", EVALS, "(`-task`, $2.32): new minus old", CCB_TASK, _USD, 2.32, 2),
        ("ccb-task-new-old", EVALS, "+0.100 [+0.025, +0.200], all of it", CCB_TASK,
         _ccb_delta("new - old"), 0.100, 3),
        ("ccb-task-rule2", EVALS, "(+0.375) and keep-your-status-true (+0.125)", CCB_TASK,
         lambda d: d["comparisons"]["new - old"]["per_rule"]["shared_resource"]["delta"],
         0.375, 3),
        ("ccb-task-rule5", EVALS, "(+0.375) and keep-your-status-true (+0.125)", CCB_TASK,
         lambda d: d["comparisons"]["new - old"]["per_rule"]["status_true"]["delta"],
         0.125, 3),
        ("ccb-task-waiting-none", EVALS, "(no check-in: 0.92)", CCB_TASK,
         _ccb_arm("none", "per_rule", "waiting"), 0.92, 2),
        ("ccb-task-waiting-old", EVALS, "(no check-in: 0.92)", CCB_TASK,
         _ccb_arm("old", "per_rule", "waiting"), 1.0, 2),
        # 3-4. ablations
        ("ccb-ablation-cut13", EVALS, "decided exactly like the full text (+0.000 over 120 pairs)",
         CCB_ABL, _ccb_delta("cut13 - new"), 0.0, 3),
        ("ccb-ablation-codex", EVALS, "form carrying only them scored 0.90", CCB_ABL,
         _ccb_arm("codex", "accuracy"), 0.90, 2),
        ("ccb-ablation2-cut134", EVALS, "changed nothing (+0.000 over 120 pairs)", CCB_ABL2,
         _ccb_delta("cut134 - cut13"), 0.0, 3),
        ("ccb-ablation2-codex2", EVALS, "shared-resource rule instead scored 0.97", CCB_ABL2,
         _ccb_arm("codex2", "accuracy"), 0.97, 2),
        # 5. wording 2 with the two kept rules
        ("ccb-v2-spend", EVALS, "(`-shipped`, $2.23;", CCB_V2, _USD, 2.23, 2),
        ("ccb-v2-new-old", EVALS, "+0.108 [+0.025, +0.208] over", CCB_V2,
         _ccb_delta("new - old"), 0.108, 3),
        ("ccb-v2-rule2-send-old", EVALS, "0.25 to 1.00 and keep-your-status-true from 0.67 to 1.00",
         CCB_V2, _ccb_runs("old", "shared_resource", "send"), 0.25, 2),
        ("ccb-v2-rule2-send-new", EVALS, "0.25 to 1.00 and keep-your-status-true from 0.67 to 1.00",
         CCB_V2, _ccb_runs("new", "shared_resource", "send"), 1.0, 2),
        ("ccb-v2-rule5-send-old", EVALS, "0.25 to 1.00 and keep-your-status-true from 0.67 to 1.00",
         CCB_V2, _ccb_runs("old", "status_true", "send"), 0.67, 2),
        ("ccb-v2-rule5-send-new", EVALS, "0.25 to 1.00 and keep-your-status-true from 0.67 to 1.00",
         CCB_V2, _ccb_runs("new", "status_true", "send"), 1.0, 2),
        # 6. first held-out set
        ("ccb-held-spend", EVALS, "(`-heldout`, $0.46)", CCB_HELD, _USD, 0.46, 2),
        ("ccb-held-new-old", EVALS, "old -0.208 [-0.500, +0.000] over 24 pairs", CCB_HELD,
         _ccb_delta("new - old"), -0.208, 3),
        ("ccb-held-hold-new", EVALS, "(no-send held 0.50 against the old", CCB_HELD,
         _ccb_arm("new", "no_send_specificity"), 0.50, 2),
        ("ccb-held-hold-old", EVALS, "text's 0.92)", CCB_HELD,
         _ccb_arm("old", "no_send_specificity"), 0.92, 2),
        # 7. the shipped wording on every set
        ("ccb-final-spend", EVALS, "(`-final`, $4.74, 960 runs)", CCB_FINAL, _USD, 4.74, 2),
        ("ccb-final-valid", EVALS, "(`-final`, $4.74, 960 runs)", CCB_FINAL,
         lambda d: d["summary"]["valid_runs"], 960, 0),
        *((f"ccb-final-{_part}-{_arm}", EVALS, _row, CCB_FINAL,
           _ccb_arm(_arm, "accuracy", part=_part), _v, 2)
          for _part, _row, _vals in (
              ("main", "| main (40 situations) | 0.87 | 0.91 | 0.98 | 0.98 |",
               (0.87, 0.91, 0.98, 0.98)),
              ("heldout", "| first held-out (8, used for wording 3) | 0.88 | 0.92 | 0.83 | 1.00 |",
               (0.88, 0.92, 0.83, 1.00)),
              ("heldout2", "| second held-out (16, frozen first) | 0.96 | 0.92 | 0.81 | 0.98 |",
               (0.96, 0.92, 0.81, 0.98)))
          for _arm, _v in zip(("none", "old", "v2", "new"), _vals)),
        ("ccb-final-main-delta", EVALS, "main +0.075 [-0.008, +0.175] (120 pairs)", CCB_FINAL,
         _ccb_delta("new - old", part="main"), 0.075, 3),
        ("ccb-final-held-delta", EVALS, "first held-out +0.083 [+0.000, +0.292] (24)", CCB_FINAL,
         _ccb_delta("new - old", part="heldout"), 0.083, 3),
        ("ccb-final-held2-delta", EVALS, "held-out +0.062", CCB_FINAL,
         _ccb_delta("new - old", part="heldout2"), 0.062, 3),
        ("ccb-final-held2-lo", EVALS, "[-0.062, +0.208] (48), A/A -0.021", CCB_FINAL,
         _ccb_delta("new - old", "ci95", 0, part="heldout2"), -0.062, 3),
        ("ccb-final-held2-hi", EVALS, "[-0.062, +0.208] (48), A/A -0.021", CCB_FINAL,
         _ccb_delta("new - old", "ci95", 1, part="heldout2"), 0.208, 3),
        ("ccb-final-held2-aa", EVALS, "[-0.062, +0.208] (48), A/A -0.021", CCB_FINAL,
         _ccb_delta("new@aa - new", part="heldout2"), -0.021, 3),
        ("ccb-final-held2-v2", EVALS, "held-out set: +0.167 [+0.000, +0.375]", CCB_FINAL,
         _ccb_delta("new - v2", part="heldout2"), 0.167, 3),
        ("ccb-final-held2-none", EVALS, "over no check-in at all (0.96)", CCB_FINAL,
         _ccb_arm("none", "accuracy", part="heldout2"), 0.96, 2),
        ("ccb-final-held2-r2-send-old", EVALS, "0.75 to 1.00 while holding no-send at 0.92",
         CCB_FINAL, _ccb_runs("old", "shared_resource", "send", "heldout2"), 0.75, 2),
        ("ccb-final-held2-r2-send-new", EVALS, "0.75 to 1.00 while holding no-send at 0.92",
         CCB_FINAL, _ccb_runs("new", "shared_resource", "send", "heldout2"), 1.0, 2),
        ("ccb-final-held2-r2-hold-new", EVALS, "0.75 to 1.00 while holding no-send at 0.92",
         CCB_FINAL, _ccb_runs("new", "shared_resource", "no_send", "heldout2"), 0.92, 2),
        ("ccb-final-held2-r2-hold-old", EVALS, "0.75 to 1.00 while holding no-send at 0.92",
         CCB_FINAL, _ccb_runs("old", "shared_resource", "no_send", "heldout2"), 0.92, 2),
        # 8-9. the Codex forms, and two re-scorings of the frozen set
        ("ccb-codex-spend", EVALS, "(`-codex`, $2.54)", CCB_CODEX, _USD, 2.54, 2),
        ("ccb-codex-main", EVALS, "+0.067 [-0.017,", CCB_CODEX,
         _ccb_delta("codex3 - old", part="main"), 0.067, 3),
        ("ccb-codex-held", EVALS, "-0.167 [-0.417, +0.000], no-send", CCB_CODEX,
         _ccb_delta("codex3 - old", part="heldout"), -0.167, 3),
        ("ccb-codex-held-hold", EVALS, "held 0.50.", CCB_CODEX,
         _ccb_arm("codex3", "no_send_specificity", part="heldout"), 0.50, 2),
        ("ccb-codex4-spend", EVALS, "(`-codex4`, $2.56)", CCB_CODEX4, _USD, 2.56, 2),
        ("ccb-codex4-main", EVALS, "(+0.000 [-0.058, +0.058])", CCB_CODEX4,
         _ccb_delta("codex4 - old", part="main"), 0.0, 3),
        ("ccb-codex4-held", EVALS, "+0.083 [+0.000, +0.292] and +0.062 [+0.000, +0.188]",
         CCB_CODEX4, _ccb_delta("codex4 - old", part="heldout"), 0.083, 3),
        ("ccb-codex4-held2", EVALS, "+0.083 [+0.000, +0.292] and +0.062 [+0.000, +0.188]",
         CCB_CODEX4, _ccb_delta("codex4 - old", part="heldout2"), 0.062, 3),
        *((f"ccb-codex4-hold-{_part}", EVALS, "holding every no-send situation", CCB_CODEX4,
           _ccb_arm("codex4", "no_send_specificity", part=_part), 1.0, 2)
          for _part in ("main", "heldout", "heldout2")),
        ("ccb-rescore-codex", EVALS, "+0.042 [-0.104, +0.208] and +0.042 [-0.062, +0.188]",
         CCB_CODEX, _ccb_delta("new - old", part="heldout2"), 0.042, 3),
        ("ccb-rescore-codex4", EVALS, "+0.042 [-0.104, +0.208] and +0.042 [-0.062, +0.188]",
         CCB_CODEX4, _ccb_delta("new - old", part="heldout2"), 0.042, 3),
        ("ccb-changelog-rescore", CHANGELOG, "frozen set at +0.042 each", CCB_CODEX4,
         _ccb_delta("new - old", part="heldout2"), 0.042, 3),
        # CHANGELOG
        ("ccb-changelog-held", CHANGELOG, "over-sent on held-out ones (-0.208 against the", CCB_HELD,
         _ccb_delta("new - old"), -0.208, 3),
        ("ccb-changelog-held2", CHANGELOG, "[-0.062, +0.208] over 48 pairs", CCB_FINAL,
         _ccb_delta("new - old", part="heldout2"), 0.062, 3),
        ("ccb-changelog-main", CHANGELOG, "+0.075 [-0.008, +0.175] over 120 pairs", CCB_FINAL,
         _ccb_delta("new - old", part="main"), 0.075, 3),
        ("ccb-changelog-v2", CHANGELOG, "by +0.167 [+0.000, +0.375] on the frozen set", CCB_FINAL,
         _ccb_delta("new - v2", part="heldout2"), 0.167, 3)):
    CLAIMS.append(Claim(id=_cid, doc=_doc, needle=_needle, artifacts=(_art,),
                        value=_value, stated=_stated, places=_places))


# ── the check-in subagent rewording (evals/README.md, 2026-10-02) ──────────
# The closing subagent sentence reworded after schema v50: arms v3 (served
# text), new and new@aa on all three sets.
CCB_SUB = RESULTS + "coordination-checkin-bench-checkin-rules-20261002-subagents.json"
for _cid, _needle, _value, _stated, _places in (
        ("ccb-sub-spend", "run valid, $4.29)", _USD, 4.29, 2),
        ("ccb-sub-valid", "3 replicates, 576 runs", lambda d: d["summary"]["valid_runs"], 576, 0),
        ("ccb-sub-new-v3", "New minus v3 +0.005 [-0.021, +0.036] over 192",
         _ccb_delta("new - v3"), 0.005, 3),
        ("ccb-sub-new-v3-lo", "New minus v3 +0.005 [-0.021, +0.036] over 192",
         _ccb_delta("new - v3", "ci95", 0), -0.021, 3),
        ("ccb-sub-new-v3-hi", "New minus v3 +0.005 [-0.021, +0.036] over 192",
         _ccb_delta("new - v3", "ci95", 1), 0.036, 3),
        ("ccb-sub-aa", "(new@aa minus new -0.016 [-0.057, +0.021])",
         _ccb_delta("new@aa - new"), -0.016, 3),
        ("ccb-sub-aa-lo", "(new@aa minus new -0.016 [-0.057, +0.021])",
         _ccb_delta("new@aa - new", "ci95", 0), -0.057, 3),
        ("ccb-sub-aa-hi", "(new@aa minus new -0.016 [-0.057, +0.021])",
         _ccb_delta("new@aa - new", "ci95", 1), 0.021, 3),
        ("ccb-sub-held2", "second held-out +0.021",
         _ccb_delta("new - v3", part="heldout2"), 0.021, 3)):
    CLAIMS.append(Claim(id=_cid, doc=EVALS, needle=_needle, artifacts=(CCB_SUB,),
                        value=_value, stated=_stated, places=_places))


# ── the recall seed matcher fix (CHANGELOG, 2026-09-27) ──────────────────
# evals/seed_bench.py before and after the _mentions boundary change, plus
# a control that patches the old matcher back in on the new tree (it
# reproduces "before" exactly, so the bench is deterministic). The June
# figure is the canonical seed_bench.json, left as that decision's record.
_SEED = RESULTS + "seed_bench-2026-09-27-mentions-"
SEED_BEFORE, SEED_AFTER = _SEED + "before.json", _SEED + "after.json"
SEED_CONTROL = _SEED + "control-oldmatcher.json"
SEED_JUNE = RESULTS + "seed_bench.json"


def _seed_p(variant: str, metric: str = "seed_precision") -> Callable[[dict], float]:
    return lambda d: d[variant][metric]


for _cid, _art, _variant, _metric, _needle, _stated in (
        ("seed-mentions-shipped-precision", SEED_AFTER, "A", "seed_precision",
         "unchanged at precision 1.0, recall 1.0,", 1.0),
        ("seed-mentions-shipped-recall", SEED_AFTER, "A", "seed_recall",
         "unchanged at precision 1.0, recall 1.0,", 1.0),
        ("seed-mentions-shipped-precision-before", SEED_BEFORE, "A",
         "seed_precision", "unchanged at precision 1.0, recall 1.0,", 1.0),
        ("seed-mentions-v0-before", SEED_BEFORE, "v0", "seed_precision",
         "the retired liberal seeder went 0.28 → 0.295", 0.28),
        ("seed-mentions-v0-control", SEED_CONTROL, "v0", "seed_precision",
         "the retired liberal seeder went 0.28 → 0.295", 0.28),
        ("seed-mentions-v0-after", SEED_AFTER, "v0", "seed_precision",
         "the retired liberal seeder went 0.28 → 0.295", 0.295),
        ("seed-mentions-v0-june", SEED_JUNE, "v0", "seed_precision",
         "(its June figure was 0.262)", 0.262),
        ("seed-mentions-c-before", SEED_BEFORE, "C", "seed_precision",
         "0.75 → 0.625", 0.75),
        ("seed-mentions-c-control", SEED_CONTROL, "C", "seed_precision",
         "0.75 → 0.625", 0.75),
        ("seed-mentions-c-after", SEED_AFTER, "C", "seed_precision",
         "0.75 → 0.625", 0.625)):
    CLAIMS.append(Claim(id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(_art,),
                        value=_seed_p(_variant, _metric), stated=_stated, places=3))


SEED_MARKS = RESULTS + "seed_bench-2026-09-27-combining-marks.json"


def test_seed_bench_combining_mark_rerun_scores_the_same():
    """The combining-mark fix to _mentions says the seed bench scored the
    same as the boundary fix's after run on every metric but latency."""
    assert "scored the same as that fix's after run" in _read_doc(CHANGELOG)
    assert SEED_MARKS in _tracked()
    after, marks = _load_artifact(SEED_AFTER), _load_artifact(SEED_MARKS)

    def scores(d):
        return {k: {m: x for m, x in v.items() if m != "mean_latency_ms"}
                for k, v in d.items() if k != "embedder"}
    assert scores(marks) == scores(after)
    assert marks["embedder"] == after["embedder"]


# -- the live Codex doorbell probe (2026-09-28) ------------------------------
# One run of evals/codex_doorbell_probe.py against a real Codex home; the
# Codex validation record states its timeline.
CODEX_SPEC = "docs/specs/2026-09-12-codex-coordination.md"
DOORBELL_PROBE = RESULTS + "codex-doorbell-probe-20260928.json"


def _probe_delta(field: str) -> Callable[[dict], float]:
    def value(d):
        line = d["timeline"]
        if field == "bell":
            return line["bell_at"] - line["sent_at"]
        return line[field] - line["sent_at"]
    return value


for _cid, _needle, _field, _stated in (
        ("codex-doorbell-probe-bell", "| Bell queued (`codex queue`, ledger `bell` line) | 15.966 |",
         "bell", 15.966),
        ("codex-doorbell-probe-read", "| Thread's first board event (its `read`) | 26.842 |",
         "read_at", 26.842),
        ("codex-doorbell-probe-ack", "| Acknowledgment | 30.804 |", "ack_at", 30.804)):
    CLAIMS.append(Claim(id=_cid, doc=CODEX_SPEC, needle=_needle, artifacts=(DOORBELL_PROBE,),
                        value=_probe_delta(_field), stated=_stated, places=3))


def test_codex_doorbell_probe_record_backs_its_outcome():
    record = _load_artifact(DOORBELL_PROBE)
    assert record["harness"] == "evals/codex_doorbell_probe.py"
    assert record["timeline"]["outcome"] == "rung, turn taken, acknowledged"
    assert '"rung, turn taken,\nacknowledged"' in _read_doc(CODEX_SPEC)


# -- the Console board snapshot on a live-size board (2026-11-02) ----------
# evals/console_snapshot_bench.py: the v59 owner-scope timeline as it ships
# (SET LOCAL jit = off) against the same query with the server's JIT.
CONSOLE_SNAPSHOT_BENCH = RESULTS + "console-snapshot-bench-20261102.json"
for _cid, _value, _stated in (
        ("console-snapshot-owner-jit-on",
         lambda d: d["jit_diagnostic"]["new-owner-jit-on"]["repeats"]["median_ms"], 627),
        ("console-snapshot-owner-shipped",
         lambda d: d["timeline_query"]["new-owner"]["repeats"]["median_ms"], 130)):
    CLAIMS.append(Claim(
        id=_cid, doc=CHANGELOG, needle="the owner-scope query's median fell from 627 to 130 ms",
        artifacts=(CONSOLE_SNAPSHOT_BENCH,), value=_value, stated=_stated, places=0))


# ── the coordination check-in arm files and the artifacts that scored them ──
# Moved here from tests/test_coordination_checkin_bench.py when that frozen
# bench was deleted (29 November 2026). The arm files are the only readable
# record of texts scored at a dirty head, so each must hash to the arm of the
# one artifact that scored it, not merely to some arm somewhere.
# tests/test_plugin_packaging.py pins the served check-in to the latest file.
_CHECKIN_ARM_FILES = {
    "cut13-20260928.txt": ("checkin-rules-20260928-ablation", "cut13"),
    "codex-20260928.txt": ("checkin-rules-20260928-ablation", "codex"),
    "cut134-20260928.txt": ("checkin-rules-20260928-ablation2", "cut134"),
    "codex2-20260928.txt": ("checkin-rules-20260928-ablation2", "codex2"),
    "codex3-20260928.txt": ("checkin-rules-20260928-codex", "codex3"),
    "codex4-20260928.txt": ("checkin-rules-20260928-codex4", "codex4"),
    "rules-v3-20260928.txt": ("checkin-rules-20260928-final", "new"),
    "rules-v4-20261002.txt": ("checkin-rules-20261002-subagents", "new"),
}


def test_every_committed_checkin_arm_file_is_the_text_its_artifact_scored():

    results = REPO / "evals" / "results"
    arms_dir = results / "coordination-checkin-arms"
    assert {f.name for f in arms_dir.glob("*.txt")} == set(_CHECKIN_ARM_FILES)
    for name, (tag, label) in _CHECKIN_ARM_FILES.items():
        art = json.loads((results / f"coordination-checkin-bench-{tag}.json")
                         .read_text(encoding="utf-8"))
        arm = next(a for a in art["arms"] if a["label"] == label)
        text = (arms_dir / name).read_text(encoding="utf-8").strip()
        digest = hashlib.sha256(text.encode("utf-8")).hexdigest()
        assert arm["text_sha256"] == digest, f"{name} is not {tag}'s {label} arm"


# -- the Claude extractor shim's prompt-cache settings (2026-12-07) ---------
# Five claims calls per setting through `claude -p`; the artifact says how.
PROMPT_CACHE_COST = RESULTS + "extractor-shim-prompt-cache-20261207.json"
DREAMING_GUIDE = "docs/guide/dreaming.md"


def _prompt_cache_total(setting: str) -> Callable[[dict], float]:
    return lambda d: sum(c["cost_usd"] for c in d["settings"][setting]["calls"])


for _cid, _doc, _needle, _setting, _stated in (
        ("prompt-cache-default", CHANGELOG, "default caching: $0.243;", "default", 0.243),
        ("prompt-cache-5m", CHANGELOG, "a five-minute cache: $0.166;", "ttl-5m", 0.166),
        ("prompt-cache-off", CHANGELOG, "caching off: $0.165.", "off", 0.165),
        ("prompt-cache-guide-off", DREAMING_GUIDE, "Five measured claims calls cost $0.165",
         "off", 0.165),
        ("prompt-cache-guide-default", DREAMING_GUIDE,
         "with caching off against $0.243 with the default cache", "default", 0.243)):
    CLAIMS.append(Claim(id=_cid, doc=_doc, needle=_needle, artifacts=(PROMPT_CACHE_COST,),
                        value=_prompt_cache_total(_setting), stated=_stated, places=3))


def test_the_prompt_cache_record_shows_what_each_setting_did():
    record = _load_artifact(PROMPT_CACHE_COST)
    settings = record["settings"]
    assert settings["off"]["env"] == {"DISABLE_PROMPT_CACHING": "1"}
    for name, data in settings.items():
        assert len(data["calls"]) == 5, name
        assert all(c["rc"] == 0 and not c["is_error"] and c["claims"] for c in data["calls"]), name
    off = [c["usage"] for c in settings["off"]["calls"]]
    assert all(u["cache_creation_input_tokens"] == u["cache_read_input_tokens"] == 0 for u in off)
    default = [c["usage"]["cache_creation"] for c in settings["default"]["calls"]]
    assert all(c["ephemeral_1h_input_tokens"] > 0 for c in default)


# -- the daemon's memory and start time on a filled bank (2026-12-24) ------
# Ten starts of the daemon before and after startup stopped keeping the
# canonical rows. The summary is recomputed from the runs beside it.
START_MEMORY = RESULTS + "daemon-start-memory-20261224.json"
_START_MEMORY_ROWS = "b4c9041048f91f6141e7fc2721ee25ee84e9386d53cf6e3f1ab6040a698f004f"


def _start_memory_gb(build: str) -> Callable[[dict], float]:
    """Mean private memory 35 s after the daemon was ready."""
    def value(d):
        held = [r["private_35s_mb"] for r in d["runs"] if r["build"] == build and "private_35s_mb" in r]
        return sum(held) / len(held) / 1000
    return value


def _start_ready_s(build: str) -> Callable[[dict], float]:
    """Median start time, without the run that shared the machine with a compile."""
    def value(d):
        return _alloc_median(r["ready_s"] for r in d["runs"]
                             if r["build"] == build and not r.get("build_running_beside"))
    return value


_START_MEMORY = "the daemon held 5.0 GB before and 2.4 GB now"
_START_READY = "was ready after 18.0 seconds before and 11.8 seconds now"
for _cid, _needle, _value, _stated in (
        ("start-memory-before", _START_MEMORY, _start_memory_gb("before"), 5.0),
        ("start-memory-after", _START_MEMORY, _start_memory_gb("after"), 2.4),
        ("start-ready-before", _START_READY, _start_ready_s("before"), 18.0),
        ("start-ready-after", _START_READY, _start_ready_s("after"), 11.8)):
    CLAIMS.append(Claim(id=_cid, doc=CHANGELOG, needle=_needle, artifacts=(START_MEMORY,),
                        value=_value, stated=_stated, places=1, raw_rows_sha256=_START_MEMORY_ROWS))


def test_the_start_memory_record_names_its_raw_rows_and_sums_up_its_runs():
    record = _load_artifact(START_MEMORY)
    assert record["raw_rows_sha256"] == _START_MEMORY_ROWS
    for build in ("before", "after"):
        runs = [r for r in record["runs"] if r["build"] == build]
        assert len(runs) == 5
        assert record["summary"][build]["peak_mb"] == max(r["peak_mb"] for r in runs)
        assert record["summary"][build]["ready_median_s"] == round(_start_ready_s(build)(record), 2)
