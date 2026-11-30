"""The assistant-facts prompt artifacts and their generator.

Background (2026-09-05). On LongMemEval the cortex arm scored 0.054 on
``single-session-assistant`` because 50 of 56 SSA sessions extracted ZERO
claims: every worked example in the claims prompt was a user-stated fact.
The prompt variants that ask for assistant-stated facts live in
``evals/prompts/assistant_facts_*.txt``, written by
``evals/gen_assistant_facts_prompts.py``; the provenance variant is the
shipped prompt (pinned in tests/test_op_prompt_artifact.py). The engine side
that makes extracting them safe (the ``speaker`` field, the contender
policy, the ranking demotion) is the daemon's (rust/daemon/src/dream/),
tested there.
"""
from __future__ import annotations

import re

import pytest

from tests.rust_consts import ROOT, str_const

# The claims prompt the daemon sends (what ships).
_DAEMON_PROMPTS = ROOT / "rust" / "daemon" / "src" / "dream" / "prompts.rs"


# ── the prompt artifacts ─────────────────────────────────────────────────


def test_the_naive_variant_extends_the_pre_ship_base_verbatim():
    """The unguarded comparison arm stays anchored to the base the guard
    was measured against — it is what the guard's "costs nothing" read
    rests on, so it must not silently acquire the speaker rule."""
    from pathlib import Path

    prompts = Path(__file__).resolve().parents[1] / "evals" / "prompts"
    # The v10 ARTIFACT, not `_BASE_SYSTEM_PROMPT`: the live base moved to
    # v12 on 2026-09-07 and the naive arm must stay what its gate measured.
    v10 = (prompts / "ku_op_prompt_v10_stance_update.txt").read_text(
        encoding="utf-8")
    text = (prompts / "assistant_facts_naive.txt").read_text(encoding="utf-8")
    assert text.startswith(v10), (
        "assistant_facts_naive.txt no longer opens with the pre-2026-09-05 "
        "base (the v10 artifact) verbatim — regenerate it instead of "
        "hand-editing")
    assert len(text) > len(v10)


def test_regenerating_would_reproduce_both_files_exactly():
    """The files are generated, so the generator is the thing under test:
    a regeneration must be a no-op on a clean tree. Asserted against the
    generator's own composition rather than by re-running it, so a
    hand-edited ``.txt`` fails here instead of being silently overwritten
    by the guard that is supposed to catch it."""
    from pathlib import Path

    g = _gen_module()
    prompts = Path(__file__).resolve().parents[1] / "evals" / "prompts"
    for name, text in g.FILES.items():
        assert (prompts / name).read_text(encoding="utf-8") == text, (
            f"{name} differs from what the generator would write — re-run "
            "`PYTHONPATH=. python evals/gen_assistant_facts_prompts.py`")


def test_importing_the_generator_does_not_rewrite_the_artifacts():
    """The module used to write on import, so any suite that imported it
    regenerated the committed prompts underneath its own assertions — a
    drifted artifact was repaired by the guard instead of failing it
    (found 2026-09-05). Writing is behind ``__main__`` now."""
    from pathlib import Path

    import importlib

    prompts = Path(__file__).resolve().parents[1] / "evals" / "prompts"
    names = ("assistant_facts_naive.txt", "assistant_facts_provenance.txt")
    stamps = {n: (prompts / n).stat().st_mtime_ns for n in names}
    # reload, not import: import_module is cached, so a cached module would
    # make this assertion pass without ever re-running the body.
    importlib.reload(_gen_module())
    assert {n: (prompts / n).stat().st_mtime_ns for n in names} == stamps


def test_only_the_provenance_variant_asks_for_a_speaker_field():
    from pathlib import Path
    prompts = Path(__file__).resolve().parents[1] / "evals" / "prompts"
    naive = (prompts / "assistant_facts_naive.txt").read_text(encoding="utf-8")
    prov = (prompts / "assistant_facts_provenance.txt").read_text(
        encoding="utf-8")
    assert "speaker" not in naive
    assert '"speaker":"user"' in prov.replace(" ", "")
    assert '"speaker":"assistant"' in prov.replace(" ", "")


# ── the worked examples must not name anything the bench measures ────────
#
# Review finding, 2026-09-05: the first cut of these prompts built its
# worked example around "Miss Bee Providore ... Bandung", which is the gold
# answer of LongMemEval question ``c4f10528`` — a single-session-assistant
# question in the measured slice, and a counted win for cortex, hybrid and
# cascade in BOTH variants. The prompt was handing the model an answer.
# These two tests are the guard that makes the class un-repeatable: every
# capitalised word in a worked example must be a registered invented token
# (or ordinary sentence English), and no registered token may occur
# anywhere in either dataset file.

