"""A ledger row never offers a comparison nobody can run any more as evidence.

The parity register and the divergence ledger cite harness runs. When a
runner goes, the rows that cite it still read as if a reader could repeat the
run (#2480: about 70 rows after the Python daemon was deleted). So a row or a
section text that names a harness script that is gone, or a runner that still
exists but has lost its comparison with Python, must say so.

A name is a citation only as a script's file name; the words around it are
never judged. What the row says instead, the run it records and today's Rust
tests, is for its author and reviewer.
"""

import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
LEDGERS = (ROOT / "rust/parity", ROOT / "rust/daemon/divergences")
HARNESSES = [ROOT / "rust" / name for name in ("daemon/harness", "cli_harness", "extractor_harness", "ci")]
# A script cited with its harness folder, or bare with a name only a harness
# used. Other bare names are Python sources of the deleted package, which the
# rows cite as the behaviour's origin.
SCRIPT = re.compile(r"(?:[\w-]+/)*(?:harness|cli_harness|extractor_harness|rust/ci)/(?:[\w-]+/)*[\w-]+\.py\b"
                    r"|(?<![\w/.-])(?:w2[de]_\w+|mcp_(?:ci|run)|record_routes|gen_\w+)\.py\b")
# Runners that exist but no longer compare with Python.
RETIRED = re.compile(r"\bw2e\.py\b|\bw2e scenarios?\b|\bboard/run\.py\b|\brun\.py`? live\b")
SAID = re.compile(r"cannot be run\s+again|retired in December 2026 \(#1378|removed \(#2547\)")
# Rows whose citation still holds, with what makes it hold.
STILL_TRUE = {
    "w2-d-get-api-search/entries-access-count-persistence.md": "w2e.py's clean-exit checks still run",
    "w2-d-get-api-search/memory-stats-counters-persisted-in-cms.md": "w2e.py's counters-restore still runs",
    "write-path-w2-e/entries-embedding-entries-surprise.md": "cites the comparator's tolerances, not a run",
}


def scripts() -> set[str]:
    return {path.name for folder in HARNESSES for path in folder.rglob("*.py")}


def unsupported(text: str, present: set[str]) -> list[str]:
    """The citations in one row or section that a reader can no longer follow."""
    if SAID.search(text):
        return []
    gone = [name for name in SCRIPT.findall(text) if name.rsplit("/", 1)[-1] not in present]
    return sorted(set(gone) | set(RETIRED.findall(text)))


def rows() -> list[Path]:
    # README.md is the divergence index, not an entry.
    return [path for ledger in LEDGERS for path in sorted(ledger.rglob("*.md"))
            if path != ledger / "README.md"]


def test_every_ledger_row_says_when_its_evidence_cannot_be_repeated():
    present, wrong = scripts(), {}
    for path in rows():
        if path.is_relative_to(LEDGERS[1]) and path.relative_to(LEDGERS[1]).as_posix() in STILL_TRUE:
            continue
        if found := unsupported(path.read_text(encoding="utf-8"), present):
            wrong[path.relative_to(ROOT).as_posix()] = found
    assert not wrong, (
        "these ledger rows cite a harness script or comparison that is gone. Say in the row what was "
        "compared, in which pull request, and that it \"cannot be run again\", and name the Rust test that "
        f"holds the behaviour today or the issue that records the gap: {wrong}")


def test_the_exceptions_are_rows_that_need_one():
    present = scripts()
    for name in STILL_TRUE:
        path = LEDGERS[1] / name
        assert path.is_file(), f"{name} is gone: remove its exception"
        assert unsupported(path.read_text(encoding="utf-8"), present), f"{name} needs no exception any more"


@pytest.mark.parametrize("text, found", [
    # Gone scripts, by path and by bare name.
    ("compared by `daemon/harness/w2d_console.py live`", ["daemon/harness/w2d_console.py"]),
    ("`w2e_hooks.py` compares the answer", ["w2e_hooks.py"]),
    ("recorded (`harness/record_routes.py --check`)", ["harness/record_routes.py"]),
    # Runners that lost their comparison.
    ("`w2e.py` compares both daemons", ["w2e.py"]),
    ("the `documents-*` w2e scenarios compare them", ["w2e scenarios"]),
    ("`daemon/harness/board/run.py live` compares every step", ["board/run.py"]),
    ("a run of `daemon/harness/run.py live --only x`", ["run.py live"]),
    # The same citations as records.
    ("`w2e_hooks.py` compared it in #1; that comparison cannot be run again", []),
    ("`w2e_hooks.py` compared it in #1 and cannot be run\nagain", []),
    ("`w2e.py` cases, whose recordings were retired in December 2026 (#1378, reachable at `a`)", []),
    # Legitimate near misses: a script that exists, a golden replay, a source
    # of the deleted Python package and a Rust file.
    ("the case in `daemon/harness/run.py` replays its golden", []),
    ("`mcp_server.py` and `web/api.py` serve it", []),
    ("`rust/ci/parity_scope.py` maps it", []),
    ("`rust/daemon/src/routes/hook.rs` serves it live", []),
])
def test_only_a_citation_that_cannot_be_followed_is_named(text, found):
    assert unsupported(text, scripts()) == found
