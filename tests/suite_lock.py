"""One full test suite at a time per machine unless configured for more, and
CPU-only by default.

Measured 2026-09-23 on the maintainer's Windows host: one full CPU suite
commits ~20 GB (the pytest process ~14.9 GB, its spawned test daemons
~4.5 GB) against a ~120-124 GB commit limit that the desktop, WSL and ~75
MCP shims already hold ~100 GB of. Two concurrent suites crossed the limit —
spawned daemons died with "The paging file is too small for this operation
to complete. (os error 1455)", surfacing as MCPError/ConnectError in
test_daemon_http, while the same head passed alone — and three left 7.7 GB
free. Earlier that day a targeted GPU run beside two suites took 143 CUDA
OOMs, because every pytest loads the embedder on CUDA when it can see one.
A board rule (announce SUITE-START/SUITE-END) held for briefed sessions,
but two unbriefed sessions each started a full suite: only the test harness
reaches every session, whatever agent runs it.

So ``tests/conftest.py`` hides CUDA before anything imports torch, and a
full run takes an OS-level exclusive lock shared by every worktree on the
machine — released by the OS when its holder exits or dies, so there is no
pid file to go stale.

Waiters are served first come, first served. On 2026-09-25, with eight full
suites queued, one waited from 13:48 to past 14:57 while later arrivals took
the lock ahead of it: each waiter polled a non-blocking lock, so whoever
polled first after a release won. Now each waiter drops a ticket in
``full-suite.queue/`` beside the lock, named for its arrival time and pid,
and holds an OS lock on that ticket while it waits; only a waiter with no
live ticket ahead of it may try the lock. A waiter that dies loses its
ticket's lock with everything else: later waiters pass the ticket over at
once, and delete it once it is past a grace window. Liveness is that lock,
not the pid: Windows reuses pids quickly, and ``os.kill(pid, 0)`` there
sends CTRL_C_EVENT (which is 0) rather than probing. A waiter stopped while
first in line (a debugger, SIGSTOP, a Windows console mid-selection) keeps
its place, and holds up the queue even while the lock is free; the waiting
notice names its pid. A run from code older than the queue takes no ticket
and races for the lock as before; it still excludes and is excluded, since
the lock file is unchanged.

A queued run must not outlive a change to the code it already holds. By the
time it waits, it has imported conftest.py and what that imports at load:
this module and the test helpers (until 2 December 2026 also some package
code, through the suite's fake embedder). pytest imports everything else
at collection, after the lock. On 2026-09-25 a run queued from 14:59 to
17:46, its session merged master at ~15:50 (new CoordinationConfig
defaults), and the run tested the old defaults against the new test files:
9 failures, each passing alone. So a full run fingerprints what it has
already read from the tree before it queues: the modules it imported, the
ini file pytest read, and files conftest names (ops/.env, read for the
bench URL). It compares them on every poll, the last time just before it
takes the lock, and on a change it leaves the queue with a usage error
asking for a rerun: within seconds of the change, not when its turn comes,
and without ever holding the lock. Reloading instead is unsound: other
modules keep references to the old objects. Modules not yet imported are
read at collection, after the lock. What goes unseen: a change in the
first second of startup, between a module's import and the fingerprint
(0.7 s measured, most of it the mcp import and plugin setup). xdist workers
start after the controller holds the lock (in pytest_sessionstart) and
import from disk then, so the controller's check covers them; an xdist run
refuses all the same, since its controller's hooks would still run the old
code. Taking the lock before those imports cannot close the gap on its
own: pytest sets ``config.args``, which decide whether a run is full, only
after importing conftest.py, and this module must be imported to take the
lock at all.

The board mirrors the lock. On the night of 2026-09-27 two full suites and
three GPU cells ran while the agent board's lease list stayed empty, and the
SUITE-START/SUITE-END notes the rule asked for were status overwrites that no
peer was sent. A full run now puts a board lease named ``full-suite`` behind
its OS lock (:class:`NativeBoardMirror`): once it holds the lock, the native
client's ``pseudolife-mcp lease hold`` holds the lease for it, renewed in the
background, with the run's pid and worktree as its purpose and the expected
end from the median of the last EXPECT_SAMPLE recorded run times (or
DEFAULT_EXPECT_SECONDS); the peers whose status says ``suite=running``,
``suite=queued`` or ``gpu=``, or who are parked until the lease clears, are
sent one notice on acquire and one on release. The OS lock stays the truth
among runs that share it, but not every holder of the lease does: on the
night of 2026-11-03 a Windows-side ``lease run full-suite`` (a native build)
and a WSL full suite ran at once twice, because a WSL run cannot see a
Windows lock. So once a run holds the OS lock it also waits, checking the
board, for a live board holder of its lease (``fail`` exits instead), naming
the holder and its purpose, and starts only once the board shows its own
hold. The board decides when a hold has lapsed. A record under this lock
directory's own mirror label while no ``lease hold`` of the lease runs here
(an earlier hold whose record has not lapsed) does not stop it: the board
queues the run's hold behind it, and the run starts once the board shows its
hold or after ANSWER_WINDOW seconds on the local lock. Nor does the enclosing
``lease run`` of the same lease (PSEUDOLIFE_LEASES_HELD). A board that is
unreachable or refuses, or a run without a bearer, gets one retry: the run
starts on the local lock after one more check (one poll, about 2 s in
``wait``) and three or four lines on stderr, and is never stopped. Without
the native client (PSEUDOLIFE_SUITE_LEASE_CLIENT, else ``pseudolife-mcp`` on
PATH) the lock alone rules; ``PSEUDOLIFE_SUITE_LOCK=off`` (CI) takes
neither. A run that queues for the OS lock is not shown on the board while
it queues: the lease follows the lock.
conftest snapshots the bearer and daemon URL at import
(``board_environment``), before tests/client_environment.py strips them.

Configuration:

``PSEUDOLIFE_SUITE_LOCK``
    ``wait`` (default) queues behind the holder and any earlier waiters,
    naming them about once a minute; ``fail`` exits with a usage error
    instead of queueing, even when the lock is free but an earlier waiter
    has not taken it yet; ``off`` skips the
    lock. Unset on GitHub Actions it means ``off``: each hosted job has a
    VM of its own, so there is nothing to contend with, and a lock fault
    there would only turn into a silent hang until the job timeout.
    This file's tests still run both lock backends in CI.
``PSEUDOLIFE_SUITE_SLOTS``, else a ``full-suite.slots`` file in the lock directory
    How many full runs may hold the lock at once; 1 when neither is set.
    Measured 2026-09-25 on the maintainer's Windows host: two slots ran each
    suite in ~50 min instead of ~17, with load-timeout failures, so it stays
    on 1. Slot 0 keeps the historical file
    names, so runs from older code share it and never see a second slot;
    waiters take free slots in arrival order, and notices name every holder.
    Queued runs re-read the count at every poll, so a change reaches the
    backlog at once; lowering it never stops a run that already holds a
    higher slot. A whole number from 1 to 8; the file may carry a BOM.
``PSEUDOLIFE_SUITE_WINDOWS``, else a ``full-suite.windows`` file in the lock directory
    ``allow`` (default) or ``refuse``: whether a full run may start on
    native Windows. Measured 2026-10-02 on the maintainer's Windows host: a
    full suite's hook-script tests start Git Bash processes in bursts of
    10-32 a second, and mouse input stalled 82-347 ms in exactly those
    seconds (none once starts fell to 0-2 a second) while CPU, memory, disk
    and the compositor stayed normal. That host refuses and runs full suites
    in WSL (``ops/wsl-suite.ps1``), where process creation never touches the
    Windows console subsystem; CI's Windows job covers Windows behaviour. A
    WSL run cannot see a Windows run's lock (checked the same day: neither
    ``flock`` nor ``lockf`` over ``/mnt/c`` blocks on an ``msvcrt.locking``
    lock), so a host that moves to WSL refuses Windows full runs outright.
``PSEUDOLIFE_SUITE_LEASE``, else a ``full-suite.lease`` file in the lock directory
    The board lease this machine's runs mirror as: ``full-suite`` (default)
    or ``full-suite@<host>``. Every machine shares one board, so a second
    machine running suites (the maintainer's homelab box, 2026-10-02) names
    its own lease; otherwise its runs read as the first machine's on the
    board, and that machine's gates (``lease check full-suite``) would hold
    off for a suite that does not load it.
``PSEUDOLIFE_SUITE_LEASE_CLIENT``
    The native client the board mirror runs (``lease check`` and ``lease
    hold``); ``pseudolife-mcp`` on PATH when unset. ``ops/wsl-suite.sh``
    names the client it built, so a WSL run mirrors without an install.
``PSEUDOLIFE_SUITE_LOCK_DIR``
    Overrides ``~/.pseudolife-mcp/locks`` (the tests use a temp dir).
``PSEUDOLIFE_TEST_CUDA=1``
    Leaves ``CUDA_VISIBLE_DEVICES`` as the environment has it.

Only the standard library at import time (pytest is imported lazily, where
a session already has it): conftest imports this before torch.
"""

