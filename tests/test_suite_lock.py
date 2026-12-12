"""The machine-wide full-suite lock (tests/suite_lock.py) and its conftest wiring.

Every lock these tests take lives under a ``tmp_path`` directory
(``PSEUDOLIFE_SUITE_LOCK_DIR``), never the real
``~/.pseudolife-mcp/locks`` — a full suite running this file holds the real
lock for its whole lifetime, and a child that queued behind its own parent
would wait forever.
"""

from __future__ import annotations

import collections
import errno
import importlib.util
import io
import hashlib
import json
import os
import queue
import shutil
import signal
import subprocess
import sys
import threading
import time
import uuid
from pathlib import Path
from types import SimpleNamespace

import pytest

from tests import native_client_stub, suite_lock

ROOT = Path(__file__).resolve().parent.parent
TESTS = ROOT / "tests"

# Child processes can be slow to start on a loaded Windows host; these bound
# a hang, they are not performance expectations.
START_TIMEOUT = 60.0
PYTEST_TIMEOUT = 240.0

# A lock holder/waiter as its own process: acquire, report, then hold until
# a line arrives on stdin (clean release) or the process is killed (crash).
_LOCK_PROCESS = """
import os, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from tests import suite_lock
print("PID", os.getpid(), flush=True)
directory = Path(sys.argv[2])
held = suite_lock.acquire(directory, "wait", worktree=sys.argv[3],
                          poll=0.05, notice_every=0.2, out=sys.stdout)
print("ACQUIRED", os.getpid(), flush=True)
sys.stdin.readline()
suite_lock.release(held)
print("RELEASED", flush=True)
"""


class _Proc:
    """A child process whose merged output is read line by line."""

    def __init__(self, args: list[str], env: dict[str, str] | None = None,
                 cwd: Path = ROOT):
        self.proc = subprocess.Popen(
            args, cwd=cwd, env=env, text=True, encoding="utf-8",
            errors="replace", stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        self.seen: list[str] = []
        self._lines: queue.Queue[str | None] = queue.Queue()
        threading.Thread(target=self._pump, daemon=True).start()

    def _pump(self) -> None:
        assert self.proc.stdout is not None
        for line in self.proc.stdout:
            self._lines.put(line.rstrip("\n"))
        self._lines.put(None)

    def expect(self, marker: str, timeout: float = START_TIMEOUT) -> str:
        deadline = time.monotonic() + timeout
        while (remaining := deadline - time.monotonic()) > 0:
            try:
                line = self._lines.get(timeout=remaining)
            except queue.Empty:
                break
            if line is None:
                raise AssertionError(
                    f"exited before {marker!r}; output: {self.seen}")
            self.seen.append(line)
            if marker in line:
                return line
        raise AssertionError(f"no {marker!r} within {timeout}s; output: {self.seen}")

    def drain(self, timeout: float = PYTEST_TIMEOUT) -> int:
        code = self.proc.wait(timeout=timeout)
        while (line := self._lines.get(timeout=START_TIMEOUT)) is not None:
            self.seen.append(line)
        return code

    def send_release(self) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.write("\n")
        self.proc.stdin.flush()

    def stop(self) -> None:
        # EOF on stdin first, so a lock process releases and exits on its
        # own; kill only what does not.
        try:
            assert self.proc.stdin is not None
            self.proc.stdin.close()
            self.proc.wait(timeout=10)
        except (OSError, subprocess.TimeoutExpired):
            self.proc.kill()
            self.proc.wait(timeout=START_TIMEOUT)


def _kill_pid(pid: int) -> None:
    """Hard-kill the interpreter that holds the lock, by its own pid: under
    a Windows venv, Popen.pid is the launcher in front of it."""
    os.kill(pid, signal.SIGTERM if os.name == "nt" else signal.SIGKILL)


@pytest.fixture
def procs():
    started: list[_Proc] = []

    def start(args: list[str], env: dict[str, str] | None = None,
              cwd: Path = ROOT) -> _Proc:
        proc = _Proc(args, env, cwd)
        started.append(proc)
        return proc

    yield start
    for proc in started:
        proc.stop()


def _lock_process(procs, directory: Path, worktree: str) -> _Proc:
    return procs([sys.executable, "-c", _LOCK_PROCESS, str(ROOT),
                  str(directory), worktree])


@pytest.fixture
def held(tmp_path, procs):
    """A lock directory whose lock another process holds."""
    holder = _lock_process(procs, tmp_path, "holder-wt")
    pid = int(holder.expect("ACQUIRED").split()[1])
    return SimpleNamespace(dir=tmp_path, pid=pid, holder=holder)


def _config(args, *, cwd: Path = ROOT, worker: bool = False, **options):
    option = SimpleNamespace(
        keyword="", markexpr="", collectonly=False, markers=False,
        showfixtures=False, show_fixtures_per_test=False)
    for name, value in options.items():
        setattr(option, name, value)
    config = SimpleNamespace(
        args=list(args), option=option,
        invocation_params=SimpleNamespace(dir=cwd))
    if worker:
        config.workerinput = {"workerid": "gw0"}
    return config


# --- which runs are full ----------------------------------------------------

@pytest.mark.parametrize(("args", "cwd"), [
    (["tests"], ROOT),                 # `pytest` from the root (testpaths)
    (["tests/"], ROOT),
    ([str(TESTS)], ROOT),
    (["."], ROOT),                     # an ancestor of tests/ covers it too
    ([str(TESTS)], TESTS),             # `pytest` from inside tests/
    (["tests/test_changelog_fragments.py", "tests"], ROOT),
])
def test_a_run_over_the_whole_tests_tree_is_full(args, cwd):
    assert suite_lock.is_full_run(args, cwd, TESTS)


@pytest.mark.parametrize("args", [
    ["tests/test_changelog_fragments.py"],
    ["tests/test_changelog_fragments.py::test_readme_explains_the_convention"],
    ["tests/test_changelog_fragments.py", "tests/test_atlas_currency.py"],
    [str(ROOT / "evals")],
])
def test_a_run_over_named_files_is_targeted(args):
    assert not suite_lock.is_full_run(args, ROOT, TESTS)


@pytest.mark.parametrize("narrowing", [
    {"keyword": "graph"},
    {"keyword": "graph and not slow"},
    {"keyword": "not slow and graph"},   # starts with "not", still narrows
    {"keyword": "nothing_shadowed"},     # "not" only as a keyword
    {"keyword": "not-slow"},             # one identifier in pytest's grammar
    {"keyword": "NOT slow"},             # pytest rejects it before any test
    {"markexpr": "slow"},
    {"keyword": "not graph", "markexpr": "real_model"},
    {"listing_only": True},
])
def test_selection_and_listing_runs_over_the_tree_are_targeted(narrowing):
    assert not suite_lock.is_full_run(["tests"], ROOT, TESTS, **narrowing)


@pytest.mark.parametrize("exclusion", [
    {"keyword": "not graph"},
    {"keyword": " not (graph or bm25)"},
    {"keyword": "(not graph)"},
    {"keyword": "graph or not bm25"},    # keeps everything that is not bm25
    {"markexpr": "not slow"},
])
def test_an_exclusion_only_selection_is_still_full(exclusion):
    assert suite_lock.is_full_run(["tests"], ROOT, TESTS, **exclusion)


def test_naming_most_test_files_is_full():
    # `pytest tests/test_*.py` reaches pytest as every file, one by one.
    files = sorted(str(path) for path in TESTS.glob("test_*.py"))
    half = files[: (len(files) + 1) // 2]
    assert suite_lock.is_full_run(files, ROOT, TESTS)
    assert suite_lock.is_full_run(half, ROOT, TESTS)
    assert not suite_lock.is_full_run(half[:-1], ROOT, TESTS)
    # Only real test modules count: not conftest.py, a helper, or a typo.
    padded = [*half[:-1], str(TESTS / "conftest.py"), str(TESTS / "suite_lock.py"),
              str(TESTS / "test_no_such_module.py")]
    assert not suite_lock.is_full_run(padded, ROOT, TESTS)


# --- mode -------------------------------------------------------------------

def test_mode_waits_locally_and_is_off_on_github_actions():
    assert suite_lock.lock_mode({}) == "wait"
    assert suite_lock.lock_mode({"GITHUB_ACTIONS": "true"}) == "off"
    # A generic CI flag is not enough: agent harnesses export CI=true too,
    # and those are exactly the sessions the lock exists for.
    assert suite_lock.lock_mode({"CI": "true"}) == "wait"


def test_an_explicit_mode_wins_everywhere_and_a_typo_is_refused():
    gha = {"GITHUB_ACTIONS": "true"}
    assert suite_lock.lock_mode({**gha, "PSEUDOLIFE_SUITE_LOCK": "wait"}) == "wait"
    assert suite_lock.lock_mode({"PSEUDOLIFE_SUITE_LOCK": " FAIL "}) == "fail"
    assert suite_lock.lock_mode({"PSEUDOLIFE_SUITE_LOCK": "off"}) == "off"
    with pytest.raises(ValueError, match="PSEUDOLIFE_SUITE_LOCK"):
        suite_lock.lock_mode({"PSEUDOLIFE_SUITE_LOCK": "sometimes"})


def test_the_lock_lives_in_the_home_directory_unless_redirected(tmp_path):
    assert suite_lock.lock_dir({}) == Path.home() / ".pseudolife-mcp" / "locks"
    assert suite_lock.lock_dir({"PSEUDOLIFE_SUITE_LOCK_DIR": str(tmp_path)}) == tmp_path


# --- CUDA -------------------------------------------------------------------

def test_hide_cuda_sets_minus_one_and_yields_only_to_the_opt_in():
    environ = {"CUDA_VISIBLE_DEVICES": "0"}
    assert suite_lock.hide_cuda(environ) is True
    assert environ["CUDA_VISIBLE_DEVICES"] == "-1"

    opted_in = {"PSEUDOLIFE_TEST_CUDA": "1", "CUDA_VISIBLE_DEVICES": "0"}
    assert suite_lock.hide_cuda(opted_in) is False
    assert opted_in["CUDA_VISIBLE_DEVICES"] == "0"
    assert suite_lock.hide_cuda({"PSEUDOLIFE_TEST_CUDA": "1"}) is False


@pytest.mark.skipif(os.environ.get("PSEUDOLIFE_TEST_CUDA") == "1",
                    reason="CUDA opted in for this run")
def test_this_test_session_sees_no_gpu():
    # "-1", never "": an empty value leaves the GPU usable on Windows. No
    # lane installs torch any more, so the variable is what is checked.
    assert os.environ.get("CUDA_VISIBLE_DEVICES") == "-1"


# --- the session glue, in process -------------------------------------------

def test_a_full_run_takes_the_lock_and_records_its_holder(tmp_path):
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(tmp_path)}
    held_lock = suite_lock.take_for_session(_config(["tests"]), environ, TESTS)
    try:
        assert held_lock is not None
        record = suite_lock.read_holder(tmp_path)
        assert record["pid"] == os.getpid()
        assert record["worktree"] == str(ROOT)
        assert "started" in record
        # The holder left the queue when it took the lock.
        assert not list((tmp_path / suite_lock.QUEUE_DIR).iterdir())
        with pytest.raises(suite_lock.SuiteLockBusy):
            suite_lock.acquire(tmp_path, "fail", worktree="second")
    finally:
        suite_lock.release(held_lock)
    assert suite_lock.read_holder(tmp_path) is None
    suite_lock.release(suite_lock.acquire(tmp_path, "fail", worktree="after"))


def test_fail_mode_refuses_and_names_the_holder(held):
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(held.dir),
               "PSEUDOLIFE_SUITE_LOCK": "fail"}
    with pytest.raises(pytest.UsageError,
                       match=rf"holder-wt \(pid {held.pid}\) since \d\d:\d\d"):
        suite_lock.take_for_session(_config(["tests"]), environ, TESTS)


def test_off_bypasses_a_held_lock(held):
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(held.dir),
               "PSEUDOLIFE_SUITE_LOCK": "off"}
    assert suite_lock.take_for_session(_config(["tests"]), environ, TESTS) is None


def test_a_targeted_run_ignores_a_held_lock(held):
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(held.dir),
               "PSEUDOLIFE_SUITE_LOCK": "fail"}
    for config in (_config(["tests/test_changelog_fragments.py"]),
                   _config(["tests"], keyword="graph"),
                   _config(["tests"], collectonly=True)):
        assert suite_lock.take_for_session(config, environ, TESTS) is None


def test_an_xdist_worker_never_takes_the_lock(held):
    # The controller holds it for the whole run; a worker that queued behind
    # its own controller would deadlock the run.
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(held.dir),
               "PSEUDOLIFE_SUITE_LOCK": "fail"}
    worker = _config(["tests"], worker=True)
    assert suite_lock.take_for_session(worker, environ, TESTS) is None


def test_session_kind_classifies_what_the_lock_sees():
    kind = suite_lock.session_kind
    assert kind(_config(["tests"], worker=True), {}, TESTS) == "worker"
    assert kind(_config(["tests"]), {"PSEUDOLIFE_SUITE_LOCK": "off"}, TESTS) == "off"
    assert kind(_config(["tests"]), {"GITHUB_ACTIONS": "true"}, TESTS) == "off"
    assert kind(_config(["tests"]), {}, TESTS) == "full"
    assert kind(_config(["tests/test_changelog_fragments.py"]), {}, TESTS) == "targeted"
    assert kind(_config(["tests"], keyword="graph"), {}, TESTS) == "targeted"
    with pytest.raises(ValueError):
        kind(_config(["tests"]), {"PSEUDOLIFE_SUITE_LOCK": "maybe"}, TESTS)


@pytest.mark.parametrize("config, refused", [
    (_config(["tests"]), True),
    (_config([str(TESTS)]), True),
    (_config(["tests"], keyword="not slow"), True),     # excludes only: still the whole suite
    (_config(["tests"], markexpr="not real_model"), True),
    (_config(["tests/test_changelog_fragments.py"]), False),          # a targeted run is fine
    (_config(["tests"], keyword="graph"), False),
    (_config(["tests"], collectonly=True), False),
    (_config(["tests"], worker=True), False),          # its controller decided
])
def test_a_full_run_is_refused_while_this_pc_is_not_available(config, refused):
    # ops/wsl-suite.ps1 sets the marker; the lock's classifier decides, so a
    # selection ops/wsl-suite.sh passed through unchanged cannot slip by.
    environ = {suite_lock.PC_UNAVAILABLE_ENV: "no ~/.pseudolife-mcp/locks/pc-available"}
    refusal = suite_lock.pc_unavailable_refusal(config, environ, TESTS)
    assert (refusal is not None) is refused
    if refused:
        assert "no ~/.pseudolife-mcp/locks/pc-available" in refusal
        assert "pwsh -NoProfile -File ops/remote-suite.ps1" in refusal
        assert "python ops/integrate.py suite" in refusal


@pytest.mark.skipif(sys.platform == "win32",
                    reason="the marker is only ever set inside WSL or on Linux (ops/wsl-suite.ps1 sends "
                           "it over WSLENV), so a native-Windows run adds no coverage, and this spawns "
                           "a real pytest")