# Ordinary sentence-initial / pronoun capitals that carry no identity. Any
# OTHER capitalised word must be registered in EXAMPLE_TOKENS, which is what
# forces the dataset check below to see it.
_SENTENCE_CAPITALS = frozenset({"Example", "Notes", "Output", "For", "I"})


def _gen_module():
    import importlib
    import sys
    from pathlib import Path
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "evals"))
    return importlib.import_module("gen_assistant_facts_prompts")


def _example_blocks():
    g = _gen_module()
    return {"naive": g.NAIVE_EXAMPLE, "provenance": g.PROVENANCE_EXAMPLE}


@pytest.mark.parametrize("which", ["naive", "provenance"])
def test_every_proper_noun_in_a_worked_example_is_a_registered_token(which):
    """Structural half of the guard — runs with or without the datasets. A
    new proper noun in an example cannot reach the prompt files without
    being registered, and registering it is what subjects it to the
    dataset check below."""
    import re

    block = _example_blocks()[which]
    for token in _gen_module().EXAMPLE_TOKENS:
        block = block.replace(token, " ")
    leftovers = sorted({
        m.group(0) for m in re.finditer(r"[A-Z][A-Za-z]*", block)
        if m.group(0) not in _SENTENCE_CAPITALS
    })
    assert leftovers == [], (
        f"unregistered proper noun(s) in the {which} example: {leftovers} — "
        "add them to EXAMPLE_TOKENS (which grep-checks them against the "
        "LongMemEval datasets) or rewrite the example")


@pytest.mark.parametrize("dataset", ["longmemeval_oracle.json",
                                     "longmemeval_s_cleaned.json"])
def test_no_worked_example_token_occurs_in_the_measured_dataset(dataset):
    """Evidence half of the guard. Streamed in chunks with an overlap — the
    ``_s`` file is ~277 MB and must not be read into RAM whole. Skipped when
    the (gitignored) data is absent; the structural test above still runs."""
    from pathlib import Path

    path = (Path(__file__).resolve().parents[1] / "evals" / "data" / dataset)
    if not path.exists():
        pytest.skip(f"{dataset} not present (evals/data is gitignored)")

    g = _gen_module()
    tokens = [t.encode("utf-8")
              for t in (*g.EXAMPLE_TOKENS, *g.BASE_EXAMPLE_TOKENS)]
    assert tokens, "EXAMPLE_TOKENS is empty — the guard would be vacuous"
    overlap = max(len(t) for t in tokens)
    counts = {t: 0 for t in tokens}
    prev = b""
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(8 << 20)
            if not chunk:
                break
            buf = prev + chunk
            for t in tokens:
                counts[t] += buf.count(t)
            prev = buf[-overlap:]
    hits = {t.decode(): n for t, n in counts.items() if n}
    assert hits == {}, (
        f"worked-example token(s) occur in {dataset}: {hits} — the prompt is "
        "naming content the bench measures; re-cut the example on invented "
        "names")


# ── the same guard, over the WHOLE shipped prompt ────────────────────────
#
# Review finding, 2026-09-05 (the shim-prompt fold). The two tests above
# scan `NAIVE_EXAMPLE` and `PROVENANCE_EXAMPLE` — the blocks the provenance
# change ADDED — while the comment above them claims they "make the class
# un-repeatable". They do not: the shipped prompt's base carries three worked
# examples of its own, written before the invented-token rule existed, and
# nothing was checking them. One of them named a LongMemEval answer
# (recorded 2026-09-05 in `KNOWN_CORPUS_COLLISIONS`; re-cut by the v12 base
# on 2026-09-07, so that dict is now empty and the scan below holds it
# empty), and it had been in the prompt every extractor received since
# 2026-08-01 — the sidecar, the shim, and every ladder rung alike, not only
# the shim path.
#
# The prompt uses ALL-CAPS for emphasis throughout ("COUNTS, TOTALS, AND
# QUANTITIES", "OMIT", "CURRENT"), so a caps-inclusive scan would need a
# ~20-entry exemption list per prompt that would rot faster than it guards.
# The scan is therefore over TITLECASE phrases — which is how names are
# written both here and in the corpus — and that limit is stated rather
# than implied away.

