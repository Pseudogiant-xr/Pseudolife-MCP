"""The shipped extraction prompt is the measured artifact, byte for byte.

The daemon's claims prompt (``SYSTEM_PROMPT`` in
``rust/daemon/src/dream/prompts.rs``) is what every extraction request
carries. Two committed artifacts were measured as that prompt: the v12
op-prompt (its base) and ``assistant_facts_provenance.txt`` (the whole
shipped text, base plus the assistant-facts blocks). The byte-exact pins of
each ``evals/prompts/ku_op_prompt_*.txt`` against the frozen ``op_probe``
construction were deleted with that probe; the committed files are now the
source, edited in place.
"""
from pathlib import Path

from tests.rust_consts import str_const

ROOT = Path(__file__).resolve().parents[1]
PROMPTS = ROOT / "evals" / "prompts"
DAEMON_PROMPTS = ROOT / "rust" / "daemon" / "src" / "dream" / "prompts.rs"


def test_the_prompt_base_is_the_measured_v12_artifact():
    """The v12 example re-cut ship (2026-09-07, after the v10 stance ship
    of 2026-08-14): the base of the live extraction prompt must be
    byte-identical to the artifact its gates measured (op-probe + paired
    ladder + paired same-window KU-oracle vs the v10 arm; verdicts
    prompt-recut-v12-ku-paired-verdict.json and
    ladder-v12recut-paired-verdict.json). Any drift between what runs
    and what was measured re-opens the gap the verdict artifacts exist
    to close.

    Since 2026-09-05 the measured op-prompt text is the BASE of the
    shipped prompt rather than all of it: the assistant-facts blocks are
    appended after their own ladder gate. The append is an append, so
    nothing in the base may be edited or reordered on its way in."""
    base = (PROMPTS / "ku_op_prompt_v12_count_source_example.txt").read_text(encoding="utf-8")
    shipped = str_const("SYSTEM_PROMPT", DAEMON_PROMPTS)
    assert shipped.startswith(base)
    assert len(shipped) > len(base)


def test_the_provenance_variant_is_the_shipped_prompt():
    """The provenance variant SHIPPED on 2026-09-05, so the measured
    artifact and the live constant are one string. Pinned byte-exact: an
    edit to the daemon's prompt that does not reach the file (or the
    reverse) means the ladder gate and the 164-question run describe a
    prompt that is not the one running. ``evals/claude_shim.py`` also
    recognises the daemon's requests by this file's text."""
    path = PROMPTS / "assistant_facts_provenance.txt"
    assert path.read_text(encoding="utf-8") == str_const("SYSTEM_PROMPT", DAEMON_PROMPTS), (
        "assistant_facts_provenance.txt is no longer the shipped prompt; "
        "change the daemon's SYSTEM_PROMPT and the file together")