from __future__ import annotations

import errno
import hashlib
import json
import math
import os
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass
from datetime import datetime
from fnmatch import fnmatch
from pathlib import Path
from typing import IO, Callable

if os.name == "nt":
    import msvcrt
else:
    import fcntl

LOCK_ENV = "PSEUDOLIFE_SUITE_LOCK"
LOCK_DIR_ENV = "PSEUDOLIFE_SUITE_LOCK_DIR"
SLOTS_ENV = "PSEUDOLIFE_SUITE_SLOTS"
LEASE_ENV = "PSEUDOLIFE_SUITE_LEASE"
WINDOWS_ENV = "PSEUDOLIFE_SUITE_WINDOWS"
WINDOWS_POLICIES = ("allow", "refuse")
CUDA_OPT_IN_ENV = "PSEUDOLIFE_TEST_CUDA"
MODES = ("wait", "fail", "off")
LOCK_FILE = "full-suite.lock"
HOLDER_FILE = "full-suite.holder.json"
SLOTS_FILE = "full-suite.slots"
WINDOWS_FILE = "full-suite.windows"
LEASE_FILE = "full-suite.lease"
MAX_SLOTS = 8  # a sanity bound: each slot is a ~20 GB full suite
QUEUE_DIR = "full-suite.queue"
TICKET_SUFFIX = ".ticket"
# How long each full run held the lock, one JSON line per run, newest last;
# the board's expected end is the median of the last EXPECT_SAMPLE. Passing
# suites measured 16:40 to 17:26 on the maintainer's host (2026-09-24/25);
# the default leaves room for a loaded one until five runs are on record.
DURATIONS_FILE = "full-suite.durations.jsonl"
DURATIONS_KEEP = 50
EXPECT_SAMPLE = 5
DEFAULT_EXPECT_SECONDS = 25 * 60
# What the board mirror reads from the environment conftest imports in:
# the bearer, its file form, the daemon URL and the project for the notices,
# and an enclosing `lease run`'s marker, pids and lock directory, with
# WSLENV (a run inside `lease run full-suite` must not wait for its own
# parent's board lease).
BOARD_ENVIRONMENT = ("PSEUDOLIFE_MCP_TOKEN", "PSEUDOLIFE_MCP_TOKEN_FILE",
                     "PSEUDOLIFE_MCP_DAEMON_URL", "PSEUDOLIFE_AGENT_PROJECT",
                     "PSEUDOLIFE_LEASES_HELD", "PSEUDOLIFE_LEASES_HELD_PIDS",
                     "PSEUDOLIFE_LEASE_LOCK_DIR", "WSLENV")
SUITE_LEASE = "full-suite"
# How long a run that leaves the queue without the lock (refused, stale
# tree, Ctrl-C) waits for the board to drop its place.
ABORT_BUDGET = 5.0

# A waiter creates its ticket, then locks it, so for a moment a new ticket
# looks abandoned. A free ticket younger than this is passed over but not
# deleted: deleted then, its owner would lock an unlinked file on POSIX and
# drop out of the queue. Older, its owner is gone, and the next waiter to
# look deletes it. Two adjacent syscalls take microseconds; 30 s only
# delays the tidying up.
TICKET_GRACE_NS = 30 * 10**9

# pytest options under which a session runs no test. (--help needs no entry:
# pytest stops parsing before it sets config.args, so no path covers tests/.)
LISTING_OPTIONS = (
    "collectonly", "markers", "showfixtures", "show_fixtures_per_test",
)

# What a non-blocking lock attempt raises while another process holds it:
# EACCES from msvcrt.locking, EWOULDBLOCK/EAGAIN from flock.
_BUSY_ERRNOS = frozenset({errno.EACCES, errno.EAGAIN, errno.EWOULDBLOCK})


def _only_excludes(expression: str) -> bool:
    """Whether a -k/-m expression still selects an item that matches none
    of its names (``not slow``, ``slow or not graph``) — nearly the whole
    suite. Evaluated with pytest's own -k/-m grammar; an expression pytest
    cannot parse is rejected before any test runs, so it narrows."""
    try:
        from _pytest.mark.expression import Expression

        return bool(Expression.compile(expression).evaluate(
            lambda name, **kwargs: False))
    except Exception:  # noqa: BLE001 — any parse error, or a moved private API
        return False


class SuiteLockBusy(RuntimeError):
    """The lock is held and the mode is ``fail``."""


@dataclass
class HeldLock:
    file: IO[bytes]
    directory: Path
    slot: int = 0
    worktree: str = ""
    taken_at: float = 0.0  # time.monotonic() at acquisition
    mirror: object | None = None  # the board's view of this lock, if any
    # Wall-clock ISO stamps for the durations record: when this run joined
    # the queue and when it took the lock (their difference is the queue wait).
    queued_at: str = ""
    started_at: str = ""


def _slot_file(name: str, slot: int) -> str:
    """Slot 0 keeps the historical names (``full-suite.lock``,
    ``full-suite.holder.json``), so runs from older code share it; slot k
    is ``full-suite.k.lock`` and ``full-suite.k.holder.json``."""
    if slot == 0:
        return name
    stem, _, rest = name.partition(".")
    return f"{stem}.{slot}.{rest}"


def hide_cuda(environ) -> bool:
    """Hide every GPU unless the run opted in; True when hidden.

    ``-1``, never the empty string: measured 2026-09-23 on the Windows host
    (torch 2.10+cu126), an empty value set from bash, PowerShell or Python
    left ``torch.cuda.is_available()`` True — the driver reads it as unset —
    while ``device_count()``, which only parses the string, reported 0.
    """
    if environ.get(CUDA_OPT_IN_ENV) == "1":
        return False
    environ["CUDA_VISIBLE_DEVICES"] = "-1"
    return True


def lock_mode(environ) -> str:
    raw = environ.get(LOCK_ENV)
    if raw is None:
        # GITHUB_ACTIONS, not the generic CI flag: agent harnesses export
        # CI=true too, and those sessions are what the lock exists for.
        return "off" if environ.get("GITHUB_ACTIONS") == "true" else "wait"
    mode = raw.strip().lower()
    if mode not in MODES:
        raise ValueError(f"{LOCK_ENV}={raw!r}: expected one of {', '.join(MODES)}")
    return mode


def lock_dir(environ) -> Path:
    override = environ.get(LOCK_DIR_ENV)
    if override:
        return Path(override)
    return Path.home() / ".pseudolife-mcp" / "locks"


def slot_count(environ, directory: Path) -> int:
    """How many full runs may hold the lock at once: ``PSEUDOLIFE_SUITE_SLOTS``,
    else the ``full-suite.slots`` file in the lock directory, else 1."""
    raw, source = environ.get(SLOTS_ENV), SLOTS_ENV
    if raw is None:
        path = directory / SLOTS_FILE
        try:
            # utf-8-sig: Windows PowerShell 5.1's Set-Content -Encoding UTF8
            # writes a byte-order mark.
            raw, source = path.read_text(encoding="utf-8-sig"), str(path)
        except FileNotFoundError:
            return 1
        except UnicodeDecodeError:
            raise ValueError(f"{path}: not UTF-8 text (PowerShell 5.1's `>` "
                             f"writes UTF-16; use Set-Content -Encoding ascii)") from None
    text = raw.strip()
    if not (text.isascii() and text.isdigit() and 1 <= int(text) <= MAX_SLOTS):
        raise ValueError(f"{source}={text!r}: expected a whole number from 1 "
                         f"to {MAX_SLOTS}")
    return int(text)


def lease_name(environ, directory: Path) -> str:
    """The board lease this machine's full runs mirror as:
    ``PSEUDOLIFE_SUITE_LEASE``, else the ``full-suite.lease`` file in the
    lock directory, else ``full-suite``. ``full-suite@<host>`` with a host of
    1-40 letters, digits, ``.``, ``_`` or ``-``."""
    raw, source = environ.get(LEASE_ENV), LEASE_ENV
    if raw is None:
        path = directory / LEASE_FILE
        try:
            raw, source = path.read_text(encoding="utf-8-sig"), str(path)
        except FileNotFoundError:
            return SUITE_LEASE
        except UnicodeDecodeError:
            raise ValueError(f"{path}: not UTF-8 text (PowerShell 5.1's `>` "
                             f"writes UTF-16; use Set-Content -Encoding ascii)") from None
    name = raw.strip()
    host = name[len(SUITE_LEASE) + 1:] if name.startswith(SUITE_LEASE + "@") else None
    if name != SUITE_LEASE and not (
            host and len(host) <= 40 and host.isascii()
            and all(c.isalnum() or c in "._-" for c in host)):
        raise ValueError(f"{source}={name!r}: expected {SUITE_LEASE} or "
                         f"{SUITE_LEASE}@<host> (1-40 letters, digits, '.', '_', '-')")
    return name


