"""Restore archived Python-engine rows from Git without checkout filters."""
import hashlib
import json
import os
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def restore(commit, row):
    path = ROOT / row["path"]
    try:
        data = path.read_bytes()
    except FileNotFoundError:
        data = subprocess.check_output(
            ["git", "cat-file", "blob", f"{commit}:{row['path']}"], cwd=ROOT)
        if hashlib.sha256(data).hexdigest() != row["sha256"]:
            raise SystemExit(f"Git blob for {path.name} does not match the manifest.")
        # Publish only a closed, complete file. A concurrent restore may win.
        with tempfile.TemporaryDirectory(dir=path.parent) as folder:
            staged = Path(folder) / "rows.tmp"
            with staged.open("xb") as output:
                output.write(data)
                output.flush()
                os.fsync(output.fileno())
            try:
                os.link(staged, path)
            except FileExistsError:
                pass
        data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != row["sha256"]:
        raise SystemExit(f"Unexpected content at {path}. Move it aside before retrying.")


def main():
    manifest = Path(__file__).with_name("archived-transcripts.json")
    archive = json.loads(manifest.read_text(encoding="utf-8"))
    for row in archive["files"]:
        restore(archive["commit"], row)
    print(f"Verified {len(archive['files'])} archived transcripts.")


if __name__ == "__main__":
    main()
