"""Run the board's database-backed regressions, each on its own disposable bank.

Usage from the harness directory:

  python -m board.boundary                     # the heartbeat selection
  python -m board.boundary --host-identity     # one selection by its flag
  python -m board.boundary --select host-identity shared-clock
  python -m board.boundary --ci                # every selection CI runs

CI runs ``--ci --ci-fixture --test-bin PATH`` through
``board/test_boundary_ci.py`` (rust.yml "Board database regressions").

Each selection names ``#[ignore]`` tests in the daemon's test executable
(``SELECTIONS``). Without ``--test-bin`` the executable is built with
``cargo test --no-run`` (default features). CI passes the daemon storage
test executable its fixtures job already built (``schema_ci.py
--build-only``, the ``mutants`` feature, which changes nothing a selection
runs unless ``PSEUDOLIFE_DAEMON_MUTANT`` is set, and this script never
passes it on).

Every selection gets a fresh bank and must list at least one ignored test
and pass exactly the tests it listed, because a libtest filter that matches
nothing exits 0. A failed selection does not stop the others; the exit
status is nonzero when any failed.

The server is the Linux dev boxes' test PostgreSQL at 127.0.0.1:5434, or
with ``--ci-fixture`` the loopback server a GitHub Actions job started for
itself (``rust/cli_harness/lease_ci.py``: any loopback port, its login file
under the job's ``RUNNER_TEMP``). The admitted port reaches the tests as
``PL_W2F_BOARD_PORT`` (``rust/daemon/src/board/fixture_dsn.rs``).

Selections that initialize the full service write the offline
four-dimension embedding fixture and its config (``embedding_fixture``,
``writer_session_cases``), so they need ``onnx`` and ``onnxruntime``.

To add a selection, add it to ``SELECTIONS`` and its name to ``CI``, or to
``NOT_IN_CI`` with the reason (``board/test_boundary.py`` requires one of
them). The Rust job fails on an ignored test that no script of CI's runs,
unless ``KNOWN`` in ``ignored_tests.py`` lists it with a reason.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
from dataclasses import dataclass
from pathlib import Path

import pgdisposable

REPO = Path(__file__).resolve().parents[4]
# This harness admits only its own slice's disposable database names.
pg = pgdisposable.Slice("w2f")

PACKAGE = "pseudolife-daemon"
# The dev boxes' test server (docs/dev/dev-machines.md "Test databases").
DEV_BOX_HOST_PORT = "127.0.0.1:5434"
# A mutants build honours this; a selection must run the code as shipped.
MUTANT_ENV = "PSEUDOLIFE_DAEMON_MUTANT"
# One selection's tests take 0.03 to 9 s on a Linux dev box (20 runs of the
# CI set, 10 December 2026; lease-recovery, the longest selection, took 8.1 to
# 8.8 s in three runs on 24 December 2026, and 24.5 to 28.7 s in three beside
# other heavy work); a hung test is killed well inside the CI step's 10
# minutes, so the selections after it still run and report.
SELECTION_TIMEOUT_SECONDS = 120


@dataclass(frozen=True)
class Selection:
    """A libtest filter over the daemon's test executable.

    ``exact`` names one test by its full path; otherwise ``test`` is a
    module prefix such as ``board::clock_retry_tests::``. ``service`` writes
    the offline embedding fixture and its config for a full service."""

    test: str
    exact: bool
    service: bool
    help: str


SELECTIONS: dict[str, Selection] = {
    "heartbeat": Selection(
        "service::tests::board_heartbeat_during_paused_initialization", True, False,
        "an attached agent heartbeats while full initialization holds the service mutex"),
    "earlier-mail-init": Selection(
        "service::tests::board_earlier_mail_flag_during_paused_initialization", True, False,
        "attach and heartbeat with maintainer mail at an earlier address during paused initialization"),
    "json-keys": Selection(
        "service::tests::board_json_capabilities_roundtrip", True, False,
        "reserved JSON keys in capabilities, byte for byte through roster and Console"),
    "statement-timeout": Selection(
        "board::db::tests::board_statement_timeout_keeps_a_tighter_server_bound", True, False,
        "the board session's 60 s statement timeout keeps a tighter server bound"),
    "shared-clock": Selection(
        "board::clock_tests::board_sends_tick_the_service_clock", True, True,
        "board sends on the service clock, interleaved with memory ticks"),
    "clock-retry": Selection(
        "board::clock_retry_tests::", False, True,
        "a send whose clock epoch moved: recover once or refuse unwritten"),
    "handover": Selection(
        "board::clock_tests::a_send_during_a_bank_handover_stamps_past_the_other_writer", True, True,
        "a send while the bank changes hands waits for the reseed"),
    "conductor-authority": Selection(
        "maintainer_ops::conductor_authority_db_tests::", False, True,
        "when mail carries the conductor's authority: each grant condition, the reserved role "
        "leases and the daemon's own grant"),
    "host-identity": Selection(
        "board::host_db_tests::host_identity_through_dispatch", True, True,
        "attach's host, the redacted list, receipts by sender and the park result"),
    "episode-rows": Selection(
        "board::host_db_tests::episode_rows_counts_live_rows_idle_or_not", True, True,
        "agents counts the live rows carrying an episode, idle ones included (#2390)"),
    "succession": Selection(
        "board::succession_db_tests::", False, True,
        "mail to a T3 Code thread's old board address after a new session takes the thread (#2478)"),
    "succession-maintainer": Selection(
        "maintainer_ops::succession_db_tests::", False, True,
        "a maintainer withdrawal after a T3 thread's takeover reaches the address that read it (#2478)"),
    "t3-rings": Selection(
        "board::t3_db_tests::", False, True,
        "the T3 ring agreement, turn counters and T3 rings (board wake phase 2a)"),
    "conductor-reminder": Selection(
        "board::conductor::db_tests::", False, True,
        "who the per-prompt conductor reminder reaches: the grant matrix and its off-states"),
    "lease-recovery": Selection(
        "board::recovery_db_tests::leases::", False, True,
        "who a lease passes to after a missed turn, and how its new holder is told (#2547)"),
    "wake-order": Selection(
        "board::recovery_db_tests::wakes::", False, True,
        "which ring a session is handed first, and whose allowance each ring spends (#2547)"),
    "signed-actions": Selection(
        "board::recovery_db_tests::signed_actions::", False, True,
        "the maintainer's passkey-signed actions: once, as signed, and refused otherwise (#2547)"),
    "mail": Selection(
        "board::recovery_db_tests::mail::", False, True,
        "mail between sessions: whom it reaches, refusals, paging, delivery attempts, "
        "acknowledgement and history (#2547)"),
}

# What the Linux cli-store parity shard runs (rust.yml "Board database
# regressions"): hosted on every integration batch and on master pushes that
# run that shard, and on the self-hosted Linux runner in nightlies that reuse
# the parity steps. A new selection joins CI by its name here.
CI: tuple[str, ...] = (
    "conductor-authority", "mail",
    "heartbeat", "json-keys", "statement-timeout", "shared-clock", "clock-retry", "handover",
    "host-identity", "episode-rows", "t3-rings", "conductor-reminder", "succession",
    "succession-maintainer", "earlier-mail-init", "lease-recovery", "wake-order", "signed-actions",
)
# Registered selections CI leaves out, each with the reason.
NOT_IN_CI: dict[str, str] = {}

# A libtest summary line: "test result: ok. 1 passed; 0 failed; 6 ignored; ...".
RESULT = re.compile(r"^test result: (\w+)\. (\d+) passed; (\d+) failed;", re.M)


def admit(ci_fixture: bool) -> str | None:
    """The refusal for this server, or None when it is admitted."""
    if pg.HOST_PORT == DEV_BOX_HOST_PORT:
        return None
    if not ci_fixture:
        return (f"board boundary fixture requires test PostgreSQL at {DEV_BOX_HOST_PORT} "
                f"(got {pg.HOST_PORT}); in a GitHub Actions job that started its own server, "
                "pass --ci-fixture")
    host, _, port = pg.HOST_PORT.rpartition(":")
    runner_temp = os.environ.get("RUNNER_TEMP")
    if (os.environ.get("GITHUB_ACTIONS") == "true" and host == "127.0.0.1"
            and port.isascii() and port.isdigit() and 1 <= int(port) <= 65535
            and bool(runner_temp)
            and Path(pg.LOGIN_FILE).resolve().is_relative_to(Path(runner_temp).resolve())):
        return None
    return ("--ci-fixture admits only a GitHub Actions job's own loopback server: "
            "GITHUB_ACTIONS=true, PSEUDOLIFE_TEST_PG_HOST_PORT=127.0.0.1:<port> and "
            "PSEUDOLIFE_TEST_PG_LOGIN_FILE under RUNNER_TEMP (rust/cli_harness/lease_ci.py "
            f"exports both); got {pg.HOST_PORT}")


def build() -> Path:
    """The daemon's binary unit test executable, built with default features."""
    from schema_ci import test_artifact
    result = subprocess.run(
        ["cargo", "test", "--locked", "--manifest-path", str(REPO / "rust" / "Cargo.toml"),
         "-p", PACKAGE, "--bin", PACKAGE, "--no-run", "--message-format=json", "-j", "4"],
        stdout=subprocess.PIPE, text=True, encoding="utf-8", check=False)
    if result.returncode:
        print_compiler_messages(result.stdout)
        raise SystemExit(f"cargo test --no-run failed (exit {result.returncode})")
    return test_artifact(result.stdout)