def windows_policy(environ, directory: Path) -> str:
    """Whether a full run may start on native Windows: ``allow`` or
    ``refuse``, from ``PSEUDOLIFE_SUITE_WINDOWS``, else the
    ``full-suite.windows`` file in the lock directory, else ``allow``."""
    raw, source = environ.get(WINDOWS_ENV), WINDOWS_ENV
    if raw is None:
        path = directory / WINDOWS_FILE
        try:
            raw, source = path.read_text(encoding="utf-8-sig"), str(path)
        except FileNotFoundError:
            return "allow"
        except UnicodeDecodeError:
            raise ValueError(f"{path}: not UTF-8 text (PowerShell 5.1's `>` "
                             f"writes UTF-16; use Set-Content -Encoding ascii)") from None
    policy = raw.strip().lower()
    if policy not in WINDOWS_POLICIES:
        raise ValueError(f"{source}={raw.strip()!r}: expected one of "
                         f"{', '.join(WINDOWS_POLICIES)}")
    return policy


def native_windows_refusal(kind: str, environ, directory: Path, *,
                           platform: str = os.name) -> str | None:
    """The refusal for a full run on native Windows where the policy says
    ``refuse``; None for any other run. Raises ``ValueError`` for a bad
    setting, on Windows only."""
    if kind != "full" or platform != "nt":
        return None
    if windows_policy(environ, directory) != "refuse":
        return None
    return (f"this machine runs full suites in WSL, not on native Windows "
            f"({WINDOWS_ENV} or {directory / WINDOWS_FILE} says refuse): "
            f"start it with `pwsh ops/wsl-suite.ps1` from the worktree. A "
            f"targeted run is fine here. {WINDOWS_ENV}=allow runs it here "
            f"anyway, unseen by any WSL run's lock.")


def is_full_run(args, invocation_dir: Path, tests_root: Path, *,
                keyword: str = "", markexpr: str = "",
                listing_only: bool = False) -> bool:
    """Whether a run covers the whole ``tests/`` tree, or most of it.

    Full: some path argument is ``tests/`` itself or one of its ancestors
    (``pytest`` with no arguments resolves to ``tests`` via testpaths), or
    the named test files are at least half of ``tests/test_*.py``. Targeted: a few named
    files or node ids, a ``-k``/``-m`` selection — unless it only excludes
    (``-k "not x"``) — or a run that executes no test (``--collect-only``,
    ``--fixtures``, ``--help``).
    """
    if listing_only:
        return False
    for expression in (keyword, markexpr):
        if expression and not _only_excludes(expression):
            return False
    root = tests_root.resolve()
    named: set[Path] = set()
    for arg in args:
        path_part = str(arg).split("::", 1)[0]
        if not path_part:
            continue
        path = Path(path_part)
        if not path.is_absolute():
            path = Path(invocation_dir) / path
        try:
            path = path.resolve()
        except OSError:
            continue
        if path == root or path in root.parents:
            return True
        # Only real test modules count toward the share: not conftest.py,
        # helpers or a mistyped path.
        if (path.parent == root and fnmatch(path.name, "test_*.py")
                and path.is_file()):
            named.add(path)
    if not named:
        return False
    return 2 * len(named) >= sum(1 for _ in root.glob("test_*.py"))


def _try_lock(handle: IO[bytes]) -> bool:
    """True when taken, False when another process holds it. Any other
    failure (a bad handle, a filesystem without locks) raises: read as
    "busy", it would queue the run forever behind nobody."""
    try:
        if os.name == "nt":
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as exc:
        if exc.errno in _BUSY_ERRNOS:
            return False
        raise
    return True


def _unlock(handle: IO[bytes]) -> None:
    try:
        if os.name == "nt":
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
    except OSError:
        pass  # closing the handle releases it regardless


@dataclass
class _Ticket:
    path: Path
    file: IO[bytes]
    key: tuple[int, int]  # (arrival ns, pid): the queue order


def _ticket_key(name: str) -> tuple[int, int] | None:
    if not name.endswith(TICKET_SUFFIX):
        return None
    arrived, _, pid = name[: -len(TICKET_SUFFIX)].partition("-")
    try:
        return int(arrived), int(pid)
    except ValueError:
        return None


def _enqueue(queue_dir: Path) -> _Ticket:
    """Create this waiter's ticket and lock it."""
    queue_dir.mkdir(parents=True, exist_ok=True)
    # Wall-clock time, which every process on the machine reads alike.
    # Arrivals within one clock tick (15.6 ms on Windows) go in pid order,
    # and a clock stepped back lets later arrivals sort first: both cost
    # fairness only, never exclusion.
    arrived, pid = time.time_ns(), os.getpid()
    while True:
        path = queue_dir / f"{arrived:020d}-{pid}{TICKET_SUFFIX}"
        try:
            handle = open(path, "xb")  # noqa: SIM115 — held until _leave()
            break
        except FileExistsError:
            arrived += 1  # another thread of this process, same clock tick
    ticket = _Ticket(path, handle, (arrived, pid))
    try:
        # A later arrival testing the new ticket holds its lock for a moment.
        for _ in range(100):
            if _try_lock(handle):
                return ticket
            time.sleep(0.01)
        raise OSError(errno.EAGAIN, f"cannot lock the new queue ticket {path}")
    except BaseException:
        _leave(ticket)
        raise


def _leave(ticket: _Ticket) -> None:
    _unlock(ticket.file)
    ticket.file.close()
    try:
        ticket.path.unlink()
    except OSError:
        # Windows refuses while a waiter has it open to test it; unlocked
        # now, it is deleted by a later look once past its grace window.
        pass


def _still_held(path: Path, *, young: bool) -> bool:
    """Whether a ticket's owner still holds it. A free one past its grace
    window is deleted on the way."""
    try:
        handle = open(path, "rb")  # not "a": that would recreate a deleted one
    except OSError:
        return False  # deleted, or being deleted
    try:
        if not _try_lock(handle):
            return True
        _unlock(handle)
    finally:
        handle.close()
    if not young:
        try:
            path.unlink()
        except OSError:
            pass  # another waiter has it open to test it; a later look deletes it
    return False


def _queued_ahead(ticket: _Ticket) -> list[int]:
    """The pids of the live waiters that arrived before ``ticket``, oldest
    first."""
    now = time.time_ns()
    earlier = sorted((key, name) for name in os.listdir(ticket.path.parent)
                     if (key := _ticket_key(name)) is not None and key < ticket.key)
    return [key[1] for key, name in earlier
            if _still_held(ticket.path.parent / name,
                           young=now - key[0] < TICKET_GRACE_NS)]


def _describe_wait(records: list[dict | None], ahead: list[int]) -> str:
    """What this run is queued behind: every slot's holder, and earlier
    waiters. ``records`` has one entry per slot."""
    if not ahead:  # every slot was tried, and every one is held
        return "held by " + " and ".join(map(describe_holder, records))
    plural = "s" if len(ahead) > 1 else ""
    queued = (f"{len(ahead)} earlier arrival{plural} queued ahead "
              f"(pid{plural} {', '.join(map(str, ahead))}")
    present = [record for record in records if record]
    if len(present) < len(records):
        # A slot is free, or between holders. A first waiter that stays first
        # is stopped (a debugger, SIGSTOP, a Windows console mid-selection)
        # and keeps its place until it resumes or ends.
        queued += (f"; if pid {ahead[0]} never takes the lock, it is paused or "
                   f"hung: resume or end it")
    if present:
        return ("held by " + " and ".join(map(describe_holder, present))
                + f", with {queued})")
    return f"with no recorded holder, {queued})"


def read_holder(directory: Path, slot: int = 0) -> dict | None:
    path = directory / _slot_file(HOLDER_FILE, slot)
    try:
        record = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return record if isinstance(record, dict) else None


def describe_holder(record: dict | None) -> str:
    if not record:
        return "a process that left no holder record"
    since = "?"
    try:
        since = datetime.fromisoformat(record["started"]).strftime("%H:%M")
    except (KeyError, TypeError, ValueError):
        pass
    return (f"{record.get('worktree', '?')} (pid {record.get('pid', '?')}) "
            f"since {since}")


