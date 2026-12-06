"""Select ordinary-PR golden rows from their Rust source owners.

Unknown runtime paths widen the selection. Nothing here imports product code
or evaluates a row while the scope job decides which work is needed.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path, PurePosixPath
import subprocess

ROOT = Path(__file__).resolve().parents[2]
ROWS = ("mail", "hook", "episode", "lease", "lease_operator", "transfer", "test_login", "doctor",
        "connect", "maintainer", "maintainer_setup", "coordination_recovery", "invite", "pair",
        "move", "tunnel", "console", "expose", "restore", "conductor_watch", "update", "audit",
        "backup", "migrate_flat")
# These rows need database seeders or the packaged PostgreSQL fixture.
POSTGRES_ROWS = ("lease", "lease_operator", "transfer", "test_login", "maintainer", "invite",
                 "audit", "backup", "migrate_flat")


def rows_for(path: str, owners: dict[str, tuple[str, ...]]) -> tuple[str, ...]:
    # Match the port's existing Rust command ownership map; unknown shared
    # shim code reaches every row, as it does in the full parity selector.
    # ``owners`` mapped the deleted Python package's sources to rows and is
    # unused now; the signature stays because ops/integrate.py runs a batch
    # base's copy of this file and calls it with two arguments.
    from parity_scope import SHIM_COMMANDS, harness_imports, is_docs, row_of
    parts = PurePosixPath(path).parts
    if not parts or path in ("pyproject.toml", "rust/Cargo.toml", "rust/Cargo.lock"):
        return ROWS
    if path.startswith("rust/cli_harness/"):
        if len(parts) == 4 and parts[2] in ("rows", "goldens", "specs"):
            row = row_of(parts[2], parts[3])
            if row in ROWS:
                return (row,)
        return ROWS
    if path.startswith("rust/shim/"):
        if len(parts) > 4 and parts[2:4] == ("src", "cli"):
            return SHIM_COMMANDS.get(parts[4], ROWS)
        return ROWS
    if path.startswith("rust/daemon/") and not path.startswith("rust/daemon/harness/"):
        # This row invokes the sibling native daemon to migrate the bank.
        return ("migrate_flat",)
    if path.startswith("rust/ci/ci_budget"):
        return ()  # Numeric limits, approvals and their reader are not CLI inputs.
    if path.startswith(("rust/shared/", "rust/ci/")) or path == ".github/workflows/rust.yml":
        return ROWS
    if path.startswith("tests/"):
        return ROWS if parts[-1] == "__init__.py" or len(parts) > 1 and parts[1].removesuffix(".py") in harness_imports("tests") else ()
    if is_docs(path) or path.startswith(("frontend/", "changelog.d/", ".github/")):
        return ()
    # Other production and deployment inputs may be consumed by a CLI row.
    return ROWS


def skipped_rows() -> tuple[str, ...]:
    """The rows this precheck never replays: those no shard replays and
    those only the batch's Linux parity shard does."""
    from parity_scope import LINUX_ONLY_ROWS, UNREPLAYED_ROWS
    return UNREPLAYED_ROWS + LINUX_ONLY_ROWS


def select(files: list[str] | None) -> dict:
    """The rows whose committed goldens this PR replays.

    Since the Python freeze (14 November 2026) nothing here compares against
    a live Python oracle: the frozen judge probes left CI (``judges`` is
    always empty), and so did the rows whose only CI replay read a recording
    made from the oracle in the same run (parity_scope.UNREPLAYED_ROWS).

    Windows replays none (maintainer ruling, 30 November 2026): every
    Windows-only catch had been a stale Windows recording fixed by a
    re-record, and the batch's parity matrix replays each row its diff
    reaches on both systems. ``windows`` stays in the plan, always empty,
    for pr_precheck_run.py's schema.

    The rows only the batch's Linux parity shard replays
    (parity_scope.LINUX_ONLY_ROWS) stay out too: they need pg_dump and a
    disposable PostgreSQL this job does not set up for them.
    """
    reached = set(ROWS) if files is None else {row for path in files for row in rows_for(path, {})}
    linux = [row for row in ROWS if row in reached and row not in skipped_rows()]
    return {"schema": 1, "linux": linux, "windows": [], "judges": []}


def changed_files() -> list[str] | None:
    try:
        result = subprocess.run(["git", "diff", "--no-renames", "--name-only", "HEAD^1", "HEAD"],
                                cwd=ROOT, capture_output=True, text=True, timeout=60)
        return result.stdout.splitlines() if result.returncode == 0 else None
    except (OSError, subprocess.SubprocessError):
        return None


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--github-output", type=Path, required=True)
    options = parser.parse_args(argv)
    value = select(changed_files())
    platform = "windows" if os.name == "nt" else "linux"
    with options.github_output.open("a", encoding="utf-8") as output:
        output.write(f"precheck={json.dumps(value, separators=(',', ':'))}\n")
        output.write(f"enabled={str(bool(value[platform] or value['judges'])).lower()}\n")
        output.write(f"golden={str(bool(value[platform])).lower()}\n")
        output.write(f"judges={str(bool(value['judges'])).lower()}\n")
        output.write(f"full_runtime={str(bool(value['judges']) or bool(set(value[platform]) & set(POSTGRES_ROWS))).lower()}\n")
        output.write(f"test_login={str('test_login' in value[platform]).lower()}\n")
    print(json.dumps(value))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
