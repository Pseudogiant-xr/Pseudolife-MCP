"""The CI entry for the clean-exit checks: what a daemon keeps when it stops.

``w2e.py``'s ``counters-restore`` and ``search-after-restart`` and
``w2e_shutdown.py`` stop a real daemon and check that its counters, its search
results and a store still running at the signal are there afterwards. The
"Daemon clean-exit checks" step of the Linux cli-store parity shard runs this
file, which ``rust/ci/harness-test-selections.json`` classifies as native; the
work is the two scripts', unchanged. Two deliberate breaks run beside them, one
for the counters and one for the running store, so those checks cannot lose
their force unseen.

The daemon embeds with the small offline model of ``embedding_fixture.py``.
Inside GitHub Actions nothing here passes by skipping. On a dev box, name a
daemon built with ``--features mutants`` in ``PL_CLEAN_EXIT_DAEMON``.
"""
from __future__ import annotations

import os
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from ci_scripts import daemon_from, run_script  # noqa: E402

DAEMON_ENV = "PL_CLEAN_EXIT_DAEMON"
CHECKS = {
    "kept": ["w2e.py", "live", "--only", "counters-restore", "search-after-restart"],
    "break": ["w2e.py", "mutants", "--only", "counters-restore", "--mutants", "counters-save-off"],
    # Its own second arm is the break.
    "shutdown": ["w2e_shutdown.py", "--mutant", "store-cancellable"],
}


# One daemon start that stalls takes the scripts' own 300 s; the rest of a
# script takes under a minute.
LIMIT, GRACE = 420, 60


@pytest.fixture(scope="module")
def daemon():
    return daemon_from(DAEMON_ENV)


@pytest.fixture(scope="module")
def environment(tmp_path_factory):
    from clock_retry_cases import runtime_library
    from embedding_fixture import create
    model = tmp_path_factory.mktemp("clean-exit") / "model"
    create(model, dimension=1024)  # the width the banks' vector columns have
    env = {**os.environ, "PL_HARNESS_SLICE": "w2e", "PSEUDOLIFE_DAEMON_ONNX_DIR": str(model),
           "ORT_DYLIB_PATH": str(runtime_library())}
    env.pop("PSEUDOLIFE_DAEMON_RERANK_DIR", None)
    return env


@pytest.mark.parametrize("name", CHECKS)
def test_clean_exit(daemon, environment, tmp_path, name):
    arguments = [*CHECKS[name], "--rust-bin", str(daemon), "--out", str(tmp_path / "result.json")]
    code, output = run_script(arguments, environment, limit=LIMIT, grace=GRACE)
    assert code == 0, f"{' '.join(CHECKS[name])} exited {code}: {output[-1500:]}"
