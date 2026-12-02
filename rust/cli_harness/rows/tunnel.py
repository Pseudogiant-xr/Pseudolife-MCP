"""CLI-TUNNEL-STATUS: ``pseudolife-mcp tunnel`` after its retirement.

The tunnel command was retired: every argv, help and the vendor client's
hidden ``tunnel shim`` bridge included, exits 2 with nothing on stdout and
this platform's manual cleanup of an earlier setup on stderr, and changes
nothing (``rows/tunnel.md``). The cases cover the forms people, scripts,
service managers and the vendor client may still type, with and without a
store an earlier release left; each golden carries the home as it was seeded
(``before``) beside the home after the arm.

Guards on every arm:

- before it runs, the environment the child receives is checked: ``PATH``
  and every program-directory variable point only inside the disposable
  home (``PATH`` is empty, ``COMSPEC`` and ``PATHEXT`` are removed);
- the daemon URL is the arm's own loopback listener, which records any
  connection (none may happen);
- the caller's real ``~/.pseudolife-mcp`` is compared by ``lstat`` metadata
  only (names, size, mtime_ns, mode, inode, link count, Windows attributes)
  before and after the arm. No file there is opened or read; links and
  junctions are not followed. Subtrees other live sessions write while a
  run is going (``LIVE_SHARED``) are not compared; ``tunnel/`` always is.
"""

from __future__ import annotations

import os
import socket
import stat
import threading
from pathlib import Path

from .. import core, normalize

REPARSE = 0x400  # FILE_ATTRIBUTE_REPARSE_POINT


# --- guard: the caller's real ~/.pseudolife-mcp, by metadata only --------------

PL_HOME = Path(os.path.expanduser("~")) / ".pseudolife-mcp"
# Written by other live sessions during any run (board digests, locks and
# leases, suite results, handshake cache, agent state, overnight ledgers):
# a change there cannot be attributed to an arm, so it is not compared.
LIVE_SHARED = frozenset({"digests", "locks", "suite-results", "handshake-cache",
                         "agent-state", "overnight", "ledgers"})


def _lstat_tree(root: Path):
    """``lstat`` metadata of ``root`` and everything under it. Directories are
    listed; no file is opened; links and junctions are recorded, never
    entered."""
    if not os.path.lexists(root):
        return None
    out: dict[str, object] = {}

    def record(path: str, rel: str):
        info = os.lstat(path)
        out[rel] = (info.st_size, info.st_mtime_ns, info.st_mode, info.st_ino, info.st_nlink,
                    getattr(info, "st_file_attributes", None))
        return info

    def descend(info) -> bool:
        return (stat.S_ISDIR(info.st_mode) and not stat.S_ISLNK(info.st_mode)
                and not getattr(info, "st_file_attributes", 0) & REPARSE)

    def walk(directory: str, rel: str):
        try:
            names = sorted(os.listdir(directory))
        except OSError as error:
            out[rel + "/<listing>"] = type(error).__name__
            return
        for name in names:
            if rel == "." and name in LIVE_SHARED:
                continue
            child = name if rel == "." else f"{rel}/{name}"
            path = os.path.join(directory, name)
            try:
                info = record(path, child)
            except OSError as error:
                out[child] = type(error).__name__
                continue
            if descend(info):
                walk(path, child)

    if descend(record(str(root), ".")):
        walk(str(root), ".")
    return out


def _guard_real(before) -> None:
    after = _lstat_tree(PL_HOME)
    if after != before:
        changed = sorted(k for k in set(before or {}) | set(after or {})
                         if (before or {}).get(k) != (after or {}).get(k))
        raise RuntimeError(f"the real {PL_HOME} changed during the arm: {changed[:20]}")


# --- guard: no real program can resolve -----------------------------------------

# Variables that name where programs or per-user program state live. Each one
# the child receives must point inside the disposable home; COMSPEC and
# PATHEXT must be absent; PATH must be empty or inside the home. SYSTEMROOT
# and WINDIR (the OS itself, needed to start an interpreter) and TEMP/TMP stay.
PROGRAM_DIRS = ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "PROGRAMFILES",
                "PROGRAMFILES(X86)", "PROGRAMW6432", "COMMONPROGRAMFILES",
                "COMMONPROGRAMFILES(X86)", "COMMONPROGRAMW6432", "PROGRAMDATA",
                "ALLUSERSPROFILE", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_BIN_HOME", "PSEUDOLIFE_SHIM_RUNTIMES",
                "PSEUDOLIFE_SHIM_LAUNCHER", "PSEUDOLIFE_DOCKER", "PSEUDOLIFE_MCP_DATA_DIR",
                "PYTHONHOME", "PYTHONUSERBASE", "VIRTUAL_ENV", "CONDA_PREFIX")
