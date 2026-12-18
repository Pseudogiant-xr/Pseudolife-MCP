"""Archived rows may be restored locally, but must stay out of the index."""
import hashlib
import json
import subprocess
from pathlib import Path

import pytest

from evals import prompt_lift_audit as audit
from evals import restore_transcripts as restore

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


@pytest.mark.parametrize("winner", [b"partial", b"complete\n"])
def test_restore_checks_concurrent_destination(tmp_path, monkeypatch, winner):
    data = b"complete\n"
    target = tmp_path / "rows.jsonl"
    row = {"path": target.name, "sha256": hashlib.sha256(data).hexdigest()}
    monkeypatch.setattr(restore, "ROOT", tmp_path)

    def concurrent_write(*args, **kwargs):
        target.write_bytes(winner)
        return data

    monkeypatch.setattr(restore.subprocess, "check_output", concurrent_write)
    if winner == data:
        restore.restore("a" * 40, row)
    else:
        with pytest.raises(SystemExit, match="Unexpected content"):
            restore.restore("a" * 40, row)
    assert target.read_bytes() == winner
    assert list(tmp_path.iterdir()) == [target]


def test_interrupted_restore_can_retry(tmp_path, monkeypatch):
    data = b"complete\n"
    row = {"path": "rows.jsonl", "sha256": hashlib.sha256(data).hexdigest()}
    monkeypatch.setattr(restore, "ROOT", tmp_path)
    monkeypatch.setattr(restore.subprocess, "check_output", lambda *a, **kw: data)
    write = Path.write_bytes

    def interrupt(path, content):
        write(path, content[:2])
        raise InterruptedError

    with monkeypatch.context() as patch:
        patch.setattr(Path, "write_bytes", interrupt)
        with pytest.raises(InterruptedError):
            restore.restore("a" * 40, row)
    assert not list(tmp_path.iterdir())
    restore.restore("a" * 40, row)
    assert (tmp_path / "rows.jsonl").read_bytes() == data