def _take_a_slot(directory: Path, handles: dict[int, IO[bytes]],
                 count: int) -> int | None:
    """Lock the first free slot of ``count``, opening handles as needed."""
    for index in range(count):
        if index not in handles:
            handles[index] = open(directory / _slot_file(LOCK_FILE, index), "a+b")  # noqa: SIM115
        if _try_lock(handles[index]):
            return index
    return None


def _mirror_call(mirror, method: str, out: IO[str], *args) -> None:
    """One call on the board mirror; whatever it raises is one line, never
    the run's problem. The mirror does its board traffic on its own thread,
    so ``waiting`` and ``hold`` return at once and ``release`` within its
    budget."""
    try:
        getattr(mirror, method)(*args)
    except Exception as exc:  # noqa: BLE001 — the board never stops a run
        print(f"full-suite lock: the board mirror failed on {method} "
              f"({type(exc).__name__}); the run continues", file=out, flush=True)


def acquire(directory: Path, mode: str, *, worktree: str,
            slots: int | Callable[[], int] = 1,
            poll: float = 2.0, notice_every: float = 60.0,
            out: IO[str] | None = None,
            check: Callable[[], None] | None = None,
            mirror=None) -> HeldLock:
    """Take one of ``slots`` lock slots in arrival order, waiting (``wait``)
    or raising :class:`SuiteLockBusy` (``fail``) while every slot is held
    or another process queued first. A callable ``slots`` is read again on
    every poll, so a changed count reaches runs already queued. ``check``
    runs on every poll, just before each try for the lock; whatever it
    raises abandons the wait. ``mirror`` (see :func:`board_mirror`) is told
    ``waiting()`` on every poll spent queued and ``hold()`` once the lock is
    taken, and then holds the lock until the board admits the run (see
    :func:`_await_board`); :func:`release` tells it ``release()``."""
    count = slots() if callable(slots) else slots
    if count < 1:
        raise ValueError(f"slots={count}: at least one is needed")
    out = out or sys.stderr
    directory.mkdir(parents=True, exist_ok=True)
    handles: dict[int, IO[bytes]] = {}
    slot = None
    waited_from = next_notice = None
    queued_at = datetime.now().astimezone().isoformat(timespec="seconds")
    try:
        ticket = _enqueue(directory / QUEUE_DIR)
        try:
            while True:
                if callable(slots):
                    try:
                        count = slots()
                    except (OSError, ValueError):
                        pass  # a bad edit mid-queue: keep the last good count
                ahead = _queued_ahead(ticket)
                if check is not None:
                    check()  # every poll, the last time just before the lock
                if not ahead:
                    slot = _take_a_slot(directory, handles, count)
                    if slot is not None:
                        break
                situation = _describe_wait(
                    [read_holder(directory, index) for index in range(count)], ahead)
                if mode == "fail":
                    raise SuiteLockBusy(
                        f"full-suite lock {situation}; {LOCK_ENV}=fail refuses "
                        f"to queue (unset it to wait, or run a targeted subset)")
                now = time.monotonic()
                hint = ""
                if waited_from is None:
                    waited_from = next_notice = now
                    hint = (f" (lock directory {directory}; {LOCK_ENV}=fail exits "
                            f"instead, =off skips it)")
                if now >= next_notice:
                    print(f"waiting for the full-suite lock {situation}{hint}",
                          file=out, flush=True)
                    next_notice = now + notice_every
                if mirror is not None:
                    _mirror_call(mirror, "waiting", out)
                time.sleep(poll)
        finally:
            _leave(ticket)  # taken, refused or interrupted: out of the queue
    except BaseException:  # refused, a lock error, or Ctrl-C while queued
        for handle in handles.values():
            handle.close()
        if mirror is not None:
            # Out of the board's queue too, or give back an early grant:
            # otherwise `lease check` shows a run that is not there.
            _mirror_call(mirror, "release", out, ABORT_BUDGET)
        raise
    for index, handle in handles.items():
        if index != slot:
            handle.close()
    record = {
        "pid": os.getpid(),
        "worktree": str(worktree),
        "started": datetime.now().astimezone().isoformat(timespec="seconds"),
    }
    try:
        (directory / _slot_file(HOLDER_FILE, slot)).write_text(
            json.dumps(record), encoding="utf-8")
    except OSError:
        pass  # the record is a courtesy to waiters; the lock is what counts
    if waited_from is not None:
        minutes, seconds = divmod(int(time.monotonic() - waited_from), 60)
        which = f" (slot {slot + 1} of {count})" if count > 1 else ""
        print(f"full-suite lock acquired{which} after waiting "
              f"{minutes}m{seconds:02d}s", file=out, flush=True)
    held = HeldLock(handles[slot], directory, slot, worktree=str(worktree),
                    taken_at=time.monotonic(), mirror=mirror,
                    queued_at=queued_at, started_at=record["started"])
    if mirror is not None:
        _mirror_call(mirror, "hold", out)
        try:
            _await_board(mirror, mode, poll=poll, notice_every=notice_every, out=out,
                         check=check)
        except BaseException:  # refused (fail), a changed tree, or Ctrl-C
            release(held, record=False, budget=ABORT_BUDGET)
            raise
        # The run's time starts with its tests, not the board wait: the
        # median of these sets the next run's expected end.
        held.taken_at = time.monotonic()
        held.started_at = datetime.now().astimezone().isoformat(timespec="seconds")
    return held


# How long a run waits for the board's first answer before saying so.
NO_ANSWER_NOTICE = 5.0


def _await_board(mirror, mode: str, *, poll: float, notice_every: float,
                 out: IO[str], check: Callable[[], None] | None) -> None:
    """With the OS lock taken, wait until the board admits the run: a live
    board holder of the lease may hold a lock this one cannot see (a Windows
    ``lease run full-suite`` beside a WSL suite, 2026-11-03). ``wait`` names
    the holder about every ``notice_every`` seconds; ``fail`` raises
    :class:`SuiteLockBusy` once the board has named one, and gives a board
    that is not answering its retry: the local lock admits the run once two
    calls have failed, or after ``answer_window`` at most. An earlier hold's
    record of this machine (``waiting_on``) is no holder: both modes wait
    for the grant, and ``fail`` admits after ``answer_window`` at most.
    ``check`` runs on every poll, as in the queue, and once more just before
    the run starts, so a tree changed while the board answered is caught
    (review of #1174). A mirror without the gate, or one that fails, admits
    at once: the board never stops a run by breaking. A run that waited
    ends with a line naming what admitted it (the mirror's ``admitted_by``):
    the board, or the local lock alone when no check showed this run's hold
    (#2130)."""
    admitted = getattr(mirror, "admitted", None)
    if admitted is None:
        return
    began = time.monotonic()
    window = getattr(mirror, "answer_window", lambda: 0.0)()
    waited_from = next_notice = None
    while True:
        if check is not None:
            check()
        try:
            if admitted(poll):
                break
            blocker = mirror.blocked_by()
            trouble = mirror.board_trouble()
            waiting_on = getattr(mirror, "waiting_on", lambda: None)()
        except Exception as exc:  # noqa: BLE001 — the board never stops a run
            print(f"full-suite lock: the board mirror failed while the run waited for "
                  f"it ({type(exc).__name__}); the run continues", file=out, flush=True)
            break
        now = time.monotonic()
        if trouble is not None:
            situation = f"the board is not answering ({trouble})"
            if blocker is not None:
                situation += f"; it last showed: {blocker}"
        elif blocker is not None:
            situation = blocker
        elif waiting_on is not None:
            situation = waiting_on  # named, but `fail` admits past it
        elif now - began >= NO_ANSWER_NOTICE:
            situation = "the board has not answered yet"
        else:
            continue  # the first answer is on its way
        if mode == "fail":
            if trouble is None and blocker is not None:
                raise SuiteLockBusy(
                    f"full-suite lock: {blocker}; {LOCK_ENV}=fail refuses to queue "
                    f"(unset it to wait, or run a targeted subset)")
            failed = getattr(mirror, "failed_attempts", lambda: 2)()
            if failed < 2 and now - began < window:
                continue  # a slow daemon's retry is awaited before the run starts
            print(f"full-suite lock taken; {situation}; {LOCK_ENV}=fail does not wait "
                  f"for it, so the local lock alone admits this run", file=out, flush=True)
            mirror.proceed()
            break
        hint = ""
        if waited_from is None:
            waited_from = next_notice = now
            hint = (f" (this run holds the local lock meanwhile; {LOCK_ENV}=fail "
                    f"exits instead)")
        if now >= next_notice:
            print(f"full-suite lock taken; {situation}{hint}", file=out, flush=True)
            next_notice = now + notice_every
    if check is not None:
        check()  # the last time, just before the run starts
    if waited_from is not None:
        minutes, seconds = divmod(int(time.monotonic() - waited_from), 60)
        try:
            by = getattr(mirror, "admitted_by", lambda: "the board")()
        except Exception:  # noqa: BLE001 — the board never stops a run
            by = "the board mirror"
        print(f"full-suite lock: {by} admitted the run after waiting "
              f"{minutes}m{seconds:02d}s", file=out, flush=True)


