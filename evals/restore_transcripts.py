"""Restore archived Python-engine rows from Git without checkout filters."""
import hashlib
import json
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def main():
    archive = json.loads(Path(__file__).with_name("archived-transcripts.json").read_text(
        encoding="utf-8"))
    for row in archive["files"]:
        path = ROOT / row["path"]
        if path.exists():
            data = path.read_bytes()
        else:
            data = subprocess.check_output(
                ["git", "cat-file", "blob", f"{archive['commit']}:{row['path']}"], cwd=ROOT)
        if hashlib.sha256(data).hexdigest() != row["sha256"]:
            raise SystemExit(f"Unexpected content at {row['path']}. Check it before retrying.")
        if not path.exists():
            with path.open("xb") as output:
                output.write(data)
    print(f"Verified {len(archive['files'])} archived transcripts.")


if __name__ == "__main__":
    main()
