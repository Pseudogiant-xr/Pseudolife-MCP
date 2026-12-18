"""Archived rows may be restored locally, but must stay out of the index."""
import json
import subprocess
from pathlib import Path

import pytest

from evals import prompt_lift_audit as audit

ROOT = Path(__file__).resolve().parents[1]
ARCHIVE = json.loads((ROOT / "evals/archived-transcripts.json").read_text(encoding="utf-8"))


def test_archived_transcripts_are_untracked():
    tracked = subprocess.check_output(
        ["git", "ls-files", "--", "evals/results"], cwd=ROOT, text=True
    ).splitlines()
    archived = {row["path"] for row in ARCHIVE["files"]}
    assert archived.isdisjoint(tracked), sorted(archived.intersection(tracked))


def test_audit_requires_all_archived_longmemeval_rows(tmp_path, monkeypatch):
    monkeypatch.setattr(audit, "RESULTS", tmp_path)
    rows = [Path(row["path"]).name for row in ARCHIVE["files"]
            if Path(row["path"]).match("longmemeval-*.jsonl")]
    for name in rows[2:]:
        (tmp_path / name).touch()
    monkeypatch.setattr(audit, "leave_one_out", lambda: pytest.fail("started incomplete audit"))
    with pytest.raises(SystemExit, match="2 missing.*python evals/restore_transcripts.py"):
        audit.main()
    for name in rows[:2]:
        (tmp_path / name).touch()
    audit.require_transcripts()
