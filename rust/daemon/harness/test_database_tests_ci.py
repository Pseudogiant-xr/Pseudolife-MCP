"""The CI entry for database_tests.py: the database tests (#2504), in a step of their own.

The Linux cli-startup parity shard's "Daemon and client database tests" step
runs this file. The batch's harness reader (``ops/harness_selection.py``,
loaded from the controller's own checkout) admits a parity pytest file that
``rust/ci/harness-test-selections.json`` classifies as native, so this file is
that step's command and ``database_tests.main`` does the work.

In GitHub Actions it never skips: a variable the step should set is a failure.
"""
from __future__ import annotations

import os
from pathlib import Path
import sys

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))

import database_tests  # noqa: E402


def test_every_database_test_passes_on_the_jobs_own_server(capsys):
    if os.environ.get("GITHUB_ACTIONS") != "true":
        pytest.skip("runs only in the Linux cli-startup parity step; database_tests.py says how to run it by hand")
    # Printed as it comes, so a step its time limit ends still names the
    # groups that finished. database_tests.py masks the connection string.
    with capsys.disabled():
        code = database_tests.main(["--rust-test-bin", os.environ["PL_DATABASE_TESTS_DAEMON"],
                                    "--client-test-bin", os.environ["PL_DATABASE_TESTS_CLIENT"],
                                    "--out", os.environ["PL_DATABASE_TESTS_OUT"]])
    assert code == 0, "database_tests.py refused a group; its output above names it"
