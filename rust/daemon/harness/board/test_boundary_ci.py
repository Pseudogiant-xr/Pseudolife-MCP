"""The CI entry for board.boundary: every selection CI names, on the job's own server.

The Linux cli-store parity shard's "Board database regressions" step runs
this file. The batch's harness reader (``ops/harness_selection.py``, loaded
from the controller's own checkout) admits a parity pytest file that
``rust/ci/harness-test-selections.json`` classifies as native, so this file
is that step's command; the work is ``board.boundary.main``, unchanged, and
nothing here repeats its logic.

Inside GitHub Actions it never passes by skipping: an unset or missing test
executable, a refused server and a failed or empty selection each fail it.
Outside GitHub Actions it skips, naming how to run the selections on a dev
box.
"""
from __future__ import annotations

import os
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

from board import boundary  # noqa: E402

# The daemon storage test executable the Fixtures job built, as the step
# lays it out (absolute, or relative to the repository root).
TEST_BIN_ENV = "PL_BOARD_BOUNDARY_TEST_BIN"


def test_every_ci_selection_passes_on_the_jobs_own_server(capsys):
    if os.environ.get("GITHUB_ACTIONS") != "true":
        pytest.skip("runs only in the Linux cli-store parity step; on a dev box run "
                    "`python -m board.boundary --ci` from rust/daemon/harness")
    value = os.environ.get(TEST_BIN_ENV, "").strip()
    if not value:
        pytest.fail(f"{TEST_BIN_ENV} is unset: the step names the daemon storage test executable")
    binary = Path(value) if Path(value).is_absolute() else boundary.REPO / value
    if not binary.is_file():
        pytest.fail(f"{TEST_BIN_ENV}={value}: no daemon storage test executable there")
    try:
        code = boundary.main(["--ci", "--ci-fixture", "--test-bin", str(binary)])
    except SystemExit as refusal:
        pytest.fail(f"board.boundary refused to run: {refusal}")
    # board.boundary printed each selection's output, redacted as it came,
    # and a summary; keep it in the report and name the outcome per selection.
    out = capsys.readouterr().out
    sys.stdout.write(out)
    summary = [line for line in out.splitlines() if line.startswith("board.boundary ")
               and (line.endswith(": passed") or ": FAILED: " in line)]
    if code != 0:
        pytest.fail("board.boundary failed (its redacted output is under Captured stdout):\n"
                    + "\n".join(summary))