@pytest.mark.parametrize("args, refused", [(["tests", "-x"], True), (["tests/test_ci_native_client.py", "--co", "-q"], False)])
def test_conftest_applies_the_availability_refusal_before_anything_runs(args, refused):
    # The wiring in tests/conftest.py: a real pytest with the marker refuses
    # a full run at configure time and lets a targeted one through.
    env = {**os.environ, suite_lock.PC_UNAVAILABLE_ENV: "no ~/.pseudolife-mcp/locks/pc-available",
           "PSEUDOLIFE_SUITE_LOCK": "off"}
    proc = subprocess.run([sys.executable, "-m", "pytest", *args, "-p", "no:cacheprovider"],
                          cwd=ROOT, capture_output=True, text=True, timeout=300, env=env)
    said = "a full suite runs on the remote machine while this PC is not available"
    if refused:
        assert proc.returncode == 4 and said in proc.stderr, proc.stdout + proc.stderr
    else:
        assert proc.returncode == 0, proc.stdout + proc.stderr
        assert said not in proc.stdout + proc.stderr


def test_the_availability_refusal_holds_with_the_lock_off_and_needs_the_marker():
    full = _config(["tests"])
    assert suite_lock.pc_unavailable_refusal(full, {}, TESTS) is None
    assert suite_lock.pc_unavailable_refusal(
        full, {suite_lock.PC_UNAVAILABLE_ENV: "x", "PSEUDOLIFE_SUITE_LOCK": "off"}, TESTS)


def test_the_preflight_runs_for_gated_runs_only_and_before_the_lock(tmp_path):
    # conftest's PG password check hangs on this hook: it must see a full run
    # before that run queues (a refusal that had already taken the lock, or
    # a ticket, would hold up the machine's one slot), see a targeted run
    # too (it prints one line), and never see a worker or an off run.
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(tmp_path), "PSEUDOLIFE_SUITE_LOCK": "fail"}
    seen: list[str] = []

    def record(kind: str) -> None:
        seen.append(kind)

    assert suite_lock.take_for_session(_config(["tests/test_changelog_fragments.py"]), environ, TESTS,
                                       preflight=record) is None
    assert suite_lock.take_for_session(_config(["tests"], worker=True), environ, TESTS,
                                       preflight=record) is None
    assert suite_lock.take_for_session(
        _config(["tests"]), {**environ, "PSEUDOLIFE_SUITE_LOCK": "off"}, TESTS,
        preflight=record) is None
    assert seen == ["targeted"]

    class Refused(Exception):
        pass

    def refuse(kind: str) -> None:
        seen.append(kind)
        raise Refused

    with pytest.raises(Refused):
        suite_lock.take_for_session(_config(["tests"]), environ, TESTS, preflight=refuse)
    assert seen == ["targeted", "full"]
    # Refused before queueing: the lock is free and no ticket was left.
    suite_lock.release(suite_lock.acquire(tmp_path, "fail", worktree="after"))
    queue_dir = tmp_path / suite_lock.QUEUE_DIR
    assert not queue_dir.exists() or not list(queue_dir.iterdir())

    held_lock = suite_lock.take_for_session(_config(["tests"]), environ, TESTS,
                                            preflight=record)
    try:
        assert held_lock is not None
        assert seen == ["targeted", "full", "full"]
    finally:
        suite_lock.release(held_lock)


def test_a_refusing_preflight_wins_over_a_held_lock(held):
    # The ordering, told apart: with another process holding the lock in
    # fail mode, a preflight that ran after queueing would never be reached
    # (the busy refusal comes first). Only a preflight run before the queue
    # raises its own refusal, and leaves no ticket behind.
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(held.dir),
               "PSEUDOLIFE_SUITE_LOCK": "fail"}

    class Refused(Exception):
        pass

    def refuse(kind: str) -> None:
        raise Refused(kind)

    with pytest.raises(Refused, match="full"):
        suite_lock.take_for_session(_config(["tests"]), environ, TESTS, preflight=refuse)
    queue_dir = held.dir / suite_lock.QUEUE_DIR
    assert not queue_dir.exists() or not list(queue_dir.iterdir())
    assert suite_lock.read_holder(held.dir)["pid"] == held.pid


def _lock_backend():
    return ((suite_lock.msvcrt, "locking") if os.name == "nt"
            else (suite_lock.fcntl, "flock"))


def _is_file(fd: int, path: Path) -> bool:
    # The slot lock files are opened only once a waiter is first in line.
    return path.exists() and os.path.samestat(os.fstat(fd), os.stat(path))


def _lock_backend_raises(monkeypatch, code: int, only: Path | None = None) -> None:
    """Make the lock backend raise ``code`` — for every file, or ``only``
    for the one given (a queue ticket's lock keeps working)."""
    module, name = _lock_backend()
    real = getattr(module, name)

    def refuse(fd, *args, **kwargs):
        if only is None or _is_file(fd, only):
            raise OSError(code, os.strerror(code))
        return real(fd, *args, **kwargs)

    monkeypatch.setattr(module, name, refuse)


@pytest.mark.parametrize("code", [errno.EACCES, errno.EAGAIN])
def test_contention_errors_read_as_busy(tmp_path, monkeypatch, code):
    _lock_backend_raises(monkeypatch, code, only=tmp_path / suite_lock.LOCK_FILE)
    with pytest.raises(suite_lock.SuiteLockBusy):
        suite_lock.acquire(tmp_path, "fail", worktree="w")
    assert not list((tmp_path / suite_lock.QUEUE_DIR).iterdir())


@pytest.mark.parametrize("which", ["every lock", "the main lock"])
def test_any_other_lock_error_is_raised_instead_of_waited_on(tmp_path, monkeypatch,
                                                             which):
    # Read as "busy", a filesystem without locks would queue the run forever
    # behind a holder that does not exist. (Fail mode, so a regression fails
    # the test rather than hanging it.) The ticket is locked first, so "the
    # main lock" is the case that reaches the main lock's error handling.
    only = tmp_path / suite_lock.LOCK_FILE if which == "the main lock" else None
    _lock_backend_raises(monkeypatch, errno.ENOLCK, only=only)
    with pytest.raises(OSError) as raised:
        suite_lock.acquire(tmp_path, "fail", worktree="w")
    assert raised.value.errno == errno.ENOLCK
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(tmp_path),
               "PSEUDOLIFE_SUITE_LOCK": "fail"}
    with pytest.raises(pytest.UsageError, match="PSEUDOLIFE_SUITE_LOCK=off skips it"):
        suite_lock.take_for_session(_config(["tests"]), environ, TESTS)


def test_a_bad_mode_is_a_usage_error_even_for_a_targeted_run(tmp_path):
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(tmp_path),
               "PSEUDOLIFE_SUITE_LOCK": "sometimes"}
    with pytest.raises(pytest.UsageError, match="PSEUDOLIFE_SUITE_LOCK"):
        suite_lock.take_for_session(_config(["tests/test_changelog_fragments.py"]), environ, TESTS)


# --- two processes ----------------------------------------------------------

def test_a_second_process_waits_then_takes_the_lock_on_release(held, procs):
    waiter = _lock_process(procs, held.dir, "waiter-wt")
    notice = waiter.expect("waiting for the full-suite lock")
    assert f"held by holder-wt (pid {held.pid}) since" in notice
    waiter.expect("waiting for the full-suite lock")   # repeats while held

    held.holder.send_release()
    held.holder.expect("RELEASED")
    waiter_pid = int(waiter.expect("ACQUIRED").split()[1])
    assert suite_lock.read_holder(held.dir)["pid"] == waiter_pid
    assert not list((held.dir / suite_lock.QUEUE_DIR).iterdir())


def test_the_lock_is_released_when_its_holder_crashes(held, procs):
    waiter = _lock_process(procs, held.dir, "waiter-wt")
    waiter.expect("waiting for the full-suite lock")

    _kill_pid(held.pid)                         # no release, no cleanup
    waiter_pid = int(waiter.expect("ACQUIRED").split()[1])
    # The crashed holder's record was stale; the new holder replaced it.
    assert suite_lock.read_holder(held.dir)["pid"] == waiter_pid


# --- first come, first served -----------------------------------------------

class _GatedClock:
    """Stands in for suite_lock's ``time``: counts each thread's poll sleeps,
    and parks a thread that has a gate in its sleep until the gate opens.
    Everything else is the real time module."""

    def __init__(self):
        self.cond = threading.Condition()
        self.sleeps: collections.Counter[str] = collections.Counter()
        self.gates: dict[str, threading.Event] = {}

    def __getattr__(self, name):
        return getattr(time, name)

    def sleep(self, seconds: float) -> None:
        name = threading.current_thread().name
        with self.cond:
            self.sleeps[name] += 1
            self.cond.notify_all()
        if name in self.gates:
            self.gates[name].wait(START_TIMEOUT)
        time.sleep(seconds)

    def wait_for(self, predicate, what: str) -> None:
        with self.cond:
            assert self.cond.wait_for(predicate, START_TIMEOUT), (
                f"no {what} within {START_TIMEOUT}s")


@pytest.mark.parametrize("slots", [1, 2])
def test_a_later_waiter_never_overtakes_an_earlier_one(tmp_path, monkeypatch, slots):
    # 2026-09-25: with eight full suites queued, one waited from 13:48 to
    # past 14:57 while later arrivals took the lock ahead of it — whichever
    # waiter polled first after a release won. Here the earlier waiter is
    # parked in its poll sleep when a slot frees, and the later one polls
    # every 10 ms: on a first-poller-wins lock it takes the slot every time.
    clock = _GatedClock()
    monkeypatch.setattr(suite_lock, "time", clock)
    order: list[str] = []

    def queue_up(name: str) -> None:
        held_lock = suite_lock.acquire(tmp_path, "wait", worktree=name, slots=slots,
                                       poll=0.01, out=io.StringIO())
        with clock.cond:
            order.append(name)
            clock.cond.notify_all()
        suite_lock.release(held_lock)

    holders = [suite_lock.acquire(tmp_path, "fail", worktree=f"holder{i}", slots=slots)
               for i in range(slots)]
    clock.gates["earlier"] = threading.Event()
    threads = []
    try:
        for name in ("earlier", "later"):
            thread = threading.Thread(target=queue_up, args=(name,), name=name,
                                      daemon=True)
            thread.start()
            threads.append(thread)
            clock.wait_for(lambda name=name: clock.sleeps[name] >= 1,
                           f"poll sleep from {name}")
        polls = clock.sleeps["later"]
        suite_lock.release(holders.pop(0))      # one slot frees
        clock.wait_for(lambda: order or clock.sleeps["later"] >= polls + 3,
                       "three more polls from the later waiter")
        assert order == [], (
            f"{order[0]!r} took the freed slot while the earlier waiter was queued")
    finally:
        clock.gates["earlier"].set()
        if len(holders) == slots:
            # Failed before a slot freed: free them all, or the joins below
            # wait out their timeouts.
            while holders:
                suite_lock.release(holders.pop())
        # Any other holders keep their slots until both waiters are done, so
        # the two take turns in the one freed slot and record in that order.
        for thread in threads:
            thread.join(START_TIMEOUT)
        for holder in holders:
            suite_lock.release(holder)
    assert order == ["earlier", "later"]
    _assert_no_live_ticket(tmp_path)


def _assert_no_live_ticket(directory: Path) -> None:
    """Every ticket left in the queue is free. On Windows a waiter's unlink
    fails while another waiter has the ticket open to test it (seen in 2 of
    20 runs of the test above, 2026-09-25); the leftover is unlocked, so it
    is skipped at once and deleted once past the grace window."""
    for path in (directory / suite_lock.QUEUE_DIR).iterdir():
        with open(path, "rb") as ticket:
            assert suite_lock._try_lock(ticket), f"{path.name} is still held"
            suite_lock._unlock(ticket)


def _ticket_file(directory: Path, *, age_s: float, pid: int) -> Path:
    queue_dir = directory / suite_lock.QUEUE_DIR
    queue_dir.mkdir(parents=True, exist_ok=True)
    arrived = time.time_ns() - int(age_s * 1e9)
    return queue_dir / f"{arrived:020d}-{pid}{suite_lock.TICKET_SUFFIX}"


# "New" is 1 s old, inside the grace window but strictly earlier than the run
# under test: at age 0 both tickets can land on one Windows clock tick
# (15.6 ms), where arrival ties go in pid order and a runner pid below 4242
# sorts first (the new-and-held flake on Windows CI, 2026-09-26).
@pytest.mark.parametrize(("age_s", "locked", "outcome"), [
    (3600, True, "queued"),    # an hour in the queue, its owner still holding it
    (1, True, "queued"),       # arrived a moment ago and holding it
    (3600, False, "deleted"),  # its owner died: the OS dropped the ticket's lock
    # Not locked yet, or its owner died young: passed over, but kept until
    # past the grace window, since its owner may be about to lock it.
    (1, False, "skipped"),
], ids=["old-and-held", "new-and-held", "owner-dead", "new-and-free"])
def test_a_ticket_counts_while_its_owner_holds_it(tmp_path, age_s, locked, outcome):
    path = _ticket_file(tmp_path, age_s=age_s, pid=4242)
    handle = open(path, "xb")  # noqa: SIM115 — closed below
    try:
        if locked:
            assert suite_lock._try_lock(handle)
        else:
            handle.close()
        if outcome == "queued":
            with pytest.raises(
                    suite_lock.SuiteLockBusy,
                    match=r"no recorded holder, 1 earlier arrival queued ahead "
                          r"\(pid 4242; if pid 4242 never takes the lock"):
                suite_lock.acquire(tmp_path, "fail", worktree="w")
        else:
            suite_lock.release(suite_lock.acquire(tmp_path, "fail", worktree="w"))
    finally:
        handle.close()
    # A refused or finished run leaves no ticket of its own either way.
    remaining = [p.name for p in (tmp_path / suite_lock.QUEUE_DIR).iterdir()]
    assert remaining == ([] if outcome == "deleted" else [path.name])


def test_the_refusal_names_the_holder_and_the_waiters_ahead(held):
    path = _ticket_file(held.dir, age_s=60, pid=4242)
    with open(path, "xb") as ticket:
        assert suite_lock._try_lock(ticket)
        with pytest.raises(
                suite_lock.SuiteLockBusy,
                match=rf"held by holder-wt \(pid {held.pid}\) since \d\d:\d\d, "
                      rf"with 1 earlier arrival queued ahead \(pid 4242\);"):
            suite_lock.acquire(held.dir, "fail", worktree="w")


def test_a_waiter_killed_while_queued_does_not_hold_up_the_queue(held, procs):
    waiter = _lock_process(procs, held.dir, "waiter-wt")
    waiter_pid = int(waiter.expect("PID").split()[1])
    waiter.expect("waiting for the full-suite lock")
    tickets = list((held.dir / suite_lock.QUEUE_DIR).iterdir())
    assert [t.name.split("-")[1] for t in tickets] == [
        f"{waiter_pid}{suite_lock.TICKET_SUFFIX}"]

    _kill_pid(waiter_pid)                      # no cleanup: the ticket stays
    held.holder.send_release()
    held.holder.expect("RELEASED")
    # The dead ticket is seconds old, inside its grace window: it must be
    # passed over as soon as the OS drops its lock, not when the window ends.
    deadline = time.monotonic() + suite_lock.TICKET_GRACE_NS / 2e9
    while True:
        try:
            next_lock = suite_lock.acquire(held.dir, "fail", worktree="next")
            break
        except suite_lock.SuiteLockBusy:
            # Windows frees a killed process's locks soon, not at once.
            assert time.monotonic() < deadline, "a dead waiter still heads the queue"
            time.sleep(0.05)
    suite_lock.release(next_lock)
    # Only the dead waiter's ticket may remain (young tickets are not deleted).
    assert {p.name for p in (held.dir / suite_lock.QUEUE_DIR).iterdir()} <= {
        t.name for t in tickets}


