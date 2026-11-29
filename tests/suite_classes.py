"""The list of ``tests/test_*.py`` files.

Python is frozen since 14 November 2026 (maintainer ruling). The test files
that exercised only the frozen package were classified ``frozen`` and left
out of every run; they were deleted on 29 November 2026, so every listed
file is ``live`` and every run collects it. ``tests/suite_classes.txt`` keeps
one ``live <file>`` line per test file, and ``tests/test_suite_classes.py``
fails when a test file is unlisted or a listed one is missing, so a new test
file adds its own line in the pull request that adds it, and a deleted one
removes its line. ``rust/ci/package_absent.py`` reads the list.

Standard library only.
"""
from __future__ import annotations

from pathlib import Path

CLASSES_FILE = Path(__file__).resolve().with_name("suite_classes.txt")
CLASSES = ("live",)


def load(path: Path = CLASSES_FILE) -> dict[str, str]:
    """``{file name: class}``; ``ValueError`` naming the line for a malformed
    or repeated entry."""
    classes: dict[str, str] = {}
    for number, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split()
        if len(parts) != 2 or parts[0] not in CLASSES or not (
                parts[1].startswith("test_") and parts[1].endswith(".py") and "/" not in parts[1]):
            raise ValueError(f"{path.name}:{number}: want 'live test_<name>.py', got {raw!r}")
        if parts[1] in classes:
            raise ValueError(f"{path.name}:{number}: {parts[1]} is classified twice")
        classes[parts[1]] = parts[0]
    return classes
