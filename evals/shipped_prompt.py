"""The daemon's shipped extraction prompt and its assistant-facts blocks.

Read from the Rust daemon's source (``rust/daemon/src/dream/prompts.rs``),
the prompt the daemon actually sends, so the eval prompt generators
(``gen_shim_prompt.py``, ``gen_assistant_facts_prompts.py``) compose from
what ships rather than from a copy.

The three assistant-facts blocks are the tail of ``SYSTEM_PROMPT``, in this
order, each starting at its heading; the example runs to the prompt's end.
``blocks`` cuts them there and raises when a heading is missing, repeated or
out of order, so a refactor of the prompt fails the generators' tests
instead of silently composing less. tests/test_shim_prompt.py also checks
each cut by the blocks' own shape (the rule carries no worked example; the
example's output is JSON whose every claim names its speaker), which does
not depend on the headings listed here.
"""
from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tests.rust_consts import str_const  # noqa: E402  (needs ROOT on sys.path)

PROMPTS_RS = ROOT / "rust" / "daemon" / "src" / "dream" / "prompts.rs"

# Each block's first words, in the order the prompt carries them.
HEADINGS = (
    "THE ASSISTANT'S OWN STATEMENTS ARE FACTS TOO:",
    "NAME THE SPEAKER WHERE THE NOTE MAKES IT KNOWABLE:",
    "Example. Notes: [7] assistant:",
)


def blocks(prompt: str) -> tuple[str, str, str]:
    """The instruction, the speaker rule and the provenance example: the
    prompt's tail, cut at each heading."""
    starts = []
    for heading in HEADINGS:
        count = prompt.count(heading)
        if count != 1:
            raise ValueError(f"the shipped prompt carries {heading!r} {count} times, not once")
        starts.append(prompt.index(heading))
    if starts != sorted(starts):
        raise ValueError("the shipped prompt's assistant-facts blocks are out of order")
    ends = starts[1:] + [len(prompt)]
    instruction, speaker_rule, example = (prompt[start:end] for start, end in zip(starts, ends))
    return instruction, speaker_rule, example


SYSTEM_PROMPT = str_const("SYSTEM_PROMPT", PROMPTS_RS)
ASSISTANT_FACTS_INSTRUCTION, ASSISTANT_SPEAKER_RULE, ASSISTANT_PROVENANCE_EXAMPLE = blocks(SYSTEM_PROMPT)