def test_a_new_ticket_a_checker_is_testing_is_retried_not_refused(tmp_path,
                                                                 monkeypatch):
    # A later arrival testing a brand-new ticket holds its lock for a moment;
    # the owner must wait that out, not fail the run.
    module, name = _lock_backend()
    real = getattr(module, name)
    lock_file = tmp_path / suite_lock.LOCK_FILE
    busy = {"left": 1}

    def ticket_busy_once(fd, *args, **kwargs):
        if busy["left"] and not _is_file(fd, lock_file):
            busy["left"] -= 1
            raise OSError(errno.EACCES, os.strerror(errno.EACCES))
        return real(fd, *args, **kwargs)

    monkeypatch.setattr(module, name, ticket_busy_once)
    suite_lock.release(suite_lock.acquire(tmp_path, "fail", worktree="w"))
    assert busy["left"] == 0
    assert not list((tmp_path / suite_lock.QUEUE_DIR).iterdir())


class _InterruptedClock:
    """suite_lock's ``time``, with Ctrl-C arriving during the poll sleep."""

    def __getattr__(self, name):
        return getattr(time, name)

    def sleep(self, seconds: float) -> None:
        raise KeyboardInterrupt


def test_ctrl_c_while_queued_takes_the_ticket_with_it(tmp_path, monkeypatch):
    holder = suite_lock.acquire(tmp_path, "fail", worktree="holder")
    monkeypatch.setattr(suite_lock, "time", _InterruptedClock())
    try:
        with pytest.raises(KeyboardInterrupt):
            suite_lock.acquire(tmp_path, "wait", worktree="interrupted",
                               out=io.StringIO())
    finally:
        suite_lock.release(holder)
    assert not list((tmp_path / suite_lock.QUEUE_DIR).iterdir())
    # Nothing is left to queue behind: a leaked ticket, still locked through
    # this process's open handle, would refuse this run.
    suite_lock.release(suite_lock.acquire(tmp_path, "fail", worktree="next"))


# --- slots: more than one full run at once, where configured -----------------

def test_the_slot_count_comes_from_the_env_then_the_file_then_one(tmp_path):
    assert suite_lock.slot_count({}, tmp_path) == 1
    (tmp_path / suite_lock.SLOTS_FILE).write_text("2\n", encoding="utf-8")
    assert suite_lock.slot_count({}, tmp_path) == 2
    assert suite_lock.slot_count({"PSEUDOLIFE_SUITE_SLOTS": " 3 "}, tmp_path) == 3
    # Windows PowerShell 5.1's Set-Content -Encoding UTF8 writes a BOM.
    (tmp_path / suite_lock.SLOTS_FILE).write_text("2\r\n", encoding="utf-8-sig")
    assert suite_lock.slot_count({}, tmp_path) == 2
    # Its `"2" > file` writes UTF-16: an error that names the file.
    (tmp_path / suite_lock.SLOTS_FILE).write_text("2", encoding="utf-16")
    with pytest.raises(ValueError, match="full-suite.slots"):
        suite_lock.slot_count({}, tmp_path)
    for bad in ("0", "-1", "two", "", "1.5", "1_0", "٢", "9"):
        with pytest.raises(ValueError, match="PSEUDOLIFE_SUITE_SLOTS"):
            suite_lock.slot_count({"PSEUDOLIFE_SUITE_SLOTS": bad}, tmp_path)
        (tmp_path / suite_lock.SLOTS_FILE).write_text(bad, encoding="utf-8")
        with pytest.raises(ValueError, match="full-suite.slots"):
            suite_lock.slot_count({}, tmp_path)


# --- the board lease name, per machine ------------------------------------------

def test_the_lease_name_comes_from_the_env_then_the_file_then_full_suite(tmp_path):
    assert suite_lock.lease_name({}, tmp_path) == "full-suite"
    (tmp_path / suite_lock.LEASE_FILE).write_text("full-suite@box\n", encoding="utf-8")
    assert suite_lock.lease_name({}, tmp_path) == "full-suite@box"
    assert suite_lock.lease_name({"PSEUDOLIFE_SUITE_LEASE": " full-suite@pc "},
                                 tmp_path) == "full-suite@pc"
    (tmp_path / suite_lock.LEASE_FILE).write_text("full-suite@box\r\n", encoding="utf-8-sig")
    assert suite_lock.lease_name({}, tmp_path) == "full-suite@box"
    for bad in ("", "gpu", "full-suite@", "full-suite@a b", "Full-Suite",
                "full-suite@" + "x" * 41, "full-suite-box"):
        with pytest.raises(ValueError, match="PSEUDOLIFE_SUITE_LEASE"):
            suite_lock.lease_name({"PSEUDOLIFE_SUITE_LEASE": bad}, tmp_path)
        (tmp_path / suite_lock.LEASE_FILE).write_text(bad, encoding="utf-8")
        with pytest.raises(ValueError, match="full-suite.lease"):
            suite_lock.lease_name({}, tmp_path)


# --- native Windows full runs, refused where configured -----------------------

def test_the_windows_policy_comes_from_the_env_then_the_file_then_allow(tmp_path):
    assert suite_lock.windows_policy({}, tmp_path) == "allow"
    (tmp_path / suite_lock.WINDOWS_FILE).write_text("refuse\n", encoding="utf-8")
    assert suite_lock.windows_policy({}, tmp_path) == "refuse"
    assert suite_lock.windows_policy({"PSEUDOLIFE_SUITE_WINDOWS": " Allow "}, tmp_path) == "allow"
    (tmp_path / suite_lock.WINDOWS_FILE).write_text("refuse\r\n", encoding="utf-8-sig")
    assert suite_lock.windows_policy({}, tmp_path) == "refuse"
    (tmp_path / suite_lock.WINDOWS_FILE).write_text("refuse", encoding="utf-16")
    with pytest.raises(ValueError, match="full-suite.windows"):
        suite_lock.windows_policy({}, tmp_path)
    for bad in ("", "no", "1", "wsl"):
        with pytest.raises(ValueError, match="PSEUDOLIFE_SUITE_WINDOWS"):
            suite_lock.windows_policy({"PSEUDOLIFE_SUITE_WINDOWS": bad}, tmp_path)
        (tmp_path / suite_lock.WINDOWS_FILE).write_text(bad, encoding="utf-8")
        with pytest.raises(ValueError, match="full-suite.windows"):
            suite_lock.windows_policy({}, tmp_path)


def test_only_a_full_run_on_native_windows_is_refused_and_only_when_configured(tmp_path):
    refuse = {"PSEUDOLIFE_SUITE_WINDOWS": "refuse"}
    refusal = suite_lock.native_windows_refusal
    message = refusal("full", refuse, tmp_path, platform="nt")
    assert message and "ops/wsl-suite.ps1" in message
    assert "PSEUDOLIFE_SUITE_WINDOWS=allow" in message
    assert refusal("targeted", refuse, tmp_path, platform="nt") is None
    assert refusal("full", refuse, tmp_path, platform="posix") is None
    assert refusal("full", {}, tmp_path, platform="nt") is None
    assert refusal("full", {"PSEUDOLIFE_SUITE_WINDOWS": "allow"}, tmp_path,
                   platform="nt") is None


def test_two_slots_hold_two_runs_and_a_third_names_both(tmp_path):
    first = suite_lock.acquire(tmp_path, "fail", worktree="first", slots=2)
    try:
        second = suite_lock.acquire(tmp_path, "fail", worktree="second", slots=2)
        try:
            assert (first.slot, second.slot) == (0, 1)
            # Slot 0 keeps the historical file names, so runs from older code
            # share it; slot 1 has its own lock file and holder record.
            assert suite_lock.read_holder(tmp_path)["worktree"] == "first"
            assert (tmp_path / "full-suite.holder.json").exists()
            assert (tmp_path / "full-suite.1.lock").exists()
            assert suite_lock.read_holder(tmp_path, slot=1)["worktree"] == "second"
            with pytest.raises(suite_lock.SuiteLockBusy,
                               match=r"held by first \(pid \d+\) since \d\d:\d\d "
                                     r"and second \(pid \d+\) since \d\d:\d\d;"):
                suite_lock.acquire(tmp_path, "fail", worktree="third", slots=2)
            # A run configured for one slot waits on slot 0 alone.
            with pytest.raises(suite_lock.SuiteLockBusy):
                suite_lock.acquire(tmp_path, "fail", worktree="one-slot")
        finally:
            suite_lock.release(second)
        # Releasing a slot drops only its own record and frees it.
        assert suite_lock.read_holder(tmp_path, slot=1) is None
        assert suite_lock.read_holder(tmp_path)["worktree"] == "first"
        third = suite_lock.acquire(tmp_path, "fail", worktree="third", slots=2)
        assert third.slot == 1
        suite_lock.release(third)
    finally:
        suite_lock.release(first)
    assert not list((tmp_path / suite_lock.QUEUE_DIR).iterdir())


def test_a_full_run_takes_a_second_slot_when_the_file_allows_two(tmp_path):
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(tmp_path),
               "PSEUDOLIFE_SUITE_LOCK": "fail"}
    (tmp_path / suite_lock.SLOTS_FILE).write_text("2", encoding="utf-8")
    first = suite_lock.take_for_session(_config(["tests"]), environ, TESTS)
    second = suite_lock.take_for_session(_config(["tests"]), environ, TESTS)
    try:
        assert {first.slot, second.slot} == {0, 1}
        with pytest.raises(pytest.UsageError, match=r"\) since \d\d:\d\d and "):
            suite_lock.take_for_session(_config(["tests"]), environ, TESTS)
    finally:
        suite_lock.release(second)
        suite_lock.release(first)
    (tmp_path / suite_lock.SLOTS_FILE).write_text("many", encoding="utf-8")
    with pytest.raises(pytest.UsageError, match="full-suite.slots"):
        suite_lock.take_for_session(_config(["tests"]), environ, TESTS)


def _queue_for_session(tmp_path, *, name=None) -> tuple[threading.Thread, dict]:
    """A full run queueing through take_for_session on a thread; returns the
    thread and a dict that receives the HeldLock."""
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(tmp_path),
               "PSEUDOLIFE_SUITE_LOCK": "wait"}
    result: dict = {}

    def run():
        result["held"] = suite_lock.take_for_session(_config(["tests"]), environ, TESTS)

    thread = threading.Thread(target=run, name=name, daemon=True)
    thread.start()
    deadline = time.monotonic() + START_TIMEOUT
    queue_dir = tmp_path / suite_lock.QUEUE_DIR
    while not (queue_dir.is_dir() and any(queue_dir.iterdir())):
        assert time.monotonic() < deadline, "the run never queued"
        time.sleep(0.02)
    return thread, result


def test_a_raised_slot_count_reaches_runs_already_queued(tmp_path):
    # With a backlog queued under 1, raising the file to 2 must open the
    # second slot to them, not only to later arrivals.
    slots_file = tmp_path / suite_lock.SLOTS_FILE
    slots_file.write_text("1", encoding="utf-8")
    holder = suite_lock.acquire(tmp_path, "fail", worktree="holder")
    thread, result = None, {}
    try:
        thread, result = _queue_for_session(tmp_path)
        slots_file.write_text("2", encoding="utf-8")
        thread.join(10)   # the next poll, 2 s apart, sees the new count
        assert "held" in result, "the queued run never took the second slot"
        assert result["held"].slot == 1
        suite_lock.release(result["held"])
    finally:
        suite_lock.release(holder)
        if thread is not None:
            thread.join(START_TIMEOUT)
        if "held" in result and not result["held"].file.closed:
            suite_lock.release(result["held"])


def test_a_lowered_slot_count_reaches_runs_already_queued(tmp_path, monkeypatch):
    slots_file = tmp_path / suite_lock.SLOTS_FILE
    slots_file.write_text("2", encoding="utf-8")
    holders = [suite_lock.acquire(tmp_path, "fail", worktree=f"holder{i}", slots=2)
               for i in range(2)]
    clock = _GatedClock()
    clock.gates["queued"] = threading.Event()
    monkeypatch.setattr(suite_lock, "time", clock)
    thread = None
    result = {}
    try:
        thread, result = _queue_for_session(tmp_path, name="queued")
        # Finish the old-count attempt before changing the file. A sleep
        # could leave that attempt in flight as the removed slot was freed.
        clock.wait_for(lambda: clock.sleeps["queued"] >= 1, "the first queued poll")
        slots_file.write_text("1", encoding="utf-8")
        suite_lock.release(holders.pop())     # slot 1 frees: no longer ours
        polls = clock.sleeps["queued"]
        clock.gates["queued"].set()
        clock.wait_for(lambda: "held" in result or clock.sleeps["queued"] >= polls + 3,
                       "three polls after lowering the slot count")
        assert "held" not in result, "the queued run took a slot the count dropped"
        suite_lock.release(holders.pop())     # slot 0 frees
        thread.join(START_TIMEOUT)
        assert result["held"].slot == 0
        suite_lock.release(result["held"])
    finally:
        clock.gates["queued"].set()
        for holder in holders:
            suite_lock.release(holder)
        if thread is not None:
            thread.join(START_TIMEOUT)
        if "held" in result and not result["held"].file.closed:
            suite_lock.release(result["held"])


# --- the conftest wiring, end to end ----------------------------------------

def _pytest_env(directory: Path, mode: str) -> dict[str, str]:
    env = dict(os.environ)
    env["PSEUDOLIFE_SUITE_LOCK_DIR"] = str(directory)
    env["PSEUDOLIFE_SUITE_LOCK"] = mode
    env.pop("PSEUDOLIFE_SUITE_SLOTS", None)  # each test sets its own
    env.pop("PSEUDOLIFE_SUITE_WINDOWS", None)
    env.pop("PSEUDOLIFE_SUITE_LEASE", None)
    # These runs never reach a PG test; don't provision a database for them,
    # and don't check the dev server's password for them either: an explicit
    # test DSN is used verbatim, so the full-run password preflight has
    # nothing to resolve. Nothing connects to this DSN in a run that collects
    # no test (checked 2026-09-28 with the port unbound).
    env.pop("PSEUDOLIFE_REQUIRE_TEST_POSTGRES", None)
    env["PSEUDOLIFE_TEST_DATABASE_URL"] = _UNUSED_TEST_DSN
    return env


# Port 1 is never a PostgreSQL server; the name is a disposable one.
_UNUSED_TEST_DSN = "dbname=pseudolife_memory_test host=127.0.0.1 port=1"


def _full_run_collecting_nothing(workers: int = 0) -> list[str]:
    # Paths cover tests/, so the run is full, but every entry is ignored:
    # the lock is taken (or refused) and then nothing is collected (exit 5).
    xdist = ["-n", str(workers)] if workers else ["-p", "no:xdist"]
    return [sys.executable, "-m", "pytest", "tests", "-q", "-p", "no:cacheprovider",
            *xdist, f"--ignore-glob={TESTS / '*'}"]


def test_a_full_pytest_run_refuses_to_queue_in_fail_mode(held, procs):
    run = procs(_full_run_collecting_nothing(), _pytest_env(held.dir, "fail"))
    assert run.drain() == pytest.ExitCode.USAGE_ERROR, run.seen
    assert any(f"holder-wt (pid {held.pid})" in line for line in run.seen), run.seen