def release(held: HeldLock, *, record: bool = True, budget: float | None = None) -> None:
    """Free the lock, then tell the board. ``record`` times the run for the
    next one's expected end: conftest passes False for a run that did not
    run its tests (interrupted, a collection or usage error), so aborts do
    not drag the median down."""
    if record and held.taken_at:
        try:
            record_duration(held.directory, time.monotonic() - held.taken_at,
                            worktree=held.worktree, queued_at=held.queued_at or None,
                            started_at=held.started_at or None)
        except (OSError, ValueError):
            pass  # a record for the next run's estimate; the lock is what counts
    # Drop the record before unlocking, so it never describes a successor.
    holder = read_holder(held.directory, held.slot)
    if holder is not None and holder.get("pid") == os.getpid():
        try:
            (held.directory / _slot_file(HOLDER_FILE, held.slot)).unlink()
        except OSError:
            pass  # a waiter is reading it; the next holder overwrites it
    _unlock(held.file)
    held.file.close()
    # The board last, as `lease run` does: a slow daemon must never keep the
    # lock from the next run. The mirror waits at most its release budget.
    if held.mirror is not None:
        _mirror_call(held.mirror, "release", sys.stderr,
                     *(() if budget is None else (budget,)))


def record_duration(directory: Path, seconds: float, *, worktree: str,
                    queued_at: str | None = None, started_at: str | None = None) -> None:
    """Append how long a run held the lock, keeping the last DURATIONS_KEEP.
    ``queued_at`` and ``started_at`` (ISO stamps) let ``board-audit stats``
    read the queue wait as well as the hold; left out, the record keeps the
    shape every run before them wrote."""
    path = directory / DURATIONS_FILE
    record = {"seconds": round(seconds, 1), "worktree": worktree,
              "ended": datetime.now().astimezone().isoformat(timespec="seconds")}
    if queued_at is not None:
        record["queued_at"] = queued_at
    if started_at is not None:
        record["started_at"] = started_at
    line = json.dumps(record)
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError:
        lines = []
    lines = [*lines, line][-DURATIONS_KEEP:]
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def expected_seconds(directory: Path) -> int:
    """How long the next full run should take: the median of the last
    EXPECT_SAMPLE recorded runs, else DEFAULT_EXPECT_SECONDS."""
    try:
        lines = (directory / DURATIONS_FILE).read_text(encoding="utf-8").splitlines()
    except (OSError, ValueError):  # ValueError: not UTF-8
        return DEFAULT_EXPECT_SECONDS
    seconds = []
    for line in lines:
        try:
            value = json.loads(line).get("seconds")
        except (ValueError, AttributeError):
            continue
        # Bounded as well as finite: json reads Infinity, NaN and 1e400.
        if (isinstance(value, (int, float)) and not isinstance(value, bool)
                and math.isfinite(value) and 0 < value <= 7 * 86400):
            seconds.append(float(value))
    recent = sorted(seconds[-EXPECT_SAMPLE:])
    if not recent:
        return DEFAULT_EXPECT_SECONDS
    middle = len(recent) // 2
    median = recent[middle] if len(recent) % 2 else (recent[middle - 1] + recent[middle]) / 2
    return max(1, int(round(median)))


class _BoardEnvironment(dict):
    """A dict whose repr names its keys only: it carries the bearer, and a
    traceback shown with locals (pytest -l) must not print it."""

    def __repr__(self) -> str:
        return f"<board environment: {', '.join(sorted(self))}>"

    __str__ = __repr__


def board_environment(environ) -> dict[str, str]:
    """The environment the board mirror needs, copied before the suite's
    client isolation strips it (tests/client_environment.py)."""
    return _BoardEnvironment(
        {name: environ[name] for name in BOARD_ENVIRONMENT if name in environ})


CLIENT_ENV = "PSEUDOLIFE_SUITE_LEASE_CLIENT"
HELD_ENV = "PSEUDOLIFE_LEASES_HELD"
HELD_PIDS_ENV = "PSEUDOLIFE_LEASES_HELD_PIDS"
# How long one `lease check` may take before the board counts as not answering.
CHECK_TIMEOUT = 30.0
# How long `fail` waits for a board that is not answering before the local
# lock alone admits the run (the gate's answer window).
ANSWER_WINDOW = 30.0
# How long release waits for `lease hold` to free the board lease and tell the
# peers (the client's own release is bounded at 20 s).
RELEASE_BUDGET = 25.0
# How long `lease hold` waits for a lease lock another process here holds
# before it gives up with 75 (the run then holds the local lock alone). Keep
# it well below ANSWER_WINDOW: _confirm tells a live hold under this machine's
# label from a leftover record only by this 75 arriving before the window
# admits the run (tests/test_suite_lock.py pins it).
HOLD_LOCK_TIMEOUT = "10s"
# The label `lease hold` registers under when this machine's instance id
# cannot be read: shared by every such host, so never a sign of our own.
HOLD_LABEL = "lease-hold"


def lease_client(environ) -> str | None:
    """The native client the board mirror runs: PSEUDOLIFE_SUITE_LEASE_CLIENT,
    else ``pseudolife-mcp`` on PATH; None when neither names a program."""
    named = (environ.get(CLIENT_ENV) or "").strip()
    if named:
        return named if Path(named).is_file() else None
    return shutil.which("pseudolife-mcp")


def lease_lock_file(name: str, environ) -> Path:
    """The native client's lock file for lease ``name`` (``lease run`` and
    ``lease hold`` take it): PSEUDOLIFE_LEASE_LOCK_DIR, else
    ``~/.pseudolife-mcp/locks``, and ``lease-<name>.lock`` with any character
    outside ``[A-Za-z0-9._-]`` made ``_`` and, then, the first eight hex
    digits of the name's SHA-256 appended (rust/shim/src/cli/lease/lock.rs)."""
    directory = (environ.get("PSEUDOLIFE_LEASE_LOCK_DIR") or "").strip()
    base = Path(directory) if directory else Path.home() / ".pseudolife-mcp" / "locks"
    safe = "".join(c if (c.isascii() and c.isalnum()) or c in "._-" else "_" for c in name)
    suffix = "" if safe == name else "-" + hashlib.sha256(name.encode("utf-8")).hexdigest()[:8]
    return base / f"lease-{safe}{suffix}.lock"


def _probe_lock(path: Path) -> bool | None:
    """Whether the lock file at ``path`` is held (True), free (False) or
    absent or unreadable (None). A free one is locked and unlocked at once."""
    try:
        handle = open(path, "r+b")  # noqa: SIM115 - closed below
    except OSError:
        return None
    try:
        if _try_lock(handle):
            _unlock(handle)
            return False
        return True
    except OSError:
        return None
    finally:
        handle.close()


def _held_pids(environ) -> dict[str, int]:
    """PSEUDOLIFE_LEASES_HELD_PIDS as {lease name: pid}; anything malformed
    is left out."""
    try:
        value = json.loads(environ.get(HELD_PIDS_ENV) or "{}")
    except ValueError:
        return {}
    if not isinstance(value, dict):
        return {}
    return {name: pid for name, pid in value.items()
            if isinstance(name, str) and type(pid) is int and pid > 0}


def _ancestors() -> set[int] | None:
    """The pids of this process's live ancestors; None when they cannot be read."""
    try:
        import psutil

        return {parent.pid for parent in psutil.Process().parents()}
    except Exception:  # noqa: BLE001 - unknown, not "none"
        return None


def enclosed(name: str, environ, *, ancestors=_ancestors) -> bool:
    """Whether this run is inside ``lease run`` of lease ``name``
    (``lease run full-suite -- python -m pytest tests/``), whose board lease
    is renewed until this process exits, so a run waiting for it would wait
    forever (review of #1174). The name must be in PSEUDOLIFE_LEASES_HELD
    (whole names only), and then:

    - a pid for it in PSEUDOLIFE_LEASES_HELD_PIDS that is a live ancestor of
      this process counts;
    - with no pid, a marker WSLENV names counts: ops/wsl-suite.ps1 forwards
      it into WSL only for leases whose Windows lock it saw held at launch,
      and a lock file inside WSL is never deleted, so a free one there says
      nothing about it;
    - otherwise the lease's lock file here must be held, by whichever process.
    """
    if f",{name}," not in f",{environ.get(HELD_ENV, '')},":
        return False
    pid = _held_pids(environ).get(name)
    if pid is None:
        forwarded = (environ.get("WSLENV") or "").split(":")
        if HELD_ENV in (entry.split("/", 1)[0] for entry in forwarded):
            return True
    else:
        found = ancestors()
        if found is not None and pid in found:
            return True
    return _probe_lock(lease_lock_file(name, environ)) is True


