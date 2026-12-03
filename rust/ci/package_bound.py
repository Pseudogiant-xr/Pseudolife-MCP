"""The tests that still need the frozen Python package, as pytest arguments.

CI's Python lanes install the test tooling only (requirements-tests.txt);
package-bound-tests.txt lists the tests that still import the frozen package
and its dependencies, until the package's deletion pull request removes or
ports them. The Linux test job runs them in a step of their own.

    python rust/ci/package_bound.py leave-out
        prints the arguments that leave them out of a directory run, one per
        line: --ignore for a listed file, --deselect for a listed test.
    python rust/ci/package_bound.py run
        prints the listed files and tests, one per line, for the step that
        runs them.
    python rust/ci/package_bound.py no-skips JUNIT
        fails, naming each one, when that step's junit report records a
        skipped test that package-bound-may-skip.txt does not name: the step
        exists to run them, so a skip is lost cover. The cases that file
        names skip on any clean checkout, because their data is gitignored.

pytest applies --ignore only while it walks a directory, never to a file
named on its command line, and --deselect drops every test whose node id
starts with the entry; tests/test_ci_package_bound.py keeps the list safe
for both.
"""
from __future__ import annotations

import sys
import xml.etree.ElementTree as ElementTree
from pathlib import Path

LIST = Path(__file__).resolve().with_name("package-bound-tests.txt")
MAY_SKIP = Path(__file__).resolve().with_name("package-bound-may-skip.txt")


def _lines(text: str) -> list[str]:
    return [line.strip() for line in text.splitlines() if line.strip() and not line.strip().startswith("#")]


def entries(text: str | None = None) -> list[str]:
    """The listed files and tests, comments and blank lines left out."""
    found = _lines(LIST.read_text(encoding="utf-8") if text is None else text)
    if not found:
        raise SystemExit(f"{LIST.name} lists no test; the package-bound step would run nothing")
    return found


def may_skip(text: str | None = None) -> set[str]:
    """The node ids (parameters included) the package-bound step lets skip."""
    return set(_lines(MAY_SKIP.read_text(encoding="utf-8") if text is None else text))


def leave_out(listed: list[str]) -> list[str]:
    """The pytest arguments that leave the listed tests out of a directory run."""
    arguments = []
    for entry in listed:
        arguments += ["--deselect", entry] if "::" in entry else ["--ignore", entry]
    return arguments


def skipped(junit: Path) -> list[str]:
    """The tests a pytest junit report records as skipped, as node ids of
    module-level tests (tests/test_x.py::test_y[param])."""
    found = []
    for case in ElementTree.parse(junit).iter("testcase"):
        if case.find("skipped") is not None:
            module = case.get("classname", "").replace(".", "/")
            found.append(f"{module}.py::{case.get('name', '')}")
    return found


def main(argv: list[str]) -> int:
    if len(argv) == 2 and argv[0] == "no-skips":
        allowed = may_skip()
        lost = [test for test in skipped(Path(argv[1])) if test not in allowed]
        for test in lost:
            print(f"skipped in the package-bound step: {test}", file=sys.stderr)
        return 1 if lost else 0
    if argv not in (["leave-out"], ["run"]):
        print("usage: package_bound.py leave-out|run|no-skips JUNIT", file=sys.stderr)
        return 2
    listed = entries()
    print("\n".join(leave_out(listed) if argv == ["leave-out"] else listed))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