def test_a_full_pytest_run_takes_a_second_slot_beside_the_holder(held, procs):
    # The same refusal as above, with the environment allowing two slots:
    # conftest reads the count and the run takes slot 1 instead of queueing.
    env = _pytest_env(held.dir, "fail")
    env["PSEUDOLIFE_SUITE_SLOTS"] = "2"
    run = procs(_full_run_collecting_nothing(), env)
    assert run.drain() == pytest.ExitCode.NO_TESTS_COLLECTED, run.seen
    assert not any("full-suite lock held by" in line for line in run.seen), run.seen


def test_a_full_pytest_run_waits_for_the_holder_then_runs(held, procs):
    run = procs(_full_run_collecting_nothing(), _pytest_env(held.dir, "wait"))
    run.expect(f"waiting for the full-suite lock held by holder-wt (pid {held.pid})")
    held.holder.send_release()
    assert run.drain() == pytest.ExitCode.NO_TESTS_COLLECTED, run.seen
    assert any("full-suite lock acquired after waiting" in line for line in run.seen)
    # pytest_unconfigure released it explicitly: exit alone would free the
    # lock but leave this run's record behind, describing a dead holder.
    assert suite_lock.read_holder(held.dir) is None


def test_an_xdist_run_takes_the_lock_once_in_its_controller(tmp_path, procs):
    # Fail mode, lock free: the controller takes it, so a worker that tried
    # as well would find it held and error out instead of queueing forever.
    # One worker proves the worker path; each one costs a torch import.
    pytest.importorskip("xdist")
    run = procs(_full_run_collecting_nothing(workers=1), _pytest_env(tmp_path, "fail"))
    assert run.drain() == pytest.ExitCode.NO_TESTS_COLLECTED, run.seen
    # The refusal line is the signal: xdist 3.8 still exits 5 when a worker
    # fails in pytest_configure, even with --max-worker-restart=0 (checked).
    assert not any("full-suite lock held by" in line for line in run.seen), run.seen


@pytest.mark.parametrize("listing", [
    "--collect-only", "--fixtures", "--fixtures-per-test", "--markers", "--help",
])
def test_a_listing_pytest_run_over_the_tree_is_not_locked(held, procs, listing):
    # Pins LISTING_OPTIONS to the option names pytest really uses.
    run = procs([*_full_run_collecting_nothing(), listing],
                _pytest_env(held.dir, "fail"))
    assert run.drain() != pytest.ExitCode.USAGE_ERROR, run.seen
    assert not any("full-suite lock held by" in line for line in run.seen), run.seen


def test_a_full_pytest_run_on_windows_is_refused_before_it_queues(tmp_path, procs):
    # The lock directory's file says refuse: on native Windows conftest stops
    # the run before it takes a ticket; elsewhere the setting does nothing.
    (tmp_path / suite_lock.WINDOWS_FILE).write_text("refuse\n", encoding="utf-8")
    run = procs(_full_run_collecting_nothing(), _pytest_env(tmp_path, "fail"))
    if os.name == "nt":
        assert run.drain() == pytest.ExitCode.USAGE_ERROR, run.seen
        assert any("ops/wsl-suite.ps1" in line for line in run.seen), run.seen
        queue_dir = tmp_path / suite_lock.QUEUE_DIR
        assert not queue_dir.exists() or not list(queue_dir.iterdir())
        assert suite_lock.read_holder(tmp_path) is None
    else:
        assert run.drain() == pytest.ExitCode.NO_TESTS_COLLECTED, run.seen


def test_a_targeted_pytest_run_is_not_locked(held, procs):
    target = "tests/test_suite_lock.py::test_mode_waits_locally_and_is_off_on_github_actions"
    run = procs([sys.executable, "-m", "pytest", target, "-q",
                 "-p", "no:cacheprovider", "-p", "no:xdist"],
                _pytest_env(held.dir, "fail"))
    assert run.drain() == pytest.ExitCode.OK, run.seen


# --- a full run whose password the dev server rejects -------------------------
#
# 2026-09-27 (twice, and 2026-09-24 before): a full suite launched from a fresh
# worktree, whose ops/.env was missing or a copy of ops/.env.example, resolved
# the compose default password, the dev server rejected it, and the run went
# to the end with 1,424 PG-backed setup errors: a gate that gated nothing, for
# the machine's one full-suite slot. conftest now asks the server before the
# run queues. These runs go through the real conftest against the real dev
# server, so they need it up and telling passwords apart; the password check
# itself is unit-tested in tests/test_pg_defaults.py against temp env files.

_WRONG_PASSWORD = "not-the-dev-server-password-" + uuid.uuid4().hex
_REFUSAL = "refusing the full suite"
_FIX = "pseudolife-mcp test-login create"
_EXAMPLE_COPY = "rejects the compose default password, as ops/.env is a copy of ops/.env.example"


def _pg_env(directory: Path, mode: str, password: str | None,
            user: str | None = None) -> dict[str, str]:
    """A lock-test environment that resolves the dev server's password the
    way a worktree run does (no explicit DSN), lock in ``mode``: ``password``
    (as ``user``, else the bank owner) as the override, or with ``None`` from
    the checkout's ops/.env, this machine's test login file hidden."""
    env = _pytest_env(directory, mode)
    del env["PSEUDOLIFE_TEST_DATABASE_URL"]
    # The parent's conftest seeded the bench URL from its own password; a
    # child resolving from its ops/.env must seed its own.
    for name in ("PSEUDOLIFE_TEST_PG_PASSWORD", "PSEUDOLIFE_TEST_PG_USER",
                 "PSEUDOLIFE_BENCH_ADMIN_URL", "_PSEUDOLIFE_BENCH_ADMIN_URL_SEEDED"):
        env.pop(name, None)
    # A fresh worktree on a machine without `pseudolife-mcp test-login create`.
    env["PSEUDOLIFE_TEST_PG_LOGIN_FILE"] = str(directory / "no-test-login.env")
    if password is not None:
        env["PSEUDOLIFE_TEST_PG_PASSWORD"] = password
    if user is not None:
        env["PSEUDOLIFE_TEST_PG_USER"] = user
    return env


def _fresh_worktree(tmp_path: Path) -> Path:
    """What a full run imports, copied as a fresh worktree has it: ops/.env
    is a byte copy of ops/.env.example."""
    checkout = _copy_of_the_checkout(tmp_path / "checkout")
    (checkout / "ops").mkdir()
    example = (ROOT / "ops" / ".env.example").read_bytes()
    (checkout / "ops" / ".env.example").write_bytes(example)
    (checkout / "ops" / ".env").write_bytes(example)
    return checkout


def _full_run_in(checkout: Path, *extra: str) -> list[str]:
    return [sys.executable, "-m", "pytest", "tests", "-q", "-p", "no:cacheprovider",
            "-p", "no:xdist", f"--ignore-glob={checkout / 'tests' / '*'}", *extra]


@pytest.fixture
def dev_server_answers(tmp_path):
    """The dev server, when it tells passwords apart: it accepts this run's
    resolved credentials and rejects both a wrong one and the compose
    default a fresh worktree resolves, else the test skips. A server that
    rejects every password fails the accepted-run test; one that accepts any
    (trust auth), or runs on the compose default (as CI's service does),
    never refuses the template copy."""
    pytest.importorskip("psycopg")
    from tests import pg_defaults

    answer = pg_defaults.probe_dev_server()
    if answer != "ok":
        pytest.skip(f"the dev Postgres at {pg_defaults.DEV_HOST_PORT} did not "
                    f"accept this run's credentials ({answer})")
    no_login = {"PSEUDOLIFE_TEST_PG_LOGIN_FILE": str(tmp_path / "no-test-login.env")}
    for label, env in (("a wrong password", {"PSEUDOLIFE_TEST_PG_PASSWORD": _WRONG_PASSWORD}),
                       ("the compose default password", no_login)):
        verdict = pg_defaults.probe_dev_server(env, tmp_path / "no-env-file")
        if verdict != "auth":
            pytest.skip(f"the dev Postgres at {pg_defaults.DEV_HOST_PORT} does not "
                        f"reject {label} ({verdict})")
    return pg_defaults


def test_a_full_pytest_run_from_a_fresh_worktree_is_refused_before_it_queues(
        held, procs, tmp_path, dev_server_answers):
    # The lock is held by another process: a run that queued would print the
    # waiting notice. Refused first, it prints the fix and exits, leaving the
    # holder alone and no ticket behind.
    checkout = _fresh_worktree(tmp_path)
    run = procs(_full_run_in(checkout), _pg_env(held.dir, "wait", None), cwd=checkout)
    assert run.drain(timeout=START_TIMEOUT) == pytest.ExitCode.USAGE_ERROR, run.seen
    refusal = [line for line in run.seen if _REFUSAL in line]
    assert refusal, run.seen
    assert _EXAMPLE_COPY in refusal[0], refusal
    assert _FIX in refusal[0], refusal
    assert "PSEUDOLIFE_TEST_PG_PASSWORD" in refusal[0], refusal
    assert not any("waiting for the full-suite lock" in line for line in run.seen), run.seen
    assert suite_lock.read_holder(held.dir)["pid"] == held.pid
    assert not list((held.dir / suite_lock.QUEUE_DIR).iterdir())


def test_a_full_pytest_run_with_a_rejected_override_names_the_override(
        held, procs, dev_server_answers):
    run = procs(_full_run_collecting_nothing(),
                _pg_env(held.dir, "wait", _WRONG_PASSWORD))
    assert run.drain(timeout=START_TIMEOUT) == pytest.ExitCode.USAGE_ERROR, run.seen
    refusal = [line for line in run.seen if _REFUSAL in line]
    assert refusal, run.seen
    assert "correct or unset PSEUDOLIFE_TEST_PG_PASSWORD" in refusal[0], refusal
    assert not any(_WRONG_PASSWORD in line for line in run.seen), run.seen


def test_a_full_pytest_run_the_server_accepts_takes_the_lock(tmp_path, procs,
                                                             dev_server_answers):
    user, password = dev_server_answers.default_login()
    run = procs(_full_run_collecting_nothing(), _pg_env(tmp_path, "fail", password, user))
    assert run.drain() == pytest.ExitCode.NO_TESTS_COLLECTED, run.seen
    assert not any(_REFUSAL in line for line in run.seen), run.seen


def test_a_targeted_pytest_run_from_a_fresh_worktree_gets_one_line_and_runs(
        held, procs, tmp_path, dev_server_answers):
    # -k narrows the run: targeted, so the held lock is ignored and the run
    # collects nothing (exit 5) after one line saying why its PG tests
    # would error.
    checkout = _fresh_worktree(tmp_path)
    run = procs(_full_run_in(checkout, "-k", "nothing_matches_this"),
                _pg_env(held.dir, "fail", None), cwd=checkout)
    assert run.drain() == pytest.ExitCode.NO_TESTS_COLLECTED, run.seen
    notes = [line for line in run.seen if _EXAMPLE_COPY in line]
    assert len(notes) == 1, run.seen
    assert notes[0].startswith("note: "), notes
    assert _FIX in notes[0]
    assert not any(_REFUSAL in line for line in run.seen), run.seen


def test_a_github_actions_run_is_never_asked_for_a_password(tmp_path, procs,
                                                            dev_server_answers):
    # CI hands the fixtures a full DSN and runs with the lock off; the check
    # gates on the lock's conditions, so even without the DSN it stays out of
    # the way there. The full run collects nothing and exits 5.
    checkout = _fresh_worktree(tmp_path)
    env = _pg_env(tmp_path, "wait", None)
    del env["PSEUDOLIFE_SUITE_LOCK"]
    env["GITHUB_ACTIONS"] = "true"
    run = procs(_full_run_in(checkout), env, cwd=checkout)
    assert run.drain() == pytest.ExitCode.NO_TESTS_COLLECTED, run.seen
    assert not any(_EXAMPLE_COPY in line for line in run.seen), run.seen
    assert not any(_REFUSAL in line for line in run.seen), run.seen


# --- a tree that changes while its run is queued ------------------------------
#
# 2026-09-25: a full run launched at 14:59 got the lock at 17:46. At ~15:50
# its session merged master, which changed CoordinationConfig's defaults in
# pseudolife_memory/utils/config.py. conftest had imported that module
# (through the suite's fake embedder, since deleted) before the run queued, and everything else
# was imported at collection, after the lock: the run tested the old defaults
# against the new test files, and 9 tests failed that passed alone.

def _package_in_checkout() -> bool:
    """Whether this checkout still carries the frozen package: its
    ``__init__.py``, as conftest asks (a deleted package's ignored
    __pycache__ folders leave the directory behind)."""
    return (ROOT / "pseudolife_memory" / "__init__.py").is_file()


def _copy_of_the_checkout(dest: Path) -> Path:
    """What a full run imports before it queues, copied to ``dest``: the
    package-free guard conftest loads (rust/harness_support), the frozen
    package while the checkout has it (imported only after the lock, by
    package tests' fixtures), the non-test files of tests/ (conftest and its
    helpers), and pyproject.toml (rootdir, markers). No test files: nothing
    is collected."""
    shutil.copytree(ROOT / "rust" / "harness_support", dest / "rust" / "harness_support",
                    ignore=shutil.ignore_patterns("__pycache__", "test_*.py"))
    if _package_in_checkout():
        shutil.copytree(ROOT / "pseudolife_memory", dest / "pseudolife_memory",
                        ignore=shutil.ignore_patterns("__pycache__"))
    (dest / "tests").mkdir()
    for path in TESTS.glob("*.py"):
        if not path.name.startswith("test_"):
            shutil.copy2(path, dest / "tests" / path.name)
    shutil.copy2(ROOT / "pyproject.toml", dest / "pyproject.toml")
    return dest


# The tree code conftest imports before the run queues is the package-free
# guard: since the suite loads without the frozen package, its modules are
# imported only after the lock (by the package tests' fixtures).
@pytest.mark.parametrize(("workers", "changed", "named"), [
    (0, "rust/harness_support/database_guard.py", "rust/harness_support/database_guard.py"),
    (1, "rust/harness_support/database_guard.py", "rust/harness_support/database_guard.py"),
    # conftest read ops/.env for the bench URL; a worktree's pre-flight
    # copies it in, and a copy made while the run queued is a change too.
    (0, "ops/.env", "ops/.env (created)"),
], ids=["one-process", "xdist", "env-file"])
def test_a_queued_run_whose_imported_code_changed_refuses_to_run(held, procs,
                                                                 tmp_path, workers,
                                                                 changed, named):
    if workers:
        pytest.importorskip("xdist")
    checkout = _copy_of_the_checkout(tmp_path / "checkout")
    run = procs([sys.executable, "-m", "pytest", "tests", "-q",
                 "-p", "no:cacheprovider",
                 *(["-n", str(workers)] if workers else ["-p", "no:xdist"]),
                 f"--ignore-glob={checkout / 'tests' / '*'}"],
                _pytest_env(held.dir, "wait"), cwd=checkout)
    run.expect(f"waiting for the full-suite lock held by holder-wt (pid {held.pid})")
    target = checkout / changed
    target.parent.mkdir(exist_ok=True)
    before = target.read_text(encoding="utf-8") if target.exists() else ""
    target.write_text(before + "\n# changed while queued\n", encoding="utf-8")

    # The holder keeps the lock throughout: the run must see the change on
    # its next poll and leave the queue, not wait out its turn to find out.
    assert run.drain(timeout=START_TIMEOUT) == pytest.ExitCode.USAGE_ERROR, run.seen
    refusal = [line for line in run.seen if "changed while this run was queued" in line]
    assert refusal and refusal[0].endswith(f": {named}"), run.seen
    assert not any("full-suite lock acquired" in line for line in run.seen), run.seen
    # Refused in the controller's pytest_configure, before xdist's
    # pytest_sessionstart could start a worker: xdist prints "bringing up
    # nodes..." as it starts them (seen at -q in this test's RED run).
    assert not any("bringing up nodes" in line for line in run.seen), run.seen
    # The holder was never disturbed, and the refused run left no ticket
    # for later arrivals to queue behind.
    assert suite_lock.read_holder(held.dir)["pid"] == held.pid
    assert not list((held.dir / suite_lock.QUEUE_DIR).iterdir())


