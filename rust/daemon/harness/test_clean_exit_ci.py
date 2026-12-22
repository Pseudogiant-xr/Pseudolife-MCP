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
import subprocess
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

DAEMON_ENV = "PL_CLEAN_EXIT_DAEMON"
CHECKS = {
    "kept": ["w2e.py", "live", "--only", "counters-restore", "search-after-restart"],
    "break": ["w2e.py", "mutants", "--only", "counters-restore", "--mutants", "counters-save-off"],
    # Its own second arm is the break.
    "shutdown": ["w2e_shutdown.py", "--mutant", "store-cancellable"],
}


@pytest.fixture(scope="module")
def daemon():
    in_actions = os.environ.get("GITHUB_ACTIONS") == "true"
    value = os.environ.get(DAEMON_ENV, "").strip()
    if value and Path(value).is_file():
        return Path(value).resolve()
    message = f"{DAEMON_ENV} names no daemon binary"
    pytest.fail(message) if in_actions else pytest.skip(message)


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
    script, *arguments = CHECKS[name]
    # No timeout here: it would kill the script before it stops its daemon and
    # drops its banks. The script bounds each of its own waits.
    done = subprocess.run([sys.executable, str(HERE / script), *arguments, "--rust-bin", str(daemon),
                           "--out", str(tmp_path / "result.json")], env=environment,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8")
    sys.stdout.write(done.stdout)
    assert done.returncode == 0, f"{script} {' '.join(arguments)} exited {done.returncode}: {done.stdout[-1500:]}"
