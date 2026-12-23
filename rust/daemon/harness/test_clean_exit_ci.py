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
import signal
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


# One daemon start that stalls takes the scripts' own 300 s; the rest of a
# script takes under a minute.
LIMIT, GRACE = 420, 60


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
    command = [sys.executable, str(HERE / script), *arguments, "--rust-bin", str(daemon),
               "--out", str(tmp_path / "result.json")]
    with subprocess.Popen(command, env=environment, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, encoding="utf-8") as process:
        try:
            output, ended = process.communicate(timeout=LIMIT)[0], True
        except subprocess.TimeoutExpired:
            # Interrupted, not killed: the script's own ``finally`` blocks stop
            # its daemon and drop its banks.
            process.send_signal(signal.SIGINT)
            try:
                output, ended = process.communicate(timeout=GRACE)[0], False
            except subprocess.TimeoutExpired:
                # If PostgreSQL itself hangs through the cleanup, this leaves
                # the script's test banks (``pl_cf_w2e_*``) behind: a known
                # limit, accepted by the maintainer on 24 December 2026. The
                # same happens when this test runs as a shell's background job,
                # because the script then ignores the interrupt. CI runs it in
                # the foreground.
                process.kill()
                output, ended = process.communicate()[0], False
    sys.stdout.write(output)
    what = f"{script} {' '.join(arguments)}"
    assert ended, f"{what} did not end within {LIMIT} s: {output[-1500:]}"
    assert process.returncode == 0, f"{what} exited {process.returncode}: {output[-1500:]}"