ABSENT = ("COMSPEC", "PATHEXT")


def _prove_environment(case_obj: core.Case, arm: core.Arm) -> None:
    env = core._environment(case_obj, arm, core.Target(arm.name, []))
    home = os.path.normcase(os.path.abspath(arm.home))

    def inside(value: str) -> bool:
        path = os.path.normcase(os.path.abspath(value))
        return path == home or path.startswith(home + os.sep)

    upper = {key.upper(): value for key, value in env.items()}
    bad = [f"PATH entry {entry!r}" for entry in upper.get("PATH", "").split(os.pathsep)
           if entry and not inside(entry)]
    bad += [f"{name} present" for name in ABSENT if name in upper]
    bad += [f"{name}={upper[name]!r}" for name in PROGRAM_DIRS
            if name in upper and not inside(upper[name])]
    if bad:
        raise RuntimeError(f"{case_obj.id}/{arm.name}: child environment reaches outside "
                           f"the disposable home: {bad}")


# --- guard: no connection to the daemon URL ------------------------------------

class Listener:
    """A loopback listener named as the arm's daemon: it records every
    connection and answers nothing. ``requests()`` runs after the arm's
    process exited and also drains connections still in the backlog."""

    def __init__(self):
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen(16)
        self.sock.settimeout(0.1)
        self.url = f"http://127.0.0.1:{self.sock.getsockname()[1]}"
        self.accepted: list[dict] = []
        self.closing = False
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.thread.start()

    def _take(self, conn) -> None:
        self.accepted.append({"method": "CONNECT", "target": "", "headers": {}, "body": ""})
        conn.close()

    def _serve(self):
        while not self.closing:
            try:
                conn, _ = self.sock.accept()
            except OSError:
                continue
            self._take(conn)

    def requests(self):
        self.closing = True
        self.thread.join(2)
        self.sock.setblocking(False)
        while True:
            try:
                conn, _ = self.sock.accept()
            except OSError:
                break
            self._take(conn)
        return list(self.accepted)

    def close(self):
        self.closing = True
        self.thread.join(2)
        self.sock.close()


# --- seeds --------------------------------------------------------------------

def leftover(arm) -> None:
    """The default store an earlier release left: a profile naming the arm's
    listener as its daemon, a key and a process record whose process is
    gone. The refusal may not read, follow or change any of them."""
    root = arm.home / ".pseudolife-mcp" / "tunnel"
    root.mkdir(parents=True)
    (root / "dot.profile.json").write_bytes(
        b'{"name": "dot", "daemon_url": "' + arm.daemon.url.encode() + b'"}')
    (root / "dot.key").write_bytes(b"fixture-not-a-key")
    (root / "dot.process.json").write_bytes(b'{"pid": 4294967001, "argv": ["none"]}')


def case(case_id: str, argv: list[str], *seeds) -> core.Case:
    def setup(arm) -> None:
        _prove_environment(made, arm)
        arm.state["real"] = _lstat_tree(PL_HOME)
        for seed in seeds:
            seed(arm)
        arm.state["before"] = core.snapshot(arm.home)

    def after(arm, obs) -> None:
        # The seeded home with the tokens apply() gives observed files, so
        # a golden carries neither this arm's home path nor its port.
        before = {"stdout": "", "stderr": "", "files": dict(arm.state.get("before", {}))}
        normalize.home_tokens(before, str(arm.home))
        normalize.daemon_tokens(before, arm.daemon.url)
        obs["before"] = before["files"]
        _guard_real(arm.state.get("real"))

    made = core.Case(
        case_id,
        ["tunnel", *argv],
        env={
            "PATH": "",
            "PATHEXT": None,
            "COMSPEC": None,
            "PSEUDOLIFE_MCP_TOKEN": None,
            "PSEUDOLIFE_MCP_TOKEN_FILE": None,
            "CLAUDE_CONFIG_DIR": None,
            "CODEX_HOME": None,
            "OPENAI_API_KEY": None,
        },
        setup=setup,
        after=after,
        daemon=Listener,
    )
    return made


def cases() -> list[core.Case]:
    return [
        case("tunnel-bare", []),
        case("tunnel-help", ["--help"]),
        case("tunnel-status-json", ["status", "--json"]),
        case("tunnel-run", ["run", "--profile", "dot"]),
        case("tunnel-stop", ["stop", "--profile", "dot"]),
        case("tunnel-update", ["update"]),
        case("tunnel-setup", ["setup", "--accept-access", "--read-key"]),
        case("tunnel-service-remove", ["service", "remove", "--profile", "dot"]),
        case("tunnel-shim", ["shim"]),
        case("tunnel-leftover-status", ["status", "--json"], leftover),
        case("tunnel-leftover-run", ["run", "--profile", "dot"], leftover),
    ]