def hold_label(environ) -> str:
    """The board label ``lease hold`` registers under on this machine:
    ``lease-hold@<instance id>`` from the lease lock directory's
    ``instance.id``, else ``lease-hold``. Read only, never created."""
    try:
        text = (lease_lock_file("x", environ).parent / "instance.id").read_text(
            encoding="ascii").strip()
    except (OSError, UnicodeDecodeError):
        return "lease-hold"
    if len(text) == 12 and all(c in "0123456789abcdef" for c in text):
        return f"lease-hold@{text}"
    return "lease-hold"


def _clean(value, limit: int = 240) -> str:
    text = "".join(c if c.isprintable() else "?" for c in str(value))
    return text[:limit]


class NativeBoardMirror:
    """The board's view of this run's OS lock, through the native client.

    :meth:`hold` is called once the OS lock is taken. The run then waits, in
    :meth:`admitted`, while ``pseudolife-mcp lease check <lease> --json``
    shows a live board holder of the lease (a Windows ``lease run
    full-suite`` beside a WSL suite holds a lock this run cannot see: two ran
    at once on 2026-11-03). Ignored are a record under this machine's own
    ``lease hold`` label while no ``lease hold`` of the lease runs here (a
    killed run's leftover, which the OS lock already rules), a sibling slot's
    hold (its purpose names the pid a held slot of this lock directory
    records) and an enclosing ``lease run`` of the same lease.

    A free lease starts ``pseudolife-mcp lease hold <lease> --while-pid
    <sentinel>``, which renews the board lease, tells the peers concerned on
    acquire and on release, and frees it when the sentinel (a child that
    lives until :meth:`release` closes its stdin, or until this process dies)
    exits. A check and a hold are two steps, so the run is admitted only once
    a check shows this run's own hold as the holder (its label and purpose):
    a holder that took the lease in between sends the hold back and the run
    waits again; a record under this machine's own label is an earlier hold
    the board queues the hold behind, so the hold is kept and waits for the
    grant. A hold that gives up on this machine's lease lock (exit 75) while
    the board shows no holder meets a process here that holds the lock off
    the board (``lease run --no-board``, one without a bearer): the run waits
    until the lock is free and then starts a new hold, unless that process
    cannot be told from a neighbour's hold (a held sibling slot, or the
    ``lease run`` of a full run queued here) (#2136). A board
    that does not answer or refuses never stops the run: two failed checks,
    or the answer window, and the local lock alone admits it, with a line on
    stderr; :meth:`admitted_by` names what admitted the run."""

    def __init__(self, name: str, client: list[str], *, purpose: str, expect: int,
                 worktree: str, environ, out: IO[str] | None = None,
                 directory: Path | None = None):
        self.name = name
        self.client = list(client)  # the program, and any interpreter before it
        self.purpose = purpose[:240]
        self.expect = max(1, int(expect))
        self.worktree = worktree
        self.directory = directory  # the suite lock's, for its sibling slots
        self._environ = dict(environ)
        self._out = out
        self._admitted = False
        self._admitted_by = "the local lock alone"  # until a check shows the hold
        self._lock_wait = False  # waiting for a board-less holder of the lease lock
        self._blocker: str | None = None
        self._waiting_on: str | None = None  # a wait that is no holder (fail admits)
        self._trouble: str | None = None
        self._failures = 0
        self._first_check: float | None = None
        self._confirm_from = 0.0
        self._sentinel: subprocess.Popen | None = None
        self._hold: subprocess.Popen | None = None

    def _say(self, text: str) -> None:
        print(text, file=self._out or sys.stderr, flush=True)

    def _child_environ(self) -> dict[str, str]:
        # The suite strips the bearer and points the daemon URL at a closed
        # port (tests/client_environment.py); the snapshot puts them back for
        # the client alone, and a setting the session did not have stays
        # unset, so the client falls back to its own configuration.
        environ = {name: value for name, value in os.environ.items()
                   if name not in BOARD_ENVIRONMENT}
        environ.update(self._environ)
        return environ

    def waiting(self) -> None:
        """While the OS lock is held elsewhere: nothing; the lease follows
        the lock."""

    def hold(self) -> None:
        """The OS lock is taken: the gate in :meth:`admitted` comes next."""

    def answer_window(self) -> float:
        return ANSWER_WINDOW

    def failed_attempts(self) -> int:
        return self._failures

    def blocked_by(self) -> str | None:
        return self._blocker

    def waiting_on(self) -> str | None:
        """What the run waits for that is not a holder (an earlier hold's
        record of this machine): named while waiting, never refused."""
        return self._waiting_on

    def board_trouble(self) -> str | None:
        return self._trouble

    def admitted_by(self) -> str:
        """What admitted the run: the board (a check showed this run's own
        hold), an enclosing ``lease run``, or the local lock alone."""
        return self._admitted_by

    def _check(self) -> dict | None:
        """One ``lease check --json``: the board half of its report, or None
        (``_trouble`` says why) when the check did not answer or the board
        was unavailable, which spends the same retry as a failed check: a
        daemon that answers 503 once is not the same as no board."""
        try:
            done = subprocess.run(
                [*self.client, "lease", "check", self.name, "--json"],
                env=self._child_environ(), stdin=subprocess.DEVNULL,
                capture_output=True, text=True, encoding="utf-8", errors="replace",
                timeout=CHECK_TIMEOUT)
        except subprocess.TimeoutExpired:
            self._trouble = f"lease check did not answer in {CHECK_TIMEOUT:.0f} s"
            return None
        except OSError as exc:
            self._trouble = f"lease check could not start ({type(exc).__name__})"
            return None
        if done.returncode not in (0, 1):
            self._trouble = f"lease check exited {done.returncode}"
            return None
        try:
            board = json.loads(done.stdout)["board"]
        except (ValueError, KeyError, TypeError):
            self._trouble = "lease check printed no report"
            return None
        if not isinstance(board, dict):
            self._trouble = "lease check printed no board report"
            return None
        if not board.get("available"):
            reason = _clean(board.get("reason") or "no reason given")
            self._trouble = f"the board is unavailable: {reason}"
            return None
        self._trouble = None
        return board

    def _ours(self, holder: dict) -> bool:
        """Whether ``holder`` is this run's own hold: a renewal rewrites the
        lease's purpose, and this run's purpose names its pid."""
        return (holder.get("label") == hold_label(self._environ)
                and holder.get("purpose") == self.purpose)

    def _sibling(self, holder: dict) -> bool:
        """Whether ``holder`` is a sibling slot's hold on this machine: its
        purpose names the pid a held slot of this lock directory records."""
        if self.directory is None or holder.get("label") != hold_label(self._environ):
            return False
        found = re.match(r"pytest pid (\d+) in ", str(holder.get("purpose") or ""))
        if found is None or int(found.group(1)) == os.getpid():
            return False
        pid = int(found.group(1))
        for slot in range(MAX_SLOTS):
            record = read_holder(self.directory, slot)
            if (record is not None and record.get("pid") == pid
                    and _probe_lock(self.directory / _slot_file(LOCK_FILE, slot)) is True):
                return True
        return False

    def _sibling_slot_held(self) -> bool:
        """Whether a slot of this lock directory other than this run's is
        held: a held slot whose record does not name this process (or that
        has no record yet). Without a directory no sibling can be seen."""
        if self.directory is None:
            return False
        for slot in range(MAX_SLOTS):
            if _probe_lock(self.directory / _slot_file(LOCK_FILE, slot)) is not True:
                continue
            record = read_holder(self.directory, slot)
            if record is None or record.get("pid") != os.getpid():
                return True
        return False

    def _full_run_queued(self) -> bool:
        """Whether another process's full run is queued for this lock
        directory's slots (a live ticket not this process's)."""
        if self.directory is None:
            return False
        queue_dir = self.directory / QUEUE_DIR
        try:
            names = os.listdir(queue_dir)
        except OSError:
            return False
        for name in names:
            key = _ticket_key(name)
            # young=True: only look, never delete another waiter's ticket
            if (key is not None and key[1] != os.getpid()
                    and _still_held(queue_dir / name, young=True)):
                return True
        return False

    def _lease_lock_off_the_board(self) -> bool | None:
        """With no board holder this run waits for and no hold of this run
        running: whether this machine's lease lock is held (True) or free
        (False) by a process the board does not show, or None when that
        cannot be told. A held sibling slot's hold cannot be told apart from
        such a process, nor can the enclosing ``lease run`` of a full run
        queued here (``lease run full-suite --no-board -- pytest tests/``),
        which waits for this run's slot while this run would wait for its
        lease lock: both read None, and the run is admitted as before.
        (``lease check``'s ``local.state`` cannot say this: for a suite lease
        it reports the first held suite slot, which is this run's own.)"""
        if self._sibling_slot_held() or self._full_run_queued():
            return None
        return _probe_lock(lease_lock_file(self.name, self._environ))

    def _lease_lock_notice(self) -> str:
        return (f"a process here holds the {self.name} lease lock "
                f"({lease_lock_file(self.name, self._environ)}) but the board does "
                f"not show it")

    def _own_label(self, holder) -> bool:
        """Whether ``holder`` carries this machine's own mirror label (never
        the fallback label, which every unconfigured machine shares)."""
        label = hold_label(self._environ)
        return (isinstance(holder, dict) and label != HOLD_LABEL
                and holder.get("label") == label)

    def _waits_behind(self, board: dict) -> str | None:
        """Who this run waits for, from the board half of a check report.
        (A free lease with waiters never shows: the daemon grants the head
        waiter whenever the lease has no holder, and the check reports a
        queue only beside a holder.)"""
        holder = board.get("holder")
        if not isinstance(holder, dict) or self._ours(holder) or self._sibling(holder):
            return None
        if (self._own_label(holder)
                and _probe_lock(lease_lock_file(self.name, self._environ)) is not True):
            return None  # this machine's own leftover: the OS lock rules it
        who = _clean(holder.get("name") or holder.get("label")
                     or holder.get("agent_id") or "a holder", 120)
        text = f"the board shows {self.name} held by {who}"
        if holder.get("purpose"):
            text += f', purpose "{_clean(holder["purpose"])}"'
        return text

    def _failed(self, began: float) -> bool:
        """Count a check that did not answer; True once the local lock alone
        admits the run (two failures, or the answer window since ``began``)."""
        self._failures += 1
        if self._failures >= 2 or time.monotonic() - began >= ANSWER_WINDOW:
            self._say(f"lease: the board check keeps failing ({self._trouble}); the "
                      f"local lock alone admits this run")
            return True
        return False

    def admitted(self, poll: float) -> bool:
        """Whether the board lets the run start; waits about ``poll``
        seconds before saying no. A free lease starts the board hold, and a
        check that shows the hold as the holder admits the run."""
        if self._admitted:
            return True
        if enclosed(self.name, self._environ):
            self._say(f"lease: {self.name!r} is held by an enclosing lease run "
                      f"({HELD_ENV}={_clean(self._environ.get(HELD_ENV, ''))}); the board "
                      f"lease is that run's, so this run neither waits for it nor mirrors it")
            self._admitted = True
            self._admitted_by = "an enclosing lease run"
            return True
        if self._first_check is None:
            self._first_check = time.monotonic()
        if self._hold is not None:
            return self._confirm(poll)
        if self._lock_wait:
            # A board-less holder of the lease lock: probe the lock, never
            # the board, until it is free (or it cannot be told from a
            # neighbour's hold), then check again and start a new hold.
            if self._lease_lock_off_the_board() is True:
                self._blocker = self._lease_lock_notice()
                time.sleep(poll)
                return False
            self._lock_wait = False
            self._blocker = None
            self._first_check = time.monotonic()  # a fresh answer window
            self._failures = 0
        board = self._check()
        if board is None:
            if self._failed(self._first_check):
                self.proceed()
                return True
        else:
            self._blocker = self._waits_behind(board)
            self._waiting_on = None
            if self._blocker is None:
                self._start()
                if self._hold is None:  # the client could not start
                    self._admitted = True
                    return True
                return self._confirm(poll)
        time.sleep(poll)
        return False

    def _confirm(self, poll: float) -> bool:
        """With the hold started: admit once a check shows it as the holder;
        go back to waiting when another holder took the lease first."""
        ended = self._hold.poll()
        if ended == 75:
            # Another process here owned the lease lock for the hold's whole
            # --timeout. A sibling slot's hold admits the run on its own slot,
            # as does a board that does not answer; any other holder took the
            # lease between the check and this hold, so wait for it as the
            # first check would have.
            board = self._check()
            blocker = None if board is None else self._waits_behind(board)
            restart = False
            if blocker is None and board is not None:
                # No holder the board shows for this run to wait for, yet the
                # lock stayed held: a process here holds it off the board, so
                # wait for the lock (#2136), or start a new hold at once if
                # it has just been freed. One that cannot be told from a
                # neighbour's hold admits the run as before.
                state = self._lease_lock_off_the_board()
                if state is True:
                    blocker = self._lease_lock_notice()
                    self._lock_wait = True
                restart = state is False
            if blocker is not None or restart:
                self._blocker, self._waiting_on = blocker, None
                self._send_back()
                time.sleep(poll)
                return False
        if ended is not None:
            self._admitted = True  # it ended early; release() says how
            return True
        board = self._check()
        if board is None:
            if self._failed(self._confirm_from):
                self._admitted = True
                return True
        else:
            holder = board.get("holder")
            if isinstance(holder, dict) and (self._ours(holder) or self._sibling(holder)):
                self._admitted = True
                if self._ours(holder):
                    self._admitted_by = "the board"
                return True
            if self._own_label(holder):
                # This machine's own label: an earlier hold's record whose
                # TTL has not lapsed (a live hold here owns the lease lock, so
                # this hold would end with 75, handled above). The board
                # queues this hold behind it (each hold registers as a new
                # agent): keep it and wait for the grant, since a send-back
                # would start it again at once and cost the peers an acquired
                # and a released notice each time (conductor review of #2127).
                # It is no holder, so `fail` does not refuse it either.
                self._blocker = blocker = None
                self._waiting_on = (f"the board still shows {self.name} held by an "
                                    f"earlier hold of this machine "
                                    f"({_clean(holder['label'], 120)}); this run's "
                                    f"hold takes the lease when that record lapses")
            else:
                blocker = self._waits_behind(board)
                self._waiting_on = None
            if blocker is not None:
                # Another holder took the lease between the check and the
                # hold: send the hold back (out of the board's queue) and wait.
                self._blocker = blocker
                self._send_back()
                time.sleep(poll)
                return False
            if time.monotonic() - self._confirm_from >= ANSWER_WINDOW:
                self._say(f"lease: the board has not shown this run's hold of "
                          f"{self.name!r} in {ANSWER_WINDOW:.0f} s; the local lock alone "
                          f"admits this run")
                self._admitted = True
                return True
        time.sleep(min(poll, 0.5))
        return False

    def _start(self) -> None:
        """Start the sentinel and ``lease hold``; one line on stderr when the
        client cannot start."""
        self._confirm_from = time.monotonic()
        self._failures = 0
        try:
            self._sentinel = subprocess.Popen(
                [sys.executable, "-c", "import sys; sys.stdin.buffer.read()"],
                stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL)
            # --timeout: a lease lock another process here holds (a sibling
            # slot, a `lease run`) ends the hold with 75 instead of a wait
            # that could outlive this run.
            self._hold = subprocess.Popen(
                [*self.client, "lease", "hold", self.name,
                 "--while-pid", str(self._sentinel.pid), "--expect", f"{self.expect}s",
                 "--purpose", self.purpose, "--worktree", self.worktree,
                 "--timeout", HOLD_LOCK_TIMEOUT],
                env=self._child_environ(), stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL)
        except OSError as exc:
            self._say(f"lease: board skipped: the client could not start "
                      f"({type(exc).__name__}); {self.name!r} is held by the local "
                      f"lock alone")
            self._hold = None
            self._stop_sentinel()

    def _send_back(self) -> None:
        """End a hold the board queued behind another holder; ending it takes
        it out of the board's queue."""
        hold, self._hold = self._hold, None
        self._stop_sentinel()
        if hold is not None:
            try:
                hold.wait(timeout=RELEASE_BUDGET)
            except subprocess.TimeoutExpired:
                self._say(f"lease: the queued board hold of {self.name!r} is still "
                          f"leaving after {RELEASE_BUDGET:.0f} s; it finishes on its own")

    def proceed(self) -> None:
        """Admit the run now, holding the board lease if it can, whatever
        the board last showed."""
        if self._admitted:
            return
        self._admitted = True
        if self._hold is None:
            self._start()

    def _stop_sentinel(self) -> None:
        sentinel, self._sentinel = self._sentinel, None
        if sentinel is None:
            return
        try:
            sentinel.stdin.close()  # EOF: the sentinel exits, and the hold with it
        except OSError:
            pass
        try:
            sentinel.wait(timeout=5)
        except subprocess.TimeoutExpired:
            sentinel.kill()  # our own child, by its handle
            sentinel.wait()

    def release(self, budget: float = RELEASE_BUDGET) -> None:
        """After the OS lock is freed: end the sentinel, so ``lease hold``
        frees the board lease and tells the peers; wait for it up to
        ``budget`` seconds, then leave it to finish on its own."""
        hold = self._hold
        ended = None if hold is None else hold.poll()
        self._stop_sentinel()
        self._hold = None
        if hold is None:
            return
        if ended is not None and ended != 0:
            # The sentinel was still alive, so the hold stopped on its own: a
            # client without `lease hold`, one that could not take it, or
            # (75) a lease lock another process here held.
            why = (" (another process here held its lease lock: a sibling slot or a "
                   "lease run)" if ended == 75 else "")
            self._say(f"lease: the board hold of {self.name!r} ended early (exit {ended})"
                      f"{why}; the local lock alone held this run")
            return
        try:
            hold.wait(timeout=budget)
        except subprocess.TimeoutExpired:
            self._say(f"lease: the board release of {self.name!r} is still running "
                      f"after {budget:.0f} s; it finishes on its own")