@pytest.mark.parametrize("changed", ["ini", "read file"])
def test_a_queued_run_also_refuses_when_its_ini_or_a_file_conftest_read_changed(
        tmp_path, changed):
    # pytest reads the ini before conftest loads, and conftest reads ops/.env
    # for the bench URL at import; neither is read again at collection.
    checkout = tmp_path / "checkout"
    (checkout / "tests").mkdir(parents=True)
    ini = checkout / "pyproject.toml"
    ini.write_text("[tool.pytest.ini_options]\n", encoding="utf-8")
    env_file = checkout / "ops" / ".env"
    env_file.parent.mkdir()
    env_file.write_text("POSTGRES_PASSWORD=old\n", encoding="utf-8")
    config = _config([str(checkout / "tests")], cwd=checkout)
    config.inipath = ini
    locks = tmp_path / "locks"
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(locks), "PSEUDOLIFE_SUITE_LOCK": "wait"}
    holder = suite_lock.acquire(locks, "fail", worktree="holder")
    result: dict = {}

    def run():
        try:
            result["held"] = suite_lock.take_for_session(
                config, environ, checkout / "tests", read_files=(env_file,))
        except BaseException as exc:  # noqa: BLE001 — handed to the test thread
            result["error"] = exc

    thread = threading.Thread(target=run, daemon=True)
    thread.start()
    try:
        queue_dir = locks / suite_lock.QUEUE_DIR
        deadline = time.monotonic() + START_TIMEOUT
        while thread.is_alive() and not any(queue_dir.iterdir()):
            assert time.monotonic() < deadline, "the run never queued"
            time.sleep(0.02)
        if changed == "ini":
            ini.write_text("[tool.pytest.ini_options]\naddopts = \"-x\"\n",
                           encoding="utf-8")
        else:
            env_file.write_text("POSTGRES_PASSWORD=new\n", encoding="utf-8")
        thread.join(START_TIMEOUT)
        assert isinstance(result.get("error"), pytest.UsageError), result
        assert ("pyproject.toml" if changed == "ini" else "ops/.env") in str(result["error"])
        assert suite_lock.read_holder(locks)["worktree"] == "holder"
    finally:
        suite_lock.release(holder)
        thread.join(START_TIMEOUT)
        if "held" in result:
            suite_lock.release(result["held"])


def _imported(monkeypatch, path: Path, source: str) -> None:
    """Write ``source`` to ``path`` and import it, as conftest imports a
    module before its run queues. It leaves sys.modules with the test."""
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(source, encoding="utf-8")
    name = f"_suite_lock_probe_{uuid.uuid4().hex}"
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    monkeypatch.setitem(sys.modules, name, module)


def test_changed_deleted_and_created_files_are_named_and_an_identical_rewrite_is_not(
        tmp_path, monkeypatch):
    for name in ("same", "edited", "deleted"):
        _imported(monkeypatch, tmp_path / "pkg" / f"{name}.py", f"NAME = {name!r}\n")
    sources = suite_lock.imported_sources(tmp_path)
    assert sorted(path.name for path in sources) == ["deleted.py", "edited.py", "same.py"]
    absent = tmp_path / "ops" / ".env"      # a read file that was not there yet
    sources[absent.resolve()] = None

    same = tmp_path / "pkg" / "same.py"
    same.write_text(same.read_text(encoding="utf-8"), encoding="utf-8")
    later = time.time() + 60          # a checkout that rewrote it: content counts
    os.utime(same, (later, later))
    (tmp_path / "pkg" / "edited.py").write_text("NAME = 'new'\n", encoding="utf-8")
    (tmp_path / "pkg" / "deleted.py").unlink()
    absent.parent.mkdir()
    absent.write_text("X=1\n", encoding="utf-8")
    assert suite_lock.changed_sources(sources, tmp_path) == [
        "ops/.env (created)", "pkg/deleted.py (deleted)", "pkg/edited.py"]


def test_the_interpreter_under_the_checkout_is_not_the_checkout_code(tmp_path,
                                                                    monkeypatch):
    # A .venv inside the checkout (as the maintainer's main one has) holds the
    # interpreter's packages; they are not what a merge changes.
    venv = tmp_path / ".venv"
    _imported(monkeypatch, venv / "Lib" / "site-packages" / "vendored.py", "X = 1\n")
    _imported(monkeypatch, tmp_path / "pkg" / "own.py", "X = 1\n")
    monkeypatch.setattr(sys, "prefix", str(venv))
    monkeypatch.setattr(sys, "exec_prefix", str(venv))
    # A prefix that holds the checkout (a system Python's /usr over
    # /usr/src/app) must not hide the checkout's own code.
    monkeypatch.setattr(sys, "base_prefix", str(tmp_path.parent))
    assert [path.name for path in suite_lock.imported_sources(tmp_path)] == ["own.py"]


def test_the_scan_finds_the_modules_conftest_imports_at_load():
    # Only that the scanner reaches them in a real session: the lock itself
    # and the package-free database guard conftest imports at load. That
    # they are fingerprinted before a queued run waits is the end-to-end
    # test's job.
    sources = {path.relative_to(ROOT).as_posix()
               for path in suite_lock.imported_sources(ROOT)}
    expected = {"tests/conftest.py", "tests/suite_lock.py",
                "rust/harness_support/database_guard.py"}
    assert expected <= sources


# --- the board mirror's inputs ---------------------------------------------------
#
# A full run mirrors its OS lock on the board as the lease ``full-suite``
# (holder, expected end, notices) through the native client's `lease hold`
# (``suite_lock.board_mirror``, ``NativeBoardMirror``). What the suite lock
# hands it (the environment snapshot, the expected run time from recorded
# durations) and the mirror's gate, hold and release are tested here, the
# client stood in for by a script.


def test_board_environment_keeps_only_what_the_mirror_needs():
    # conftest snapshots these before tests/client_environment.py strips the
    # token and points the daemon URL at an unroutable port.
    environ = {"PSEUDOLIFE_MCP_TOKEN": "t", "PSEUDOLIFE_MCP_TOKEN_FILE": "f",
               "PSEUDOLIFE_MCP_DAEMON_URL": "http://127.0.0.1:8765",
               "PSEUDOLIFE_AGENT_PROJECT": "p", "PSEUDOLIFE_MCP_DATABASE_URL": "secret",
               "PSEUDOLIFE_LEASES_HELD": "full-suite", "PSEUDOLIFE_LEASE_LOCK_DIR": "d",
               "PSEUDOLIFE_LEASES_HELD_PIDS": "{}", "WSLENV": "w", "PATH": "x"}
    assert suite_lock.board_environment(environ) == {
        "PSEUDOLIFE_MCP_TOKEN": "t", "PSEUDOLIFE_MCP_TOKEN_FILE": "f",
        "PSEUDOLIFE_MCP_DAEMON_URL": "http://127.0.0.1:8765", "PSEUDOLIFE_AGENT_PROJECT": "p",
        "PSEUDOLIFE_LEASES_HELD": "full-suite", "PSEUDOLIFE_LEASE_LOCK_DIR": "d",
        "PSEUDOLIFE_LEASES_HELD_PIDS": "{}", "WSLENV": "w"}
    assert suite_lock.board_environment({}) == {}
    source = (TESTS / "conftest.py").read_text(encoding="utf-8")
    assert source.index("suite_lock.board_environment(") < source.index(
        "isolate_client_environment(os.environ")


def test_expected_seconds_is_the_median_of_recent_runs_or_the_default(tmp_path):
    assert suite_lock.expected_seconds(tmp_path) == suite_lock.DEFAULT_EXPECT_SECONDS == 1500
    for seconds in (900, 1100, 1300, 5000, 1000, 1200):
        suite_lock.record_duration(tmp_path, seconds, worktree="wt")
    with (tmp_path / suite_lock.DURATIONS_FILE).open("a", encoding="utf-8") as f:
        f.write("not json\n{\"seconds\": \"nine\"}\n")
    # The last EXPECT_SAMPLE runs: 1100, 1300, 5000, 1000, 1200 -> 1200.
    assert suite_lock.EXPECT_SAMPLE == 5
    assert suite_lock.expected_seconds(tmp_path) == 1200
    assert suite_lock.expected_seconds(tmp_path / "absent") == 1500


def test_release_records_how_long_the_run_held_the_lock(tmp_path):
    held_lock = suite_lock.acquire(tmp_path, "fail", worktree="wt-x")
    suite_lock.release(held_lock)
    [line] = (tmp_path / suite_lock.DURATIONS_FILE).read_text(encoding="utf-8").splitlines()
    record = json.loads(line)
    assert record["worktree"] == "wt-x" and 0 <= record["seconds"] < 60
    assert "ended" in record
    for _ in range(60):
        suite_lock.release(suite_lock.acquire(tmp_path, "fail", worktree="wt-x"))
    lines = (tmp_path / suite_lock.DURATIONS_FILE).read_text(encoding="utf-8").splitlines()
    assert len(lines) == suite_lock.DURATIONS_KEEP == 50


def test_the_duration_record_names_when_the_run_queued_and_started(tmp_path):
    """``board-audit stats`` reads the queue wait (started minus queued) and
    the hold from this file, so ``release`` records both stamps; a record
    written without them (an older tree) keeps the old shape, and
    ``expected_seconds`` reads either."""
    from datetime import datetime
    held_lock = suite_lock.acquire(tmp_path, "fail", worktree="wt-x")
    assert held_lock.queued_at and held_lock.started_at
    assert datetime.fromisoformat(held_lock.queued_at) <= datetime.fromisoformat(
        held_lock.started_at)
    suite_lock.release(held_lock)
    [line] = (tmp_path / suite_lock.DURATIONS_FILE).read_text(encoding="utf-8").splitlines()
    record = json.loads(line)
    assert set(record) == {"seconds", "worktree", "ended", "queued_at", "started_at"}
    assert (record["queued_at"], record["started_at"]) == (
        held_lock.queued_at, held_lock.started_at)
    assert datetime.fromisoformat(record["started_at"]) <= datetime.fromisoformat(
        record["ended"])
    # Backward compatible: the stamps are optional, and a record without
    # them is the shape every run before them wrote.
    suite_lock.record_duration(tmp_path, 900, worktree="wt-y")
    old, = [json.loads(line) for line in
            (tmp_path / suite_lock.DURATIONS_FILE).read_text(encoding="utf-8").splitlines()][1:]
    assert set(old) == {"seconds", "worktree", "ended"}
    assert suite_lock.expected_seconds(tmp_path) >= 1


# 2026-11-03: twice in one night a Windows-side `lease run full-suite` holder
# (a CPU-heavy native build) and a WSL full suite ran at once on the same
# machine. The WSL run's OS lock cannot see the Windows lock, so the board
# lease is the only record of that holder; the run printed "carries on" and
# started pytest anyway. A full run now waits for a live board holder of its
# lease once it holds the OS lock, the way it waits for the lock.


# Each case: the marker's lease names, whose pid the marker records for
# full-suite ("ancestor": this process's parent; "other": a live process
# that is not an ancestor), the lease lock file here, WSLENV, and whether
# the run counts as enclosed (and so skips the board).
ENCLOSING_CASES = {
    # `lease run full-suite -- python -m pytest tests/`: the recorded pid is
    # a live ancestor.
    "ancestor": ("gpu,full-suite", "ancestor", "absent", None, True),
    # A recorded pid that is alive but not an ancestor: some other run's
    # marker leaked into this environment (Opus review of #1174, round 2),
    # and no lock here vouches for it.
    "live-non-ancestor": ("gpu,full-suite", "other", "free", None, False),
    # A leaked pid, but the lock here is held: a `lease run` without the pid
    # record (the Rust shim's) started this run inside the leaking one, so
    # the lock decides, as without a pid (round 3).
    "stale-pid-lock-held": ("gpu,full-suite", "other", "held", None, True),
    "other-lease": ("gpu", "ancestor", "held", None, False),
    # A run without the pid record (the Rust shim's `lease run`, older code)
    # on this machine: its lock here held.
    "no-pid-lock-held": ("gpu,full-suite", None, "held", None, True),
    "no-pid-stale-marker": ("gpu,full-suite", None, "free", None, False),
    # No lock file and no pid: nothing here vouches for it.
    "no-pid-no-lock": ("gpu,full-suite", None, "absent", None, False),
    # Across WSL: ops/wsl-suite.ps1 forwards only names whose Windows lock
    # it saw held, through WSLENV.
    "forwarded-from-windows": ("full-suite", None, "absent",
                               "PSEUDOLIFE_MCP_TOKEN:PSEUDOLIFE_LEASES_HELD", True),
    # Lock files are never deleted, so one WSL-side `lease run` or `lease
    # hold` leaves a free one for good; the forwarded marker still wins
    # (round 3).
    "forwarded-over-stale-lock": ("full-suite", None, "free",
                                  "PSEUDOLIFE_MCP_TOKEN:PSEUDOLIFE_LEASES_HELD", True),
}


def _ps_quote(text) -> str:
    return "'" + str(text).replace("'", "''") + "'"


# Each case: the lease lock here, the pid recorded for full-suite
# ("ancestor": this test process, an ancestor of the script; "other": a live
# process that is not), and whether the marker crosses into WSL.
WSL_FORWARD_CASES = {
    "held-no-pid": ("held", None, True),
    "free-no-pid": ("free", None, False),
    # Opus review of #1174, round 3: the same live-ancestor check as
    # BoardMirror._enclosed, before the lock.
    "ancestor-no-lock": ("absent", "ancestor", True),
    "non-ancestor-free": ("free", "other", False),
}


@pytest.mark.skipif(os.name != "nt" or not shutil.which("pwsh"),
                    reason="ops/wsl-suite.ps1 runs on Windows under pwsh")
