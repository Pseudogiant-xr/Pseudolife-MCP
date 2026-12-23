"""A ledger row never offers a comparison nobody can run any more as evidence.

The parity register and the divergence ledger cite harness runs. When a
runner goes, the rows that cite it still read as if a reader could repeat the
run (#2480: about 100 rows after the Python daemon was deleted). So a sentence
that cites a harness script that is gone, or the comparison with Python of a
runner that is still there, says that it cannot be run again, or the sentence
after it does. Each citation needs that for itself: one in the same row for
another script does not count.

What is a citation, exactly:
- a script with its folder, looked up at that path;
- a script without a folder whose name only a harness used (`BARE`). Other
  bare names are sources of the deleted Python package, which the rows cite
  as a behaviour's origin;
- a runner that exists, with the words that say which of its modes is meant
  (`LIVE`). `board/run.py golden`, a replay by `run.py` and a `w2e.py`
  scenario that still runs are fine.
"""

import ast
import re
from functools import cache
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
LEDGERS = (ROOT / "rust/parity", ROOT / "rust/daemon/divergences")
HARNESSES = [ROOT / "rust" / name for name in ("daemon/harness", "cli_harness", "extractor_harness")]
FOLDERS = r"(?:[\w-]+/)*(?:harness|cli_harness|extractor_harness|rust/ci|evals/rust_port)/(?:[\w-]+/)*"
BARE = r"(?:w2[de]_\w+|gen_\w+|record_\w+|mcp_(?:ci|run)|shadow_compare)"
SCRIPT = re.compile(rf"{FOLDERS}[\w-]+\.py\b|(?<![\w/.-]){BARE}\.py\b")
LIVE = re.compile(r"\bw2e\.py\b(?!::)|\bw2e\s+scenarios?\b|\bboard/run\.py\b(?!`?\s+golden\b)"
                  r"|(?<!board/)\brun\.py`?\s+live\b")
SAID = re.compile(r"\bcannot be run\s+again\b|\bretired in December 2026 \(#1378|\bremoved \(#2547\)")
# A full stop before a capital, a code span or a bracket; a table cell; an empty line.
SENTENCE = re.compile(r"(?<=[^\s.]\.)\s+(?=[A-Z`*\"(#])|(?<!\\)\||\n\s*\n")


@cache
def w2e_scenarios() -> frozenset[str]:
    """The scenarios w2e.py can still run: its own table's keys, and those of
    the table w2e_queue_judges.scenarios() returns."""
    def body(name: str) -> list[ast.stmt]:
        return ast.parse((ROOT / "rust/daemon/harness" / name).read_text(encoding="utf-8")).body
    (own,) = [node.value for node in body("w2e.py")
              if isinstance(node, ast.AnnAssign) and getattr(node.target, "id", None) == "SCENARIOS"]
    (judges,) = [node.body[-1].value for node in body("w2e_queue_judges.py")
                 if isinstance(node, ast.FunctionDef) and node.name == "scenarios"]
    return frozenset(key.value for table in (own, judges) for key in table.keys)


def there(script: str) -> bool:
    if "/" in script:  # the ledgers write paths from the root, from rust/ and from rust/daemon/
        return any((ROOT / start / script).is_file() for start in ("", "rust", "rust/daemon"))
    return any(True for folder in HARNESSES for _ in folder.rglob(script))


def unsupported(text: str) -> list[str]:
    """The citations in one row or section that a reader can no longer follow."""
    sentences = [part for part in SENTENCE.split(text) if part.strip()]
    runs = re.compile(rf"(?<![\w-])(?:{'|'.join(sorted(w2e_scenarios(), key=len, reverse=True))})(?![\w-])")
    found = []
    for sentence, after in zip(sentences, [*sentences[1:], ""]):
        cited = [script for script in SCRIPT.findall(sentence) if not there(script)]
        if not runs.search(sentence):
            cited += LIVE.findall(sentence)
        if cited and not SAID.search(sentence) and not SAID.search(after):
            found += cited
    return list(dict.fromkeys(found))


def test_every_ledger_row_says_when_its_evidence_cannot_be_repeated():
    # README.md is the divergence index, not an entry.
    rows = [path for ledger in LEDGERS for path in sorted(ledger.rglob("*.md")) if path != ledger / "README.md"]
    wrong = {path.relative_to(ROOT).as_posix(): found for path in rows
             if (found := unsupported(path.read_text(encoding="utf-8")))}
    assert not wrong, (
        "these ledger rows cite a harness script that is gone, or a comparison with the deleted Python daemon. "
        "Say beside the citation what was compared, in which pull request, and that it \"cannot be run again\", "
        "and name the Rust test that holds the behaviour today or the issue that records the gap. For a check "
        "that still runs, name it: `board/run.py golden`, or the w2e.py scenario "
        f"({', '.join(sorted(w2e_scenarios())[:3])}, ...). Rows: {wrong}")


def test_the_scenarios_that_still_run_are_found():
    assert {"counters-restore", "search-after-restart", "junk-shadow"} <= w2e_scenarios()


@pytest.mark.parametrize("text, found", [
    # Scripts that are gone, by path and by bare name.
    ("compared by `daemon/harness/w2d_console.py live`", ["daemon/harness/w2d_console.py"]),
    ("`w2e_hooks.py` compares the answer", ["w2e_hooks.py"]),
    ("recorded (`harness/record_routes.py --check`)", ["harness/record_routes.py"]),
    ("`record_maintenance.py` writes it", ["record_maintenance.py"]),
    ("run `python -m pytest evals/rust_port/test_phase1_inventory.py -q`", ["evals/rust_port/test_phase1_inventory.py"]),
    # A path is looked up as written, whatever another folder holds.
    ("`rust/cli_harness/run.py` replays it", ["rust/cli_harness/run.py"]),
    # Comparisons with Python by runners that are still there.
    ("`w2e.py` compares both daemons", ["w2e.py"]),
    ("the `documents-*` w2e scenarios compare them", ["w2e scenarios"]),
    ("`daemon/harness/board/run.py live` compares every step", ["board/run.py"]),
    ("a run of `daemon/harness/run.py live --only x`", ["run.py live"]),
    # The same citations as records, in the sentence or right after it.
    ("`w2e_hooks.py` compared it in #1; that comparison cannot be run again", []),
    ("`w2e_hooks.py` compared it in #1 and cannot be run\nagain", []),
    ("`w2d_console.py` compared it in #1. That comparison cannot be run again.", []),
    ("`w2e.py` cases, whose recordings were retired in December 2026 (#1378, reachable at `a`)", []),
    # A statement about one comparison excuses no other.
    ("`w2e_hooks.py` compared it; it cannot be run again. It covered the caps. Run `w2e_documents.py` for the rest.",
     ["w2e_documents.py"]),
    # Legitimate near misses: checks that still run, a script that exists, a
    # source of the deleted package and a Rust file.
    ("`rust/daemon/harness/board/run.py golden --only mail` replays it", []),
    ("`w2e.py` `search-after-restart` checks it", []),
    ("`rust/daemon/harness/w2e.py::compare_numeric` bounds it", []),
    ("the case in `daemon/harness/run.py` replays its golden", []),
    ("`harness/run.py` and `rust/ci/parity_scope.py` map it", []),
    ("`mcp_server.py` and `web/api.py` serve it", []),
    ("`rust/daemon/src/routes/hook.rs` serves it live", []),
])
def test_only_a_citation_that_cannot_be_followed_is_named(text, found):
    assert unsupported(text) == found