def board_mirror(directory: Path, worktree, board_environ, *, name: str = SUITE_LEASE,
                 environ=None):
    """The board's view of this run's lock, or None when no native client
    can be found (one line on stderr). The lease is ``name`` (this
    machine's, :func:`lease_name`); its purpose names the run, and its
    expected end comes from the recorded run times in ``directory``.
    Nothing is contacted until the lock is taken."""
    client = lease_client(os.environ if environ is None else environ)
    if client is None:
        print(f"full-suite lock: no board mirror (no native client: set {CLIENT_ENV} "
              f"or put pseudolife-mcp on PATH); the run continues",
              file=sys.stderr, flush=True)
        return None
    worktree = Path(worktree)
    return NativeBoardMirror(
        name, [client], purpose=f"pytest pid {os.getpid()} in {worktree.name}",
        expect=expected_seconds(directory), worktree=str(worktree),
        environ=board_environ, directory=directory)


def _digest(path: Path) -> str | None:
    try:
        return hashlib.sha256(path.read_bytes()).hexdigest()
    except OSError:
        return None  # absent, or unreadable: no content to compare


def imported_sources(root: Path) -> dict[Path, str | None]:
    """The source file of every module this process has imported from
    ``root``, with a digest of its content now. An interpreter environment
    inside ``root`` (a .venv in the checkout) is left out: it is not the
    tree's code."""
    root = root.resolve()
    interpreter = {prefix for prefix in (Path(p).resolve() for p in (
        sys.prefix, sys.exec_prefix, sys.base_prefix, sys.base_exec_prefix))
        if root in prefix.parents}
    sources: dict[Path, str | None] = {}
    for module in list(sys.modules.values()):
        try:
            # vars(), not getattr(): a lazy module's __getattr__ must not run.
            file = vars(module).get("__file__")
        except TypeError:
            continue  # not a module object
        if not isinstance(file, str):
            continue  # built-in, or a namespace package
        try:
            path = Path(file).resolve()
        except (OSError, ValueError):
            continue
        if root in path.parents and not any(
                prefix in path.parents for prefix in interpreter):
            sources[path] = _digest(path)
    return sources