@pytest.mark.parametrize("case", list(WSL_FORWARD_CASES))
def test_wsl_suite_forwards_a_lease_marker_only_while_its_windows_lock_is_held(
        tmp_path, case):
    # Opus review of #1174, round 2: `lease run full-suite -- pwsh
    # ops/wsl-suite.ps1` waited forever on its own parent, because the
    # marker never reached WSL. A stand-in for wsl.exe records the
    # environment the script hands to WSL. The caller's own WSLENV names the
    # marker too, which must not let it cross unchecked (round 3).
    lock, pid, forwarded = WSL_FORWARD_CASES[case]
    leases = tmp_path / "leases"
    leases.mkdir()
    # The lease CLI's lock file for "full-suite" (lease-<name>.lock), locked
    # on its first byte as the CLI and this suite's own lock do.
    lock_file = leases / "lease-full-suite.lock"
    held = None
    if lock == "held":
        held = open(lock_file, "a+b")  # noqa: SIM115 - held until the finally below
        assert suite_lock._try_lock(held)
    elif lock == "free":
        lock_file.touch()
    other = None
    pids = {}
    if pid == "ancestor":
        pids = {"full-suite": os.getpid()}
    elif pid == "other":
        other = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
        pids = {"full-suite": other.pid}
    seen = tmp_path / "seen.txt"
    driver = tmp_path / "driver.ps1"
    driver.write_text(
        "function global:wsl.exe {\n"
        "    if ($args -contains 'wslpath') { $global:LASTEXITCODE = 0; return '/mnt/x/root' }\n"
        f"    [IO.File]::WriteAllText({_ps_quote(seen)},"
        " \"$env:WSLENV`n$env:PSEUDOLIFE_LEASES_HELD`n$env:PSEUDOLIFE_LEASE_LAUNCHER\")\n"
        "    $global:LASTEXITCODE = 0\n"
        "}\n"
        f"& {_ps_quote(ROOT / 'ops' / 'wsl-suite.ps1')}\n",
        encoding="utf-8")
    digests = tmp_path / "digests"
    digests.mkdir()
    key = hashlib.sha256(b"launching-session").hexdigest()
    (digests / "claude-4242.host").write_text(f"{key}\n{key}\n", encoding="utf-8")
    env = {key: value for key, value in os.environ.items()
           if key not in ("WSLENV", "PSEUDOLIFE_LEASES_HELD_PIDS", "PSEUDOLIFE_LEASE_LAUNCHER",
                          "CODEX_THREAD_ID", "CODEX_SESSION_ID")}
    env.update({"PSEUDOLIFE_LEASES_HELD": "gpu,full-suite",
                # #2390: the launching session's id goes over too, so the
                # run's `lease hold` does not mail that session.
                "CLAUDE_CODE_SESSION_ID": "launching-session",
                # ... and this process's host record confirms it is the id
                # its own board row carries.
                "CLAUDE_PID": "4242",
                "PSEUDOLIFE_DIGEST_DIR": str(digests),
                "WSLENV": "KEEPME:PSEUDOLIFE_LEASES_HELD/u",
                "PSEUDOLIFE_LEASE_LOCK_DIR": str(leases),
                "PSEUDOLIFE_WSL_SUITE_SOURCE": "worktree",
                "PSEUDOLIFE_TEST_PG_LOGIN_FILE": str(tmp_path / "no-login.env")})
    if pids:
        env["PSEUDOLIFE_LEASES_HELD_PIDS"] = json.dumps(pids)
    try:
        done = subprocess.run(["pwsh", "-NoProfile", "-File", str(driver)], env=env,
                              capture_output=True, text=True, timeout=120)
    finally:
        if held is not None:
            suite_lock._unlock(held)
            held.close()
        if other is not None:
            other.kill()
            other.wait()
    assert done.returncode == 0, done.stderr
    wslenv, marker, launcher = seen.read_text(encoding="utf-8").split("\n")
    entries = [entry.split("/", 1)[0] for entry in wslenv.split(":")]
    assert "KEEPME" in entries  # the caller's other entries still go over
    assert "PSEUDOLIFE_LEASE_LAUNCHER" in entries and launcher == "launching-session"
    if forwarded:
        assert entries.count("PSEUDOLIFE_LEASES_HELD") == 1
        assert marker == "full-suite"  # gpu's lock is not held here: dropped
    else:
        assert "PSEUDOLIFE_LEASES_HELD" not in entries


def test_the_mirror_is_optional_and_off_by_default(tmp_path):
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(tmp_path)}
    held_lock = suite_lock.take_for_session(_config(["tests"]), environ, TESTS)
    try:
        assert held_lock is not None and held_lock.mirror is None
    finally:
        suite_lock.release(held_lock)


# --- review findings (2026-09-28): the board never delays, never outlives ------
#
# A slow board must cost the run nothing: the mirror's board traffic runs on
# its own thread, and the OS lock is released before the board is told.


def suite_lock_is_free(directory):
    """Whether the suite lock file in ``directory`` exists and nobody holds
    it, probed with the lock's own primitives (the frozen package's os_lock
    probe made the same flock / msvcrt call). A free lock is taken for an
    instant and let go; a missing file is never created."""
    try:
        handle = open(directory / suite_lock.LOCK_FILE, "rb")  # not "a": no create
    except FileNotFoundError:
        return False
    with handle:
        if not suite_lock._try_lock(handle):
            return False
        suite_lock._unlock(handle)
        return True


def test_a_corrupt_durations_file_falls_back_to_the_default(tmp_path):
    (tmp_path / suite_lock.DURATIONS_FILE).write_text(
        '{"seconds": Infinity}\n{"seconds": NaN}\n{"seconds": 1e400}\n', encoding="utf-8")
    assert suite_lock.expected_seconds(tmp_path) == suite_lock.DEFAULT_EXPECT_SECONDS
    (tmp_path / suite_lock.DURATIONS_FILE).write_bytes(b"\xff\xfe\x00garbage")
    assert suite_lock.expected_seconds(tmp_path) == suite_lock.DEFAULT_EXPECT_SECONDS
    held_lock = suite_lock.acquire(tmp_path, "fail", worktree="w")
    suite_lock.release(held_lock)  # an unreadable file never stops the unlock
    assert suite_lock_is_free(tmp_path)


def test_only_runs_that_ran_their_tests_are_timed(tmp_path):
    held_lock = suite_lock.acquire(tmp_path, "fail", worktree="w")
    suite_lock.release(held_lock, record=False)  # interrupted, collection error...
    assert not (tmp_path / suite_lock.DURATIONS_FILE).exists()
    source = (TESTS / "conftest.py").read_text(encoding="utf-8")
    assert "record=" in source and "exitstatus" in source


def test_the_mirror_is_built_only_for_a_run_that_takes_the_lock(held):
    environ = {"PSEUDOLIFE_SUITE_LOCK_DIR": str(held.dir), "PSEUDOLIFE_SUITE_LOCK": "fail"}

    def factory():
        raise AssertionError("a targeted run built the board mirror")

    assert suite_lock.take_for_session(_config(["tests/test_changelog_fragments.py"]), environ, TESTS,
                                       mirror=factory) is None
    built = []
    with pytest.raises(pytest.UsageError):  # full, and refused: the factory ran first
        suite_lock.take_for_session(_config(["tests"]), environ, TESTS,
                                    mirror=lambda: built.append(1))
    assert built == [1]


def test_the_board_environment_never_shows_its_token():
    env = suite_lock.board_environment({"PSEUDOLIFE_MCP_TOKEN": "tok-SECRET-x",
                                        "PSEUDOLIFE_MCP_DAEMON_URL": "http://127.0.0.1:8765"})
    assert env["PSEUDOLIFE_MCP_TOKEN"] == "tok-SECRET-x"
    assert "tok-SECRET" not in repr(env) and "tok-SECRET" not in str(env)




# --- the native board mirror (a stand-in for `pseudolife-mcp lease`) ------------

FAKE_LEASE_CLIENT = '''
import json, os, sys, time, uuid
from pathlib import Path

import psutil

state = Path(os.environ["FAKE_LEASE_STATE"])
log = state.with_suffix(".log.d")
args = sys.argv[1:]


def put(path, text):
    # Readers run beside the writer (a hold starts with the check that
    # confirms it): write aside and replace, which Windows refuses while a
    # reader has the file open, so retry.
    aside = path.with_name(f"{path.name}.{uuid.uuid4().hex}.tmp")
    aside.write_text(text, encoding="utf-8")
    for _ in range(200):
        try:
            os.replace(aside, path)
            return
        except PermissionError:
            time.sleep(0.01)
    raise SystemExit(f"fake client: could not replace {path}")


def take(handle):
    # The suite lock's own lock call (tests/suite_lock.py _try_lock).
    try:
        if os.name == "nt":
            import msvcrt
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        return False
    return True


def load():
    for _ in range(200):
        try:
            return json.loads(state.read_text(encoding="utf-8"))
        except (ValueError, PermissionError):
            time.sleep(0.01)
    raise SystemExit("fake client: the board state never parsed")


def note(record):
    # One file per record: appends from two processes interleave on Windows.
    log.mkdir(exist_ok=True)
    put(log / f"{time.time_ns():020d}-{uuid.uuid4().hex}.json", json.dumps(record))


note({"argv": args, "token": os.environ.get("PSEUDOLIFE_MCP_TOKEN"),
      "url": os.environ.get("PSEUDOLIFE_MCP_DAEMON_URL")})
if args[:2] == ["lease", "check"]:
    shown = load()
    if "then" in shown:
        put(state, json.dumps(shown["then"]))  # this answer once, then the next state
    if "exit" in shown:
        sys.exit(shown["exit"])
    if "text" in shown:
        print(shown["text"])
        sys.exit(0)
    print(json.dumps({"name": args[2], "held": True, "local": {"state": "held"},
                      "board": shown["board"]}))
    sys.exit(1)
if args[:2] == ["lease", "hold"]:
    shown = load()
    if "hold_exit" in shown:
        sys.exit(shown["hold_exit"])
    lock_dir = os.environ.get("PSEUDOLIFE_LEASE_LOCK_DIR")
    if lock_dir:
        # Like `lease hold`: the lease's lock file here first; one another
        # process holds ends the hold with 75 once --timeout passes.
        lock = open(Path(lock_dir) / f"lease-{args[2]}.lock", "a+b")
        limit = (float(args[args.index("--timeout") + 1].rstrip("s"))
                 if "--timeout" in args else 3600.0)
        end = time.monotonic() + limit
        while not take(lock):
            if time.monotonic() >= end:
                sys.exit(75)
            time.sleep(0.05)
    board = shown.get("board")
    if isinstance(board, dict) and board.get("available"):
        # The board's answer to the hold: the lease (`lease hold` registers
        # as lease-hold@<instance id>, and its purpose is the run's), or a
        # queue behind the holder it already shows (each hold registers as
        # a new agent, so the daemon never hands it another's lease) or
        # behind the holder `taken_by` names, who got there first.
        try:
            instance = (Path(os.environ["PSEUDOLIFE_LEASE_LOCK_DIR"]) / "instance.id"
                        ).read_text(encoding="ascii").strip()
            label = f"lease-hold@{instance}"
        except (KeyError, OSError):
            label = "lease-hold"
        board["holder"] = shown.get("taken_by") or board.get("holder") or {
            "label": label, "name": "", "purpose": args[args.index("--purpose") + 1]}
        put(state, json.dumps(shown))
    # The hold now owns the lock and has answered the board: a test that
    # changes the board after this cannot be overwritten by that answer.
    note({"holding": args[2]})
    pid = int(args[args.index("--while-pid") + 1])
    while psutil.pid_exists(pid):
        time.sleep(0.05)
    note({"released": args[2]})
    sys.exit(0)
sys.exit(2)
'''

FREE_BOARD = {"available": True, "holder": None, "queued": 0}
# The fake hold's record once it owns the lock and has answered the board.
HOLDING = {"holding": "full-suite"}
WINDOWS_HOLDER = {"available": True, "queued": 0, "holder": {
    "label": "claude-code", "name": "W9", "agent_id": "a" * 32,
    "purpose": "lease run full-suite: cargo build"}}


@pytest.fixture()
def fake_lease(tmp_path, monkeypatch):
    script = tmp_path / "fake_lease_client.py"
    script.write_text(FAKE_LEASE_CLIENT, encoding="utf-8")
    state = tmp_path / "board.json"
    monkeypatch.setenv("FAKE_LEASE_STATE", str(state))
    leases = tmp_path / "leases"
    leases.mkdir()

    def show(board=None, **extra):
        aside = state.with_name(f"{state.name}.{uuid.uuid4().hex}.tmp")
        aside.write_text(json.dumps({"board": board, **extra}), encoding="utf-8")
        for _ in range(200):  # a client may be reading it (Windows refuses then)
            try:
                os.replace(aside, state)
                return
            except PermissionError:
                time.sleep(0.01)
        raise AssertionError(f"could not replace {state}")

    def log():
        path = state.with_suffix(".log.d")
        if not path.exists():
            return []
        return [json.loads(entry.read_text(encoding="utf-8"))
                for entry in sorted(path.glob("*.json"))]

    def calls(verb):
        return [entry for entry in log()
                if entry.get("argv", [None, None])[:2] == ["lease", verb]]

    def wait_for(predicate, timeout=20.0):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if predicate():
                return True
            time.sleep(0.05)
        return False

    def mirror(**environ):
        env = {"PSEUDOLIFE_LEASE_LOCK_DIR": str(leases), "PSEUDOLIFE_MCP_TOKEN": "board-token",
               "PSEUDOLIFE_MCP_DAEMON_URL": "http://127.0.0.1:8765", **environ}
        return suite_lock.NativeBoardMirror(
            "full-suite", [sys.executable, str(script)], purpose="pytest pid 1 in wt",
            expect=90, worktree=str(tmp_path / "wt"), environ=env, out=io.StringIO())

    return SimpleNamespace(show=show, log=log, calls=calls, wait_for=wait_for,
                           mirror=mirror, leases=leases)


def test_the_run_waits_for_a_live_board_holder_then_holds_the_lease(fake_lease):
    # 2026-11-03: a Windows `lease run full-suite` holds a lock a WSL run
    # cannot see; the board names it, and the run waits for it.
    fake_lease.show(WINDOWS_HOLDER)
    mirror = fake_lease.mirror()
    mirror.hold()
    assert not mirror.admitted(0.01)
    assert mirror.blocked_by() == ('the board shows full-suite held by W9, '
                                   'purpose "lease run full-suite: cargo build"')
    assert fake_lease.calls("hold") == []  # nothing is held while the run waits
    fake_lease.show(FREE_BOARD)
    # Admitted only once the board shows this run's own hold.
    assert fake_lease.wait_for(lambda: mirror.admitted(0.01))
    (hold,) = fake_lease.calls("hold")
    argv = hold["argv"]
    assert argv[2] == "full-suite"
    assert argv[argv.index("--expect") + 1] == "90s"
    assert argv[argv.index("--purpose") + 1] == "pytest pid 1 in wt"
    assert Path(argv[argv.index("--worktree") + 1]).name == "wt"
    # A lease lock another process here holds ends the hold, never hangs it.
    assert argv[argv.index("--timeout") + 1] == suite_lock.HOLD_LOCK_TIMEOUT
    # The bearer and daemon URL the suite strips reach the client.
    assert hold["token"] == "board-token"
    assert hold["url"] == "http://127.0.0.1:8765"
    assert {"released": "full-suite"} not in fake_lease.log()
    mirror.release(20)
    assert {"released": "full-suite"} in fake_lease.log()  # release waited for it


def test_a_holder_that_takes_the_lease_between_check_and_hold_sends_the_run_back(fake_lease):
    # A check and a hold are two steps: a Windows `lease run full-suite` that
    # takes the lease in between queues this run's hold, so the run must not
    # start beside it (both reviews of #2127).
    fake_lease.show(FREE_BOARD, taken_by=WINDOWS_HOLDER["holder"])
    mirror = fake_lease.mirror()
    assert not fake_lease.wait_for(lambda: mirror.admitted(0.01), timeout=3)
    assert mirror.blocked_by() == ('the board shows full-suite held by W9, '
                                   'purpose "lease run full-suite: cargo build"')
    # The queued hold was sent back, out of the board's queue.
    assert fake_lease.wait_for(lambda: {"released": "full-suite"} in fake_lease.log())
    assert mirror._hold is None
    fake_lease.show(FREE_BOARD)  # the Windows run ended
    try:
        assert fake_lease.wait_for(lambda: mirror.admitted(0.01))
        assert len(fake_lease.calls("hold")) == 2
    finally:
        mirror.release(20)