def print_compiler_messages(output: str) -> None:
    """Print the compiler's rendered messages from a failed JSON build."""
    for line in output.splitlines():
        try:
            rendered = json.loads(line).get("message", {}).get("rendered")
        except (ValueError, AttributeError):
            continue
        if rendered:
            print(rendered, end="", file=sys.stderr)


def filter_args(selection: Selection) -> list[str]:
    return [selection.test, *(["--exact"] if selection.exact else [])]


def listed(binary: Path, selection: Selection) -> list[str]:
    """The ignored tests the selection's filter matches."""
    result = subprocess.run([str(binary), *filter_args(selection), "--ignored", "--list"],
                            stdout=subprocess.PIPE, text=True, encoding="utf-8", check=False)
    if result.returncode:
        raise SystemExit(f"{binary} --list failed (exit {result.returncode})")
    return [line[:-len(": test")] for line in result.stdout.splitlines() if line.endswith(": test")]


def verdict(returncode: int, output: str, expected: list[str]) -> str | None:
    """Why a run is not a pass, or None: every listed test ran and passed."""
    if not expected:
        return "the filter matches no ignored test"
    results = RESULT.findall(output)
    if returncode:
        return f"the test executable exited {returncode}"
    if len(results) != 1:
        return f"expected one libtest summary, found {len(results)}"
    status, passed, failed = results[0][0], int(results[0][1]), int(results[0][2])
    if status != "ok" or failed or passed != len(expected):
        return f"{passed} passed and {failed} failed of {len(expected)} listed"
    return None