# Titlecase word, optional possessive, optionally chained. Non-ASCII
# initials included (the corpus carries accented names); ALL-CAPS runs
# deliberately excluded, see above.
_TITLECASE = re.compile(
    r"[A-Z\u00C0-\u00DE][a-z\u00DF-\u00FF]+(?:['\u2019][A-Za-z]+)?"
    r"(?:\s+[A-Z\u00C0-\u00DE][a-z\u00DF-\u00FF]+(?:['\u2019][A-Za-z]+)?)*")

# Ordinary sentence-initial capitals in the shipped prompt. Every OTHER
# titlecase phrase must be a registered token or a recorded pre-rule name.
_SHIPPED_SENTENCE_CAPITALS = frozenset({
    "Example", "Extract", "For", "Key", "Notes", "One", "Output", "Return",
    "Reuse", "The", "What", "When", "You",
})


def _shipped_titlecase() -> set:
    _SYSTEM_PROMPT = str_const("SYSTEM_PROMPT", _DAEMON_PROMPTS)
    g = _gen_module()
    text = _SYSTEM_PROMPT
    # Longest first, so "The Quillon Larder" goes before "Quillon Larder"
    # whatever order the two registries declare them in — the other order
    # would leave a bare "The" that the sentence-capital exemption now hides.
    for token in sorted((*g.EXAMPLE_TOKENS, *g.BASE_EXAMPLE_TOKENS),
                        key=len, reverse=True):
        text = text.replace(token, " ")
    return {m.group(0) for m in _TITLECASE.finditer(text)
            if m.group(0) not in _SHIPPED_SENTENCE_CAPITALS}


def test_every_titlecase_name_in_the_shipped_prompt_is_accounted_for():
    """Structural half, over the whole shipped prompt rather than the two
    blocks the provenance change added."""
    g = _gen_module()
    found = _shipped_titlecase()
    assert found, "no name found in the shipped prompt — the scan is vacuous"
    unaccounted = sorted(found - set(g.PRE_RULE_PROPER_NOUNS))
    assert unaccounted == [], (
        f"unregistered proper noun(s) in the shipped prompt: {unaccounted} — "
        "add them to EXAMPLE_TOKENS (which grep-checks them against the "
        "LongMemEval datasets) or rewrite the example")


def test_the_pre_rule_names_are_really_in_the_shipped_prompt():
    """The exemption list must stay a statement about the prompt, not a
    parking bay: every entry has to actually occur in it."""
    _SYSTEM_PROMPT = str_const("SYSTEM_PROMPT", _DAEMON_PROMPTS)
    g = _gen_module()
    absent = sorted(n for n in g.PRE_RULE_PROPER_NOUNS
                    if n not in _SYSTEM_PROMPT)
    assert absent == [], (
        f"listed as a pre-rule prompt name but absent from it: {absent}")
    extra = sorted(set(g.KNOWN_CORPUS_COLLISIONS) - set(g.PRE_RULE_PROPER_NOUNS))
    assert extra == [], (
        f"collision list names a phrase the prompt does not carry: {extra}")


@pytest.mark.parametrize("dataset", ["longmemeval_oracle.json",
                                     "longmemeval_s_cleaned.json"])
def test_the_shipped_prompts_names_hit_only_known_collisions(dataset):
    """Evidence half, over the whole shipped prompt.

    EQUALITY, not a subset: a newly contaminated name fails, and so does a
    listed collision that has stopped hitting. Both directions matter — an
    allowlist nobody can retire is how a disclosure turns into decoration.
    """
    from pathlib import Path

    path = (Path(__file__).resolve().parents[1] / "evals" / "data" / dataset)
    if not path.exists():
        pytest.skip(f"{dataset} not present (evals/data is gitignored)")

    g = _gen_module()
    names = sorted(_shipped_titlecase())
    probes = [n.encode("utf-8") for n in names]
    assert probes, "no name reaches the scan — vacuous"
    overlap = max(len(p) for p in probes)
    counts = {p: 0 for p in probes}
    prev = b""
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(8 << 20)
            if not chunk:
                break
            buf = prev + chunk
            for p in probes:
                counts[p] += buf.count(p)
            prev = buf[-overlap:]
    hits = sorted(p.decode() for p, n in counts.items() if n)
    assert hits == sorted(g.KNOWN_CORPUS_COLLISIONS), (
        f"shipped-prompt name(s) occur in {dataset}: {hits}; known and "
        f"allowed: {sorted(g.KNOWN_CORPUS_COLLISIONS)}. A name not on that "
        "list means the SHIPPED prompt is handing the model content the "
        "bench measures. A listed one that no longer hits means the debt is "
        "paid: delete its entry.")