def test_a_daemon_url_the_session_lacked_stays_unset_for_the_client(fake_lease, monkeypatch):
    # The suite's isolation points the daemon URL at a closed port; with no
    # URL of its own the session's client must use its own configuration.
    monkeypatch.setenv("PSEUDOLIFE_MCP_DAEMON_URL", "http://127.0.0.1:1")
    fake_lease.show(FREE_BOARD)
    mirror = suite_lock.NativeBoardMirror(
        "full-suite", fake_lease.mirror().client, purpose="p", expect=5, worktree="wt",
        environ={"PSEUDOLIFE_LEASE_LOCK_DIR": str(fake_lease.leases)}, out=io.StringIO())
    try:
        assert fake_lease.wait_for(lambda: mirror.admitted(0.01))
        assert fake_lease.calls("hold")
    finally:
        mirror.release(20)
    assert {entry["url"] for entry in fake_lease.log() if "argv" in entry} == {None}


def test_a_check_that_prints_no_report_is_a_failed_check(fake_lease):
    fake_lease.show(text="usage: pseudolife-mcp [-h] ...")
    mirror = fake_lease.mirror()
    try:
        assert not mirror.admitted(0.01)
        assert mirror.board_trouble() == "lease check printed no report"
        assert mirror.admitted(0.01)
        assert len(mirror._out.getvalue().splitlines()) == 1
    finally:
        mirror.release(20)


def test_a_hold_that_ends_at_once_costs_one_line_and_never_the_run(fake_lease):
    # A client on PATH without a working `lease hold` (the frozen wheel, an
    # old build) must not stop the run or pass silently.
    fake_lease.show(FREE_BOARD, hold_exit=2)
    mirror = fake_lease.mirror()
    assert fake_lease.wait_for(lambda: mirror.admitted(0.01))
    assert fake_lease.wait_for(lambda: mirror._hold is not None and mirror._hold.poll() is not None)
    mirror.release(20)
    assert mirror._out.getvalue().splitlines() == [
        "lease: the board hold of 'full-suite' ended early (exit 2); the local lock alone held this run"]


def test_no_board_admits_the_run_on_its_second_check(fake_lease):
    # An unavailable board spends the same retry as a failed check: a daemon
    # that answers 503 once must not admit a run beside a holder it would
    # have named (Codex review of #2127). No bearer costs one poll.
    fake_lease.show({"available": False, "reason": "no bearer token", "holder": None})
    mirror = fake_lease.mirror()
    try:
        assert not mirror.admitted(0.01)
        assert mirror.board_trouble() == "the board is unavailable: no bearer token"
        assert mirror.admitted(0.01)
        assert fake_lease.wait_for(lambda: fake_lease.calls("hold"))
    finally:
        mirror.release(20)


@pytest.mark.parametrize("lock", ["absent", "free", "held"])
def test_this_machines_own_leftover_record_stops_the_run_only_while_a_hold_runs_here(
        fake_lease, lock):
    # A killed run's record under this machine's own `lease hold` label: the
    # OS lock already rules it, so it never sends this run's hold back. The
    # same label while a `lease hold` of the lease runs here (its lock file
    # held) is a live holder (conductor review of #2127).
    (fake_lease.leases / "instance.id").write_text("0123456789ab\n", encoding="ascii")
    leftover = {"available": True, "queued": 0, "holder": {
        "label": "lease-hold@0123456789ab", "name": "", "purpose": "pytest pid 7 in wt"}}
    fake_lease.show(leftover)
    lock_file = fake_lease.leases / "lease-full-suite.lock"
    handle = None
    if lock != "absent":
        handle = open(lock_file, "a+b")  # noqa: SIM115 - closed below
        if lock == "held":
            assert suite_lock._try_lock(handle)
    mirror = fake_lease.mirror()
    try:
        if lock == "held":
            assert not mirror.admitted(0.01)
            assert "held by lease-hold@0123456789ab" in mirror.blocked_by()
        else:
            # The daemon queues this run's hold behind the leftover (each
            # hold registers as a new agent) until the leftover's TTL lapses,
            # and the hold now owns the lease lock here. The hold is kept,
            # never sent back and started again: each start and send-back
            # costs the peers an acquired and a released notice.
            began = time.monotonic()
            while time.monotonic() - began < 1.5:
                assert not mirror.admitted(0.01)
            # The hold's records come once its process has started and answered
            # the board, which a loaded runner can delay past any fixed wait
            # (#2344); a grant shown before that answer would be overwritten.
            assert fake_lease.wait_for(lambda: HOLDING in fake_lease.log()), (
                "the hold never answered the board")
            assert len(fake_lease.calls("hold")) == 1
            assert mirror._hold is not None and mirror._hold.poll() is None
            assert mirror.blocked_by() is None  # no holder: `fail` does not refuse it
            assert "earlier hold" in mirror.waiting_on()
            # The leftover lapses and the board grants the queued hold.
            fake_lease.show({"available": True, "queued": 0, "holder": {
                "label": "lease-hold@0123456789ab", "name": "",
                "purpose": "pytest pid 1 in wt"}})
            assert fake_lease.wait_for(lambda: mirror.admitted(0.01))
            assert len(fake_lease.calls("hold")) == 1
    finally:
        mirror.release(20)
        if handle is not None:
            suite_lock._unlock(handle)
            handle.close()


def test_a_hold_beaten_to_this_machines_lease_lock_waits_for_the_winner(fake_lease, monkeypatch):
    # The check saw a free lease, but another hold here owns the lease lock:
    # this run's hold waits out its --timeout and ends with 75, and once the
    # winner's record reaches the board the run waits for that holder as the
    # first check would have, instead of starting beside it (conductor review
    # of #2127). The 75 comes from the fake's own lock wait, as the real
    # client's does.
    monkeypatch.setattr(suite_lock, "HOLD_LOCK_TIMEOUT", "2s")
    (fake_lease.leases / "instance.id").write_text("0123456789ab\n", encoding="ascii")
    handle = open(fake_lease.leases / "lease-full-suite.lock", "a+b")  # noqa: SIM115
    mirror = fake_lease.mirror()
    try:
        assert suite_lock._try_lock(handle)  # the winner's lease lock
        fake_lease.show(FREE_BOARD)
        assert not mirror.admitted(0.01)  # free: this run's hold starts and waits
        # Its record comes once the hold's process starts (#2344).
        assert fake_lease.wait_for(lambda: fake_lease.calls("hold")), "the hold never started"
        assert len(fake_lease.calls("hold")) == 1
        fake_lease.show({"available": True, "queued": 0, "holder": {
            "label": "lease-hold@0123456789ab", "name": "",
            "purpose": "pytest pid 7 in other"}})
        assert fake_lease.wait_for(lambda: mirror._hold.poll() == 75)
        assert not mirror.admitted(0.01)
        assert mirror._hold is None
        assert 'held by lease-hold@0123456789ab, purpose "pytest pid 7' in (
            mirror.blocked_by())
        # The winner ends: the next check starts a new hold, which is shown.
        suite_lock._unlock(handle)
        fake_lease.show(FREE_BOARD)
        assert fake_lease.wait_for(lambda: mirror.admitted(0.01))
        assert len(fake_lease.calls("hold")) == 2
        assert mirror._hold is not None and mirror._hold.poll() is None
    finally:
        mirror.release(20)
        handle.close()


def _slot_held_by(locks: Path, slot: int, pid: int):
    """Hold suite lock slot ``slot`` of ``locks`` in this process and record
    ``pid`` as its holder, as acquire() does; the open handle is returned."""
    handle = open(locks / suite_lock._slot_file(suite_lock.LOCK_FILE, slot), "a+b")  # noqa: SIM115
    assert suite_lock._try_lock(handle)
    (locks / suite_lock._slot_file(suite_lock.HOLDER_FILE, slot)).write_text(
        json.dumps({"pid": pid, "worktree": "wt"}), encoding="utf-8")
    return handle


def test_a_board_less_holder_of_this_machines_lease_lock_is_waited_for(
        fake_lease, monkeypatch, tmp_path):
    # A process here holds the lease lock but not the board lease (`lease run
    # full-suite --no-board`, or one without a bearer): this run's hold ends
    # with 75 while the board shows no holder, and the run must wait for the
    # lock instead of starting beside it (#2136). The 75 comes from the
    # fake's own lock wait, as the real client's does.
    monkeypatch.setattr(suite_lock, "HOLD_LOCK_TIMEOUT", "2s")
    locks = tmp_path / "locks"
    locks.mkdir()
    own = _slot_held_by(locks, 0, os.getpid())  # this run's own slot is no sibling
    lease = open(fake_lease.leases / "lease-full-suite.lock", "a+b")  # noqa: SIM115
    mirror = suite_lock.NativeBoardMirror(
        "full-suite", fake_lease.mirror().client, purpose="pytest pid 1 in wt",
        expect=5, worktree="wt", directory=locks, out=io.StringIO(),
        environ={"PSEUDOLIFE_LEASE_LOCK_DIR": str(fake_lease.leases)})
    try:
        assert suite_lock._try_lock(lease)  # the board-less holder
        fake_lease.show(FREE_BOARD)
        assert not mirror.admitted(0.01)  # free board: this run's hold starts and waits
        assert fake_lease.wait_for(lambda: mirror._hold.poll() == 75)
        assert len(fake_lease.calls("hold")) == 1
        assert not mirror.admitted(0.01)
        assert mirror._hold is None
        assert mirror.blocked_by() == (
            f"a process here holds the full-suite lease lock "
            f"({fake_lease.leases / 'lease-full-suite.lock'}) but the board does not show it")
        # While the lock stays held the run keeps waiting, without a new hold.
        began = time.monotonic()
        while time.monotonic() - began < 1.0:
            assert not mirror.admitted(0.01)
        assert len(fake_lease.calls("hold")) == 1
        # The holder ends: the next check starts a new hold, which is shown.
        suite_lock._unlock(lease)
        assert fake_lease.wait_for(lambda: mirror.admitted(0.01))
        assert len(fake_lease.calls("hold")) == 2
        assert mirror._hold is not None and mirror._hold.poll() is None
        assert mirror.blocked_by() is None
        assert mirror.admitted_by() == "the board"
    finally:
        mirror.release(20)
        lease.close()
        own.close()


def test_fail_mode_refuses_a_board_less_holder_of_this_machines_lease_lock(
        fake_lease, monkeypatch, tmp_path):
    monkeypatch.setattr(suite_lock, "HOLD_LOCK_TIMEOUT", "1s")
    fake_lease.show(FREE_BOARD)
    lease = open(fake_lease.leases / "lease-full-suite.lock", "a+b")  # noqa: SIM115
    mirror = fake_lease.mirror()
    try:
        assert suite_lock._try_lock(lease)
        with pytest.raises(suite_lock.SuiteLockBusy,
                           match="holds the full-suite lease lock .* does not show it"):
            suite_lock._await_board(mirror, "fail", poll=0.01, notice_every=60.0,
                                    out=io.StringIO(), check=None)
        assert len(fake_lease.calls("hold")) == 1
    finally:
        mirror.release(20)
        suite_lock._unlock(lease)
        lease.close()


@pytest.mark.parametrize("case", ["free lease lock", "held sibling slot", "full run queued"])
def test_a_free_lease_lock_or_a_neighbours_hold_still_admits_the_run(
        fake_lease, monkeypatch, tmp_path, case):
    # The near misses of the wait above. A free lease lock admits at once,
    # on one hold. A board-less holder that cannot be told from a
    # neighbour's hold admits the run on its own slot, as before: with
    # PSEUDOLIFE_SUITE_SLOTS=2 a held sibling slot's hold; and the enclosing
    # `lease run full-suite --no-board` of a full run queued for this run's
    # slot, which would otherwise wait for this run while this run waits for
    # its lease lock (Codex review).
    monkeypatch.setattr(suite_lock, "HOLD_LOCK_TIMEOUT", "1s")
    locks = tmp_path / "locks"
    locks.mkdir()
    handles = []
    other = None
    mirror = None
    try:
        handles.append(_slot_held_by(locks, 1, os.getpid()))  # this run's slot
        lease = open(fake_lease.leases / "lease-full-suite.lock", "a+b")  # noqa: SIM115
        handles.append(lease)
        if case != "free lease lock":
            other = subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.read()"],
                                     stdin=subprocess.PIPE)
            if case == "held sibling slot":
                handles.append(_slot_held_by(locks, 0, other.pid))
            else:
                queue = locks / suite_lock.QUEUE_DIR
                queue.mkdir()
                ticket = open(queue / f"{time.time_ns():020d}-{other.pid}"  # noqa: SIM115
                              f"{suite_lock.TICKET_SUFFIX}", "xb")
                handles.append(ticket)
                assert suite_lock._try_lock(ticket)  # a live waiter
            assert suite_lock._try_lock(lease)  # held, and not on the board
        fake_lease.show(FREE_BOARD)
        mirror = suite_lock.NativeBoardMirror(
            "full-suite", fake_lease.mirror().client, purpose="pytest pid 1 in wt",
            expect=5, worktree="wt", directory=locks, out=io.StringIO(),
            environ={"PSEUDOLIFE_LEASE_LOCK_DIR": str(fake_lease.leases)})
        assert fake_lease.wait_for(lambda: mirror.admitted(0.01))
        assert len(fake_lease.calls("hold")) == 1
        assert mirror.blocked_by() is None
        if case == "free lease lock":
            assert mirror._hold.poll() is None  # the hold took the lock and the lease
            assert mirror.admitted_by() == "the board"
        else:
            assert mirror._hold.poll() == 75
            assert mirror.admitted_by() == "the local lock alone"
    finally:
        if mirror is not None:
            mirror.release(20)
        for handle in handles:
            handle.close()
        if other is not None:
            other.stdin.close()
            other.wait()


def test_a_lease_lock_freed_just_after_the_hold_gave_up_starts_a_new_hold(
        fake_lease, tmp_path):
    # The hold gave up with 75, but the lease lock is free by the time the
    # mirror looks: the run starts a new hold rather than running with no
    # board lease (Opus review).
    locks = tmp_path / "locks"
    locks.mkdir()
    own = _slot_held_by(locks, 0, os.getpid())
    (fake_lease.leases / "lease-full-suite.lock").touch()  # there, and free
    fake_lease.show(FREE_BOARD, hold_exit=75)
    mirror = suite_lock.NativeBoardMirror(
        "full-suite", fake_lease.mirror().client, purpose="pytest pid 1 in wt",
        expect=5, worktree="wt", directory=locks, out=io.StringIO(),
        environ={"PSEUDOLIFE_LEASE_LOCK_DIR": str(fake_lease.leases)})

    def started_again() -> bool:
        assert not mirror.admitted(0.01)  # never admitted on the hold that gave up
        return len(fake_lease.calls("hold")) >= 2

    try:
        assert fake_lease.wait_for(started_again)
        assert mirror.blocked_by() is None
        fake_lease.show(FREE_BOARD)  # the next hold takes the lock and the lease
        assert fake_lease.wait_for(lambda: mirror.admitted(0.01))
        assert mirror._hold is not None and mirror._hold.poll() is None
        assert mirror.admitted_by() == "the board"
    finally:
        mirror.release(20)
        own.close()