def redact(text: str, dsn: str, password: str | None = None) -> str:
    """The test output with the bank's DSN and password masked (the login
    file's password unless one is given)."""
    from urllib.parse import quote
    if dsn:
        text = text.replace(dsn, "<redacted dsn>")
    if password is None:
        password = pg._login()[1]
    if password:
        text = text.replace(password, "***").replace(quote(password, safe=""), "***")
    return re.sub(r"(postgres(?:ql)?://)[^\s/@]+@", r"\1***@", text, flags=re.I)


def run(binary: Path, name: str, port: str) -> str | None:
    """Run one selection on a fresh bank; its failure, or None. Setup errors
    are this selection's failure, so the selections after it still run."""
    selection = SELECTIONS[name]
    try:
        expected = listed(binary, selection)
    except (OSError, SystemExit) as error:
        return f"listing its tests failed: {error}"
    print(f"board.boundary {name}: {len(expected)} test(s): {', '.join(expected) or '-'}", flush=True)
    if not expected:
        return verdict(0, "", expected)
    # libtest matches anywhere in a name; ignored_tests.py counts only what the filter begins.
    if stray := [test for test in expected if not test.startswith(selection.test)]:
        return (f"the filter also matches {', '.join(stray)}: begin it with the full module path, or, "
                "if it does already, give each test an exact selection")
    bank = pg.name("pl_cf_w2f_init_boundary")
    created = False
    try:
        dsn = pg.create(bank)
        created = True
        env = {key: value for key, value in os.environ.items() if key != MUTANT_ENV}
        env.update(PL_W2F_BOARD_DSN=dsn, PL_W2F_BOARD_PORT=port)
        with tempfile.TemporaryDirectory(prefix="pl-w2f-boundary-") as scratch:
            if selection.service:
                env.update(_fixture_service(Path(scratch)))
            returncode, output = stream(
                [str(binary), *filter_args(selection), "--ignored", "--nocapture",
                 "--test-threads", "1"], env, dsn)
        if returncode is None:
            return f"timed out after {SELECTION_TIMEOUT_SECONDS} s and was stopped"
        return verdict(returncode, output, expected)
    except (Exception, SystemExit) as error:  # noqa: BLE001 - this selection's setup only
        return f"setup failed ({type(error).__name__}): {redact(str(error), '')}"
    finally:
        if created:
            try:
                pg.drop(bank)
            except Exception as error:  # noqa: BLE001
                print(f"board.boundary {name}: dropping its bank failed ({type(error).__name__})",
                      flush=True)