def changed_sources(sources: dict[Path, str | None], root: Path) -> list[str]:
    """The files of ``sources`` whose content differs now, sorted, relative
    to ``root`` where they lie under it; one that went or came is marked."""
    root = root.resolve()
    changed = []
    for path, digest in sorted(sources.items()):
        now = _digest(path)
        if now != digest:
            name = (path.relative_to(root).as_posix() if root in path.parents
                    else str(path))
            if now is None:
                name += " (deleted)"
            elif digest is None:
                name += " (created)"
            changed.append(name)
    return changed


class TreeChanged(RuntimeError):
    """Files a queued run already read changed on disk while it waited."""


def _full_session(config, tests_root: Path) -> bool:
    """:func:`is_full_run` for this pytest session's own arguments."""
    option = config.option
    return is_full_run(
        config.args, config.invocation_params.dir, tests_root,
        keyword=getattr(option, "keyword", "") or "",
        markexpr=getattr(option, "markexpr", "") or "",
        listing_only=any(getattr(option, name, False)
                         for name in LISTING_OPTIONS))


def session_kind(config, environ, tests_root: Path) -> str:
    """What this session is to the lock: ``worker`` (an xdist worker, whose
    controller holds it), ``off`` (the lock is off, as on GitHub Actions),
    ``full`` or ``targeted`` (:func:`is_full_run`). ``ValueError`` for a bad
    ``PSEUDOLIFE_SUITE_LOCK``, whatever the run."""
    if hasattr(config, "workerinput"):
        # An xdist worker: its controller already holds the lock, and a
        # worker queued behind its own controller would never start.
        return "worker"
    if lock_mode(environ) == "off":
        return "off"
    return "full" if _full_session(config, tests_root) else "targeted"


# Set by ops/wsl-suite.ps1, with the reason, on a host whose full suites run
# on its remote machine while its owner has not said this PC is available
# (ops/suite-availability.ps1). ops/wsl-suite.sh refuses a plain full run
# itself; a run it passes to pytest unchanged (`tests/`, `-x`, `-k "not x"`)
# is classified here, exactly as the lock classifies it.
PC_UNAVAILABLE_ENV = "PSEUDOLIFE_SUITE_PC_UNAVAILABLE"


def pc_unavailable_refusal(config, environ, tests_root: Path) -> str | None:
    """The refusal for a full run while :data:`PC_UNAVAILABLE_ENV` says this
    PC is not available, whatever the lock mode; None for a targeted run, an
    xdist worker, or without the marker."""
    why = environ.get(PC_UNAVAILABLE_ENV, "")
    if not why or hasattr(config, "workerinput") or not _full_session(config, tests_root):
        return None
    return (f"a full suite runs on the remote machine while this PC is not available "
            f"for full suites ({why}); run it there: "
            "$env:PSEUDOLIFE_SUITE_WHERE='remote'; pwsh -NoProfile -File ops/remote-suite.ps1 "
            "(an integration batch: python ops/integrate.py suite), or set "
            "PSEUDOLIFE_SUITE_WHERE=local to override. A targeted run is fine here.")


def take_for_session(config, environ, tests_root: Path,
                     read_files=(), preflight: Callable[[str], None] | None = None,
                     mirror=None) -> HeldLock | None:
    """The conftest entry point: the held lock, or None when this session
    does not take it (targeted run, ``off``, or an xdist worker). A usage
    error, without ever taking the lock, when tree code this process
    imported, its ini file, or one of ``read_files`` (files conftest read
    at import) changed on disk while it queued. ``preflight``, when given,
    is called with ``"full"`` or ``"targeted"`` once the run is classified
    and before a full run queues; never for a worker or with the lock off.
    Whatever it raises ends the session with the lock untouched. ``mirror``
    is the board's view of the lock (:func:`board_mirror`), or a callable
    that builds it, called only for a full run past the preflight, before
    the fingerprint, so the modules it imports are fingerprinted with the
    rest."""
    import pytest

    try:
        kind = session_kind(config, environ, tests_root)
    except ValueError as exc:
        raise pytest.UsageError(str(exc)) from None
    if kind in ("worker", "off"):
        return None
    if preflight is not None:
        preflight(kind)
    if kind == "targeted":
        return None
    mode = lock_mode(environ)  # wait or fail: session_kind validated it
    directory = lock_dir(environ)
    if callable(mirror):
        mirror = mirror()
    # What this process already runs or read from the tree, fingerprinted
    # before it can wait: the module docstring has the 2026-09-25 run that
    # went stale. pytest read the ini file before conftest was imported.
    worktree = tests_root.parent
    sources = imported_sources(worktree)
    inipath = getattr(config, "inipath", None)
    for path in ([inipath] if inipath else []) + list(read_files):
        sources[Path(path).resolve()] = _digest(Path(path))

    def unchanged() -> None:
        changed = changed_sources(sources, worktree)
        if changed:
            raise TreeChanged(
                f"the tree changed while this run was queued; rerun it. It "
                f"read these before queueing and they differ on disk now, so "
                f"it would test their old contents against the new files: "
                f"{', '.join(changed)}")

    try:
        slot_count(environ, directory)  # a bad count fails before queueing
        return acquire(directory, mode, worktree=str(worktree),
                       slots=lambda: slot_count(environ, directory),
                       check=unchanged, mirror=mirror)
    except (SuiteLockBusy, TreeChanged, ValueError) as exc:
        raise pytest.UsageError(str(exc)) from None  # busy (fail), stale, bad count
    except OSError as exc:
        raise pytest.UsageError(
            f"cannot take the full-suite lock in {directory}: {exc} "
            f"({LOCK_ENV}=off skips it)") from None