UNREACHABLE_BOARD = {"available": False, "holder": None, "reason": (
    "the daemon at http://127.0.0.1:8765 is unreachable (connection failed)")}


def test_an_unanswered_board_says_the_local_lock_admitted_the_run(fake_lease, tmp_path):
    # The board never answers: the local lock admits the run on the second
    # failed check, and the closing line must say so, never that the board
    # admitted it (#2130).
    fake_lease.show(UNREACHABLE_BOARD)
    locks = tmp_path / "locks"
    locks.mkdir()
    out = io.StringIO()
    held = suite_lock.acquire(locks, "wait", worktree="w", poll=0.01, out=out,
                              mirror=fake_lease.mirror())
    try:
        assert suite_lock._probe_lock(locks / suite_lock.LOCK_FILE) is True
        text = out.getvalue()
        assert "the board admitted the run" not in text
        assert "full-suite lock: the local lock alone admitted the run after waiting" in text
    finally:
        suite_lock.release(held, record=False)


def test_a_board_that_answers_after_a_failure_still_says_it_admitted_the_run(
        fake_lease, tmp_path):
    # The near miss: one unavailable answer, then the board shows this run's
    # own hold. The board did admit this run, and the line says so.
    fake_lease.show(UNREACHABLE_BOARD, then={"board": FREE_BOARD})
    locks = tmp_path / "locks"
    locks.mkdir()
    out = io.StringIO()
    held = suite_lock.acquire(locks, "wait", worktree="w", poll=0.01, out=out,
                              mirror=fake_lease.mirror())
    try:
        assert len(fake_lease.calls("hold")) == 1
        text = out.getvalue()
        assert "full-suite lock: the board admitted the run after waiting" in text
        assert "local lock alone admitted" not in text
    finally:
        suite_lock.release(held, record=False)


@pytest.mark.parametrize("lock", ["free", "held"])
def test_fail_mode_refuses_a_live_hold_here_but_not_this_machines_leftover_record(
        fake_lease, lock):
    # PSEUDOLIFE_SUITE_LOCK=fail refuses a live holder only. A record under
    # this machine's own label while no `lease hold` of the lease runs here is
    # an earlier hold's leftover, which does not stop the run: its hold waits
    # for the grant and the run starts once the board shows it. The same
    # record with the lease lock held here is a live hold, refused (conductor
    # review of #2127).
    (fake_lease.leases / "instance.id").write_text("0123456789ab\n", encoding="ascii")
    fake_lease.show({"available": True, "queued": 0, "holder": {
        "label": "lease-hold@0123456789ab", "name": "", "purpose": "pytest pid 7 in wt"}})
    handle = open(fake_lease.leases / "lease-full-suite.lock", "a+b")  # noqa: SIM115
    mirror = fake_lease.mirror()
    out = io.StringIO()

    def grant_once_the_hold_answered():
        # The board grants the queued hold once it has answered the board: a
        # grant shown earlier would be overwritten by that answer, and a hold
        # a loaded runner starts late answers late (#2344).
        if fake_lease.wait_for(lambda: HOLDING in fake_lease.log()):
            fake_lease.show({"available": True, "queued": 0, "holder": {
                "label": "lease-hold@0123456789ab", "name": "",
                "purpose": "pytest pid 1 in wt"}})

    grant = threading.Thread(target=grant_once_the_hold_answered, daemon=True)
    try:
        if lock == "held":
            assert suite_lock._try_lock(handle)
            with pytest.raises(suite_lock.SuiteLockBusy,
                               match="held by lease-hold@0123456789ab"):
                suite_lock._await_board(mirror, "fail", poll=0.01, notice_every=60.0,
                                        out=out, check=None)
            assert fake_lease.calls("hold") == []
        else:
            grant.start()
            suite_lock._await_board(mirror, "fail", poll=0.01, notice_every=60.0,
                                    out=out, check=None)
            assert mirror.admitted(0.01)
            assert mirror.admitted_by() == "the board"  # the grant, not the answer window
            assert len(fake_lease.calls("hold")) == 1
            assert mirror._hold is not None and mirror._hold.poll() is None
    finally:
        if grant.ident is not None:  # started
            grant.join()
        mirror.release(20)
        if lock == "held":
            suite_lock._unlock(handle)
        handle.close()


def test_the_answer_window_outlasts_the_holds_lock_timeout():
    # _confirm tells a live hold under this machine's own label from a
    # leftover record only because this run's hold ends with 75 once its lock
    # timeout passes, well before the answer window admits the run on the
    # local lock (conductor review of #2127).
    assert float(suite_lock.HOLD_LOCK_TIMEOUT.rstrip("s")) * 2 <= suite_lock.ANSWER_WINDOW


def test_the_shared_fallback_label_is_never_taken_for_this_machines_leftover(fake_lease):
    # With no readable instance id every such host registers as plain
    # `lease-hold`, so that label names nobody in particular: a holder under
    # it is waited for (Opus review of #2127).
    fake_lease.show({"available": True, "queued": 0, "holder": {
        "label": "lease-hold", "name": "", "purpose": "pytest pid 7 in other"}})
    mirror = fake_lease.mirror()
    assert not mirror.admitted(0.01)
    assert mirror.blocked_by() == ('the board shows full-suite held by lease-hold, '
                                   'purpose "pytest pid 7 in other"')
    assert fake_lease.calls("hold") == []


def test_a_sibling_slots_hold_admits_the_run_on_the_local_lock(fake_lease, tmp_path):
    # PSEUDOLIFE_SUITE_SLOTS=2: the sibling's hold owns the board lease and
    # the native lease lock, so this run's hold ends with 75 and the run
    # goes on under its own slot; the sibling is told apart by the pid its
    # held slot records, never by its label alone.
    (fake_lease.leases / "instance.id").write_text("0123456789ab\n", encoding="ascii")
    locks = tmp_path / "locks"
    locks.mkdir()
    sibling = subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.read()"],
                               stdin=subprocess.PIPE)
    slot = open(locks / "full-suite.lock", "a+b")  # noqa: SIM115 - closed below
    # The sibling's own `lease hold` owns the native lease lock.
    lease = open(fake_lease.leases / "lease-full-suite.lock", "a+b")  # noqa: SIM115
    try:
        assert suite_lock._try_lock(slot)
        assert suite_lock._try_lock(lease)
        (locks / "full-suite.holder.json").write_text(
            json.dumps({"pid": sibling.pid, "worktree": "wt2"}), encoding="utf-8")
        holder = {"label": "lease-hold@0123456789ab", "name": "",
                  "purpose": f"pytest pid {sibling.pid} in wt2"}
        fake_lease.show({"available": True, "queued": 0, "holder": holder}, hold_exit=75)
        mirror = suite_lock.NativeBoardMirror(
            "full-suite", fake_lease.mirror().client, purpose="pytest pid 1 in wt",
            expect=5, worktree="wt", directory=locks, out=io.StringIO(),
            environ={"PSEUDOLIFE_LEASE_LOCK_DIR": str(fake_lease.leases)})
        assert fake_lease.wait_for(lambda: mirror.admitted(0.01))
        assert fake_lease.wait_for(lambda: mirror._hold.poll() is not None)
        mirror.release(20)
        assert "ended early (exit 75) (another process here held its lease lock" in (
            mirror._out.getvalue())
        # The same holder with no held slot recording its pid, its lease
        # lock still held, is waited for.
        suite_lock._unlock(slot)
        other = suite_lock.NativeBoardMirror(
            "full-suite", fake_lease.mirror().client, purpose="pytest pid 1 in wt",
            expect=5, worktree="wt", directory=locks, out=io.StringIO(),
            environ={"PSEUDOLIFE_LEASE_LOCK_DIR": str(fake_lease.leases)})
        assert not other.admitted(0.01)
        assert other.blocked_by().startswith("the board shows full-suite held by lease-hold@")
    finally:
        suite_lock._unlock(lease)
        lease.close()
        slot.close()
        sibling.stdin.close()
        sibling.wait()


def test_a_board_check_that_keeps_failing_never_stops_the_run(fake_lease):
    fake_lease.show(exit=70)
    mirror = fake_lease.mirror()
    try:
        assert not mirror.admitted(0.01)
        assert mirror.board_trouble() == "lease check exited 70"
        assert mirror.failed_attempts() == 1
        assert mirror.admitted(0.01)  # the second failure admits the run
        assert "the local lock alone admits this run" in mirror._out.getvalue()
    finally:
        mirror.release(20)


def test_the_real_client_holds_releases_and_gives_up_on_a_held_lock(tmp_path):
    # The fake client above stands in for the real one; this runs the built
    # native client itself, with no bearer and a closed daemon address, so
    # the board is unavailable and the hold keeps the local lease lock alone.
    binary = native_client_stub.real_binary()
    if binary is None and os.environ.get("PSEUDOLIFE_RUST_BINARY"):
        # rust.yml's stress loop hands the same CLI as its stdio candidate
        binary = Path(os.environ["PSEUDOLIFE_RUST_BINARY"]).resolve()
    if binary is None or not binary.is_file():
        pytest.skip("needs PSEUDOLIFE_NATIVE_TEST_BINARY or PSEUDOLIFE_RUST_BINARY "
                    "(a built pseudolife-stdio)")
    leases = tmp_path / "leases"
    leases.mkdir()
    environ = {"PSEUDOLIFE_LEASE_LOCK_DIR": str(leases),
               "PSEUDOLIFE_MCP_DAEMON_URL": "http://127.0.0.1:1",
               "HOME": str(tmp_path), "USERPROFILE": str(tmp_path),
               "APPDATA": str(tmp_path), "LOCALAPPDATA": str(tmp_path),
               "XDG_CONFIG_HOME": str(tmp_path)}

    def mirror():
        return suite_lock.NativeBoardMirror(
            "full-suite", [str(binary)], purpose="pytest pid 1 in wt", expect=5,
            worktree="wt", environ=environ, out=io.StringIO())

    held = mirror()
    deadline = time.monotonic() + 60
    while not held.admitted(0.05):
        assert time.monotonic() < deadline
    lock_file = suite_lock.lease_lock_file("full-suite", environ)
    end = time.monotonic() + 30
    while suite_lock._probe_lock(lock_file) is not True:  # the hold took it
        assert time.monotonic() < end and held._hold.poll() is None
        time.sleep(0.05)
    began = time.monotonic()
    held.release(20)
    assert time.monotonic() - began < 20
    assert suite_lock._probe_lock(lock_file) is False
    # A lease lock another process holds: the hold gives up with 75.
    handle = open(lock_file, "r+b")  # noqa: SIM115 - closed below
    try:
        assert suite_lock._try_lock(handle)
        blocked = mirror()
        while not blocked.admitted(0.05):
            assert time.monotonic() < deadline + 60
        blocked._hold.wait(timeout=30)
        blocked.release(20)
        assert "ended early (exit 75)" in blocked._out.getvalue()
    finally:
        suite_lock._unlock(handle)
        handle.close()


def test_fail_mode_refuses_a_live_board_holder_and_frees_the_lock(fake_lease, tmp_path):
    fake_lease.show(WINDOWS_HOLDER)
    locks = tmp_path / "locks"
    locks.mkdir()
    with pytest.raises(suite_lock.SuiteLockBusy, match="held by W9"):
        suite_lock.acquire(locks, "fail", worktree="w", poll=0.01, out=io.StringIO(),
                           mirror=fake_lease.mirror())
    assert fake_lease.calls("hold") == []
    held = suite_lock.acquire(locks, "fail", worktree="w", poll=0.01, out=io.StringIO())
    suite_lock.release(held, record=False)


def test_a_run_holds_the_lock_then_the_board_lease_then_frees_both(fake_lease, tmp_path):
    fake_lease.show(FREE_BOARD)
    locks = tmp_path / "locks"
    locks.mkdir()
    held = suite_lock.acquire(locks, "wait", worktree="w", poll=0.01, out=io.StringIO(),
                              mirror=fake_lease.mirror())
    assert fake_lease.wait_for(lambda: fake_lease.calls("hold"))
    suite_lock.release(held, record=False)
    assert {"released": "full-suite"} in fake_lease.log()


def test_an_enclosing_lease_run_is_neither_waited_for_nor_mirrored(fake_lease):
    fake_lease.show(WINDOWS_HOLDER)  # that holder is the enclosing run
    mirror = fake_lease.mirror(PSEUDOLIFE_LEASES_HELD="full-suite",
                               WSLENV="PSEUDOLIFE_LEASES_HELD/u")
    assert mirror.admitted(0.01)
    mirror.release(20)
    assert fake_lease.log() == []  # no check, no hold


@pytest.mark.parametrize("case", list(ENCLOSING_CASES))
def test_whether_a_run_counts_as_enclosed_by_lease_run_of_its_lease(tmp_path, case):
    names, pid, lock, wslenv, expected = ENCLOSING_CASES[case]
    leases = tmp_path / "leases"
    leases.mkdir()
    environ = {"PSEUDOLIFE_LEASES_HELD": names, "PSEUDOLIFE_LEASE_LOCK_DIR": str(leases)}
    if wslenv:
        environ["WSLENV"] = wslenv
    if pid is not None:
        environ["PSEUDOLIFE_LEASES_HELD_PIDS"] = json.dumps(
            {"full-suite": 4242 if pid == "ancestor" else 5353})
    lock_file = suite_lock.lease_lock_file("full-suite", environ)
    handle = None
    if lock == "held":
        handle = open(lock_file, "a+b")  # noqa: SIM115 - closed below
        assert suite_lock._try_lock(handle)
    elif lock == "free":
        lock_file.touch()
    try:
        assert suite_lock.enclosed("full-suite", environ,
                                   ancestors=lambda: {1, 4242}) is expected
    finally:
        if handle is not None:
            suite_lock._unlock(handle)
            handle.close()


def test_the_lease_lock_file_is_the_native_clients(tmp_path):
    # rust/shim/src/cli/lease/lock.rs file_name: unsafe characters become
    # "_" and the name's SHA-256 prefix is appended.
    environ = {"PSEUDOLIFE_LEASE_LOCK_DIR": str(tmp_path)}
    assert suite_lock.lease_lock_file("full-suite", environ) == tmp_path / "lease-full-suite.lock"
    assert (suite_lock.lease_lock_file("full-suite@box-1", environ)
            == tmp_path / "lease-full-suite_box-1-47c7a28f.lock")


def test_no_native_client_means_no_mirror_and_one_line(tmp_path, capsys):
    environ = {suite_lock.CLIENT_ENV: str(tmp_path / "missing-client")}
    assert suite_lock.board_mirror(tmp_path, tmp_path, {}, environ=environ) is None
    assert "no board mirror (no native client" in capsys.readouterr().err
    client = tmp_path / "pseudolife-mcp"
    client.write_text("", encoding="utf-8")
    mirror = suite_lock.board_mirror(tmp_path, tmp_path / "wt", {"PSEUDOLIFE_MCP_TOKEN": "t"},
                                     name="full-suite@box-1",
                                     environ={suite_lock.CLIENT_ENV: str(client)})
    assert mirror.client == [str(client)] and mirror.name == "full-suite@box-1"
    assert mirror.purpose == f"pytest pid {os.getpid()} in wt"
    assert mirror.expect == suite_lock.DEFAULT_EXPECT_SECONDS