def stream(command: list[str], env: dict[str, str], dsn: str) -> tuple[int | None, str]:
    """Run the test executable, printing its output redacted as it comes.

    Returns its exit code, or None when it outran SELECTION_TIMEOUT_SECONDS
    and was stopped (the process this call started, by its handle), and the
    output it printed."""
    password = pg._login()[1]
    process = subprocess.Popen(command, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                               text=True, encoding="utf-8", errors="replace")
    lines: list[str] = []

    def pump() -> None:
        for line in process.stdout:
            lines.append(line)
            # CI logs are public: no connection string or password reaches them.
            sys.stdout.write(redact(line, dsn, password))
            sys.stdout.flush()
    reader = threading.Thread(target=pump, daemon=True)
    reader.start()
    try:
        returncode = process.wait(timeout=SELECTION_TIMEOUT_SECONDS)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait()
        returncode = None
    reader.join(timeout=10)
    return returncode, "".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--select", nargs="+", choices=sorted(SELECTIONS), metavar="NAME",
                       help=f"selections to run, of: {', '.join(SELECTIONS)}")
    group.add_argument("--ci", action="store_true", help=f"every selection CI runs: {', '.join(CI)}")
    group.add_argument("--clock", action="store_true", help="retired; run --shared-clock")
    for name, selection in SELECTIONS.items():
        if name != "heartbeat":
            group.add_argument(f"--{name}", dest=name.replace("-", "_"), action="store_true",
                               help=selection.help)
    parser.add_argument("--test-bin", type=Path,
                        help="a built daemon binary unit test executable, instead of building one")
    parser.add_argument("--ci-fixture", action="store_true",
                        help="admit a GitHub Actions job's own loopback test PostgreSQL")
    args = parser.parse_args(argv)
    if args.clock:
        raise SystemExit("--clock retired: the board ticks the service clock; run --shared-clock")
    if args.select:
        names = list(dict.fromkeys(args.select))
    elif args.ci:
        names = list(CI)
    else:
        names = [name for name in SELECTIONS
                 if name != "heartbeat" and getattr(args, name.replace("-", "_"))] or ["heartbeat"]
    refusal = admit(args.ci_fixture)
    if refusal:
        raise SystemExit(refusal)
    port = pg.HOST_PORT.rpartition(":")[2]
    binary = args.test_bin.resolve() if args.test_bin else build()
    if not binary.is_file():
        raise SystemExit(f"no daemon test executable at {binary}")
    failures = {name: why for name in names if (why := run(binary, name, port))}
    for name in names:
        print(f"board.boundary {name}: {'FAILED: ' + failures[name] if name in failures else 'passed'}")
    return 1 if failures else 0


# The writer-session fixture's service config (writer_session_cases.CONFIG).
CONFIG = """embedding:
  model_name: fixture-board-clock
  backend: onnx
  device: cpu
  cpu_dtype: fp32
memory:
  embedding_dim: 4
  miras:
    preset: flat
"""


def runtime_library() -> Path:
    import onnxruntime
    root = Path(onnxruntime.__file__).parent / "capi"
    if os.name == "nt":
        return root / "onnxruntime.dll"
    return next(root.glob("libonnxruntime.so.*"))


def _fixture_service(root: Path) -> dict[str, str]:
    """A full service with no real model: the 4-dimension fixture graph."""
    from embedding_fixture import create
    create(root / "model")
    config = root / "data" / "config.yaml"
    config.parent.mkdir()
    config.write_text(CONFIG, encoding="utf-8")
    return {"PL_W2F_BOARD_CONFIG": str(config), "PSEUDOLIFE_DAEMON_ONNX_DIR": str(root / "model"),
            "ORT_DYLIB_PATH": str(runtime_library()), "OMP_NUM_THREADS": "1"}


if __name__ == "__main__":
    raise SystemExit(main())
