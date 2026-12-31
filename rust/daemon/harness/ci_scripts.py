"""Start a harness script from a pytest file that a CI step runs.

``test_clean_exit_ci.py``, ``test_queue_judges_ci.py`` and
``test_recorded_scenarios_ci.py`` hand real daemons to scripts that also run by
hand; what they share is here.
"""
from __future__ import annotations

import os
import signal
import subprocess
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent


def daemon_from(variable: str) -> Path:
    """The daemon binary ``variable`` names. Inside GitHub Actions a missing
    one fails; on any other machine the tests skip."""
    value = os.environ.get(variable, "").strip()
    if value and Path(value).is_file():
        return Path(value).resolve()
    message = f"{variable} names no daemon binary"
    pytest.fail(message) if os.environ.get("GITHUB_ACTIONS") == "true" else pytest.skip(message)


def offline_model_environment(model: Path, slice_name: str) -> dict[str, str]:
    """This process's environment for a script whose daemon embeds with the
    small offline model of ``embedding_fixture.py``, made at ``model``."""
    from clock_retry_cases import runtime_library
    from embedding_fixture import create
    create(model, dimension=1024)  # the width the banks' vector columns have
    env = {**os.environ, "PL_HARNESS_SLICE": slice_name, "PSEUDOLIFE_DAEMON_ONNX_DIR": str(model),
           "ORT_DYLIB_PATH": str(runtime_library())}
    for name in ("PSEUDOLIFE_DAEMON_RERANK_DIR", "PSEUDOLIFE_DAEMON_MUTANT"):
        env.pop(name, None)
    return env


def run_script(arguments: list[str], env: dict[str, str], *, limit: float, grace: float) -> tuple[int, str]:
    """(exit code, output) of a script of this folder, which must end within
    ``limit`` seconds."""
    command = [sys.executable, str(HERE / arguments[0]), *arguments[1:]]
    with subprocess.Popen(command, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, encoding="utf-8") as process:
        try:
            output, ended = process.communicate(timeout=limit)[0], True
        except subprocess.TimeoutExpired:
            # Interrupted, not killed: the script's own ``finally`` blocks stop
            # its daemon and drop its banks.
            process.send_signal(signal.SIGINT)
            try:
                output, ended = process.communicate(timeout=grace)[0], False
            except subprocess.TimeoutExpired:
                # If PostgreSQL itself hangs through the cleanup, this leaves
                # the script's test banks (``pl_cf_*``) behind: a known
                # limit, accepted by the maintainer on 24 December 2026. The
                # same happens when this test runs as a shell's background job,
                # because the script then ignores the interrupt. CI runs it in
                # the foreground.
                process.kill()
                output, ended = process.communicate()[0], False
    sys.stdout.write(output)
    assert ended, f"{' '.join(arguments)} did not end within {limit} s: {output[-1500:]}"
    return process.returncode, output
