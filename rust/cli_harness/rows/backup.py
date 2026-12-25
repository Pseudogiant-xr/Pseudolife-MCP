"""CLI-BACKUP-DSN: ``pseudolife-mcp backup`` (explicit DSN and file mode).

Argparse argv: ``backup [--data-dir P] [--out P] [--keep-days N]`` with
inline or separate values, repeated and abbreviated options, pathlib path
spellings and Python floats; help follows COLUMNS. The bank is the explicit
``PSEUDOLIFE_MCP_DATABASE_URL``; without one, a data dir holding no embedded
bank is archived in file mode. A lite bank (an embedded instance) is
refused natively, naming the Docker install, and the Docker tier runs
natively; this row keeps Docker unreachable and compares only the file and
DSN cases (Rust tests cover the rest).

Contract per arm: exit code, both streams byte-exact (the timestamp in the
two new file names is normalized against the arm's own clock window), every
file under the home, the state archive read back member by member (name,
type, mode, uid, gid, mtime, size, link target, content hash; uname and gname
validated against NSS on Linux, empty on Windows), the dump decompressed (pg_dump's per-run ``\\restrict`` key
normalized only when the ``\\restrict`` and ``\\unrestrict`` keys agree),
and the source bank unchanged. Container bytes (tar header layout, gzip
headers, compression) are free.
"""

from __future__ import annotations

import atexit
import base64
import gzip
import hashlib
import io
import json
import os
import re
import shutil
import stat
import tarfile
import time
from pathlib import Path

from .. import normalize
from ..core import WINDOWS, Case
from . import _bank

DB = _bank.name("pl_cf_w1c_backup_src")
ABSENT_DB = _bank.name("pl_cf_w1c_backup_absent")
PG0 = Path.home() / ".pg0" / "installation"
_SEEDED = False
_CREATED = False
_BASELINE: dict | None = None
FIXED = 1_790_000_000.123456  # seeded mtimes, identical in both arms
OLD = time.time() - 30 * 86400


def _source() -> str:
    global _SEEDED, _BASELINE, _CREATED
    _bank.NAMES.require_process()
    if not _SEEDED:
        _CREATED = True
        _bank.create(DB)
        from ._transfer_seed import _seed_bank  # noqa: PLC0415 (the transfer row's seed)
        with _bank.connect(DB) as conn:
            _seed_bank(conn)
            conn.commit()
        _BASELINE = _bank.dump(DB)
        _SEEDED = True
    return _bank.url(DB)


@atexit.register
def _drop_source() -> None:
    if _CREATED:
        _bank.drop(DB)


def _pg0_version() -> Path:
    versions = sorted(p for p in PG0.iterdir() if (p / "bin").is_dir())
    return versions[-1]


def _write(path: Path, data: bytes | str, mtime: float = FIXED) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data.encode() if isinstance(data, str) else data)
    os.utime(path, (mtime, mtime))


def tree(root_rel: str = "bank", old_backups: bool = True, bdir_rel: str | None = None):
    """A data dir with the shapes a real one holds, plus old own and foreign
    files in its backups dir for rotation."""
    def setup(arm):
        root = arm.home / root_rel
        _write(root / "config.yaml", "storage: postgres\nname: ünïcödé ✓\n")
        _write(root / "memory_state" / "state.json", json.dumps({"cursor": 7}))
        _write(root / "chromadb" / "chroma.sqlite3", bytes(range(256)) * 64)
        _write(root / "notes-ü" / "日本語.txt", "text\r\nwith crlf\n")
        _write(root / "notes-ü" / ("long-" + "x" * 120 + ".txt"), "long name")
        # Case-folded order at the top level on Windows, code points below it.
        _write(root / "B-top.txt", "upper")
        _write(root / "a-top.txt", "lower")
        _write(root / "notes-ü" / "B.txt", "upper")
        _write(root / "notes-ü" / "a.txt", "lower")
        _write(root / "run.cmd", "@echo off\n")
        _write(root / ".cmd", "dotfile named like an executable suffix\n")
        _write(root / "locked" / "inner.txt", "inside a read-only dir")
        _write(root / "locked.txt", "read-only file")
        os.chmod(root / "locked.txt", stat.S_IREAD)
        (root / "empty").mkdir()
        _write(root / "embedded_pg" / "postmaster.opts", "excluded, no PG_VERSION")
        # Excluded by name on both sides: the bank's password file and the
        # installed software the default data dir also holds.
        _write(root / "embedded_pg.secret", "ab" * 32)
        _write(root / "runtimes" / "000001" / "pyvenv.cfg", "excluded runtime")
        _write(root / "bin" / "pseudolife-mcp", "excluded launcher")
        _write(root / "native" / "postgresql" / "18.1.0-0" / "bin" / "postgres", "excluded")
        if bdir_rel is not None:
            # A backups dir the run does not write to is still excluded by name.
            _write(root / "backups" / "docker-tier.sql.gz", b"not archived")
        if old_backups:
            bdir = arm.home / (bdir_rel or f"{root_rel}/backups")
            for name, mtime in [
                ("pseudolife_lite_memory-20200101-000000.sql.gz", OLD),
                ("pseudolife_lite_memory-20200102-000000.sql.gz", OLD),
                ("pseudolife_lite_state-20200101-000000.tar.gz", OLD),
                ("pseudolife_lite_state-20200102-000000.tar.gz", OLD),
                ("pseudolife_lite_state-29990101-000000.tar.gz", time.time()),
                ("pseudolife_memory-20200101-000000.sql.gz", OLD),  # Docker tier: never ours
                ("notes.txt", OLD),
            ]:
                _write(bdir / name, b"old", mtime)
        for directory in [root / "memory_state", root / "chromadb", root / "notes-ü",
                          root / "empty", root / "embedded_pg", root / "backups",
                          root / "locked"]:
            if directory.exists():
                os.utime(directory, (FIXED, FIXED))
        os.chmod(root / "locked", stat.S_IREAD | stat.S_IEXEC)
    return setup


def with_decoy_pg_dump(setup):
    """``setup``, plus a decoy ``pg_dump`` (exit 99 if run) in the arm's
    working directory and in its ``bin``: a lookup that searches the current
    directory or a relative ``PATH`` entry would run it."""
    name, body = (("pg_dump.cmd", b"@exit /b 99\r\n") if WINDOWS
                  else ("pg_dump", b"#!/bin/sh\nexit 99\n"))

    def wrapped(arm):
        setup(arm)
        for directory in (arm.cwd, arm.cwd / "bin"):
            directory.mkdir(parents=True, exist_ok=True)
            (directory / name).write_bytes(body)
            (directory / name).chmod(0o755)
    return wrapped


def working_directory(setup, relative):
    def prepare(arm):
        setup(arm)
        arm.cwd = arm.home / relative
        arm.cwd.mkdir(parents=True, exist_ok=True)
    return prepare


def with_pg0(inner=None):
    """Hard-link the real bundled pg_dump into the arm home's ~/.pg0, with
    the libraries it loads from the bundle's ``lib`` (without them it cannot
    start on Linux, and the case would only test that failure)."""
    def setup(arm):
        if inner:
            inner(arm)
        source = _pg0_version()
        target = arm.home / ".pg0" / "installation" / source.name
        for item in [*(source / "bin").iterdir(), *(source / "lib").glob("lib*")]:
            if item.is_file():
                to = target / item.relative_to(source)
                to.parent.mkdir(parents=True, exist_ok=True)
                try:
                    os.link(item.resolve(), to)
                except OSError:  # another filesystem (Linux /tmp)
                    shutil.copy2(item, to)
    return setup


def with_symlink(arm):
    tree()(arm)
    link = arm.home / "bank" / "link"
    os.symlink("config.yaml", link)
    os.utime(link, (FIXED, FIXED), follow_symlinks=False)


def discovery_denied(*, metadata_error: bool):
    def setup(arm):
        tree(old_backups=False)(arm)
        installation = arm.home / ".pg0" / "installation"
        installation.mkdir(parents=True)
        os.chmod(installation.parent if metadata_error else installation, 0)
    return setup


def restore_pg0_permissions(arm, _obs):
    for path in [arm.home / ".pg0", arm.home / ".pg0" / "installation"]:
        os.chmod(path, 0o700)


def drop_pg0(arm, _obs):
    shutil.rmtree(arm.home / ".pg0", ignore_errors=True)


def check_bank(arm, obs):
    drop_pg0(arm, obs)
    if _BASELINE is not None and _bank.dump(DB) != _BASELINE:
        raise RuntimeError(f"{arm.name}: backup changed the source bank")
    obs["db"] = {"source_unchanged": True}


def member_kinds(arm):
    root = arm.home / "bank"
    _write(root / "directory" / "regular", b"durable state")
    os.link(root / "directory" / "regular", root / "hardlink")
    if not WINDOWS:
        import socket
        os.symlink("directory/regular", root / "symlink")
        os.symlink("absent", root / "dangling")
        os.mkfifo(root / "fifo", 0o640)
        sock = socket.socket(socket.AF_UNIX)
        sock.bind(str(root / "socket"))
        sock.close()
        for name in [b"sort-\xff", "sort-🚀".encode("utf-8")]:
            _write(root / os.fsdecode(name), name)
        os.symlink(b"sort-\xff", os.fsencode(root) + b"/raw-target")
        for path in root.iterdir():
            os.utime(path, (FIXED, FIXED), follow_symlinks=False)
    os.utime(root / "directory", (FIXED, FIXED))


def raw_rotation(arm):
    tree()(arm)
    backups = arm.home / "bank" / "backups"
    for name in ["pseudolife_lite_state-old-注意.tar.gz".encode("utf-8"), b"foreign-\xff.txt"]:
        path = backups / os.fsdecode(name)
        _write(path, b"old file")
        os.utime(path, (FIXED, FIXED))


def restore_members(arm, obs):
    """Extract each arm's actual archive with Python and compare the restored
    tree with its source, including hard-link identity and raw link targets."""
    archives = list((arm.home / "bank" / "backups").glob("*.tar.gz"))
    if not archives:
        obs["restore"] = {"archive_missing": True}
        return
    restored = arm.home / "restored"
    restored.mkdir()
    with tarfile.open(archives[0]) as archive:
        archive.extractall(restored, filter="fully_trusted")
    source = arm.home / "bank"
    mismatches = []
    for relative in ["directory", "directory/regular", "hardlink"] + ([] if WINDOWS else [
            "symlink", "dangling", "fifo", "raw-target", os.fsdecode(b"sort-\xff"), "sort-🚀"]):
        before, after = source / relative, restored / relative
        if not after.exists() and not after.is_symlink():
            mismatches.append(relative + ":missing")
            continue
        a, b = os.lstat(before), os.lstat(after)
        if (stat.S_IFMT(a.st_mode), stat.S_IMODE(a.st_mode), a.st_uid, a.st_gid) != (
                stat.S_IFMT(b.st_mode), stat.S_IMODE(b.st_mode), b.st_uid, b.st_gid):
            mismatches.append(relative + ":metadata")
        if stat.S_ISREG(a.st_mode) and before.read_bytes() != after.read_bytes():
            mismatches.append(relative + ":content")
        if stat.S_ISLNK(a.st_mode) and os.readlink(before) != os.readlink(after):
            mismatches.append(relative + ":link-target")
    obs["restore"] = {"mismatches": mismatches, "socket_omitted": not (restored / "socket").exists(),
                      "hardlink_same_inode": (restored / "hardlink").exists() and (restored / "directory/regular").exists() and os.path.samefile(restored / "hardlink", restored / "directory/regular")}


# ---------------------------------------------------------------- rules

_TS = re.compile(rb"(pseudolife_lite_(?:memory|state)-)([0-9]{8}-[0-9]{6})(\.)")


def _in_window(stamp: bytes, window: list[float]) -> bool:
    wanted = stamp.decode()
    return any(time.strftime("%Y%m%d-%H%M%S", time.localtime(t)) == wanted
               for t in range(int(window[0]) - 1, int(window[1]) + 2))


def _stamp(data: bytes, window: list[float]) -> bytes:
    return _TS.sub(lambda m: m.group(1) + b"<ts>" + m.group(3)
                   if _in_window(m.group(2), window) else m.group(0), data)


def _owner_name(identifier: int, actual: str, *, group: bool) -> str:
    # Names depend on the host's NSS database; validate them before replacing
    # them with a portable token in observations and recorded goldens.
    import grp
    import pwd
    try:
        expected = grp.getgrgid(identifier).gr_name if group else pwd.getpwuid(identifier).pw_name
    except KeyError:
        expected = ""
    if actual != expected:
        raise ValueError(f"tar owner name does not match NSS for numeric id {identifier}")
    return "<gid-name>" if group and expected else "<uid-name>" if expected else ""


# A single archive owner becomes these tokens under host_neutral.
_OWNER_TOKENS = {"uid": "<owner-uid>", "gid": "<owner-gid>", "uname": "<owner-name>", "gname": "<owner-group>"}


def _tar_view(data: bytes, *, host_neutral: bool = False) -> bytes:
    """Members by field. ``host_neutral``: when every member has one owner
    (uid, gid and both names), that owner is the account that wrote the
    archive, so it becomes the owner tokens without an NSS lookup; members
    of two owners stay raw."""
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tar:
        entries = [(member, tar.extractfile(member).read() if member.isreg() else b"")
                   for member in tar.getmembers()]
    one_owner = host_neutral and len({(m.uid, m.gid, m.uname, m.gname) for m, _ in entries}) == 1
    members = []
    for member, content in entries:
        if one_owner:
            owner = dict(_OWNER_TOKENS)
        else:
            owner = {"uid": member.uid, "gid": member.gid,
                     "uname": member.uname if WINDOWS else _owner_name(member.uid, member.uname, group=False),
                     "gname": member.gname if WINDOWS else _owner_name(member.gid, member.gname, group=True)}
        members.append({
            "name": member.name, "type": member.type.decode(), "mode": oct(member.mode),
            **owner,
            "mtime": repr(member.mtime), "size": member.size,
            "linkname": member.linkname, "devmajor": member.devmajor, "devminor": member.devminor, "sha256": hashlib.sha256(content).hexdigest(),
        })
    return json.dumps(members, indent=1, ensure_ascii=True).encode()


_RESTRICT = re.compile(rb"^\\restrict ([A-Za-z0-9]+)(?=\r?$)", re.M)


# The dump header's two version lines (pg_dump writes each once).
_DUMP_VERSIONS = (re.compile(rb"^-- Dumped from database version [^\r\n]+(?=\r?$)", re.M),
                  re.compile(rb"^-- Dumped by pg_dump version [^\r\n]+(?=\r?$)", re.M))
_VERSION_TOKENS = (b"-- Dumped from database version <server-version>",
                   b"-- Dumped by pg_dump version <pg_dump-version>")


def _dump_view(data: bytes, *, host_neutral: bool = False) -> bytes:
    """Decompressed SQL; the per-run key becomes <key> only when exactly one
    \\restrict and one \\unrestrict carry the same key. ``host_neutral``:
    each header version line that occurs exactly once becomes its token."""
    text = gzip.decompress(data)
    if host_neutral:
        for pattern, token in zip(_DUMP_VERSIONS, _VERSION_TOKENS):
            if len(pattern.findall(text)) == 1:
                text = pattern.sub(token, text)
    keys = _RESTRICT.findall(text)
    if len(keys) == 1:
        key = keys[0]
        pair = (b"\\restrict " + key, b"\\unrestrict " + key)
        if all(text.count(token) == 1 for token in pair):
            text = text.replace(pair[0], b"\\restrict <key>").replace(
                pair[1], b"\\unrestrict <key>")
    return text


@normalize.rule("backup-files")
def backup_files(obs: dict, *, host_neutral: bool = False) -> None:
    """Timestamps in the new file names (validated against the arm's own
    window), archives read back by member, dumps decompressed. Two files that
    normalize to one name stay distinct, so an extra file still shows.
    ``host_neutral`` (migrate_flat's rule only; this row's rule never sets
    it): the views tokenize the server and pg_dump versions and a single
    archive owner (_dump_view, _tar_view)."""
    window = obs["window"]
    for field in ("stdout", "stderr"):
        obs[field] = base64.b64encode(
            _stamp(base64.b64decode(obs[field]), window)).decode()
    # The same timestamped path keys both the content and permission snapshots.
    for field in ("files", "modes"):
        if field not in obs:
            continue
        values = {}
        for rel, value in obs[field].items():
            new_rel = _stamp(rel.encode("utf-8", "surrogatepass"), window).decode("utf-8", "surrogatepass")
            if field == "files" and value.startswith("file:") and new_rel != rel:
                data = base64.b64decode(value[5:])
                view = (_tar_view(data, host_neutral=host_neutral) if rel.endswith(".tar.gz")
                        else _dump_view(data, host_neutral=host_neutral))
                value = "file:" + base64.b64encode(view).decode()
            while new_rel in values:
                new_rel += " <normalized-collision>"
            values[new_rel] = value
        obs[field] = values


_SHUTDOWN_FLUSH = re.compile(rb"Exception ignored in: <_io\.TextIOWrapper name='<stdout>'"
                             rb"[^\r\n]*\r?\n(?:BrokenPipeError|OSError): [^\r\n]*\r?\n\Z")


@normalize.rule("backup-stdout-closed")
def backup_stdout_closed(obs: dict) -> None:
    """Declared substitution ``backup-stdout-closed``: CPython reports its
    failed shutdown flush of a closed stdout with an ignored-exception trailer
    and exit 120; the native leaf exits 120 without the interpreter trailer.
    Only that exact trailer with exit 120 is removed."""
    stderr = base64.b64decode(obs["stderr"])
    if obs["exit"] == 120 and _SHUTDOWN_FLUSH.search(stderr):
        obs["stderr"] = base64.b64encode(_SHUTDOWN_FLUSH.sub(b"", stderr)).decode()


# Python's unhandled discovery OSError includes interpreter frames. Keep the
# final exception line exact; discard only a complete preceding frame block.
_DISCOVERY_TRACEBACK = re.compile(
    rb'\ATraceback \(most recent call last\):\r?\n'
    rb'(?:  File "[^\r\n]+", line [0-9]+, in [^\r\n]+\r?\n'
    rb'(?:    [^\r\n]*\r?\n)*)+'
    rb'(?P<error>(?:BlockingIOError|ChildProcessError|BrokenPipeError|ConnectionAbortedError|'
    rb'ConnectionRefusedError|ConnectionResetError|FileExistsError|FileNotFoundError|InterruptedError|'
    rb'IsADirectoryError|NotADirectoryError|PermissionError|ProcessLookupError|TimeoutError|OSError): '
    rb'\[(?:Errno|WinError) [0-9]+\] [^\r\n]+\r?\n)\Z')


@normalize.rule("backup-discovery-traceback")
def discovery_traceback(obs: dict) -> None:
    if obs["exit"] == 1:
        stderr = base64.b64decode(obs["stderr"])
        match = _DISCOVERY_TRACEBACK.fullmatch(stderr)
        if match:
            obs["stderr"] = base64.b64encode(match["error"]).decode()


_PG_DUMP_MISSING = re.compile(
    rb"\Abackup failed: pg_dump not found \xe2\x80\x94 install PostgreSQL client tools or the "
    rb"pseudolife-mcp\[lite\] extra \(whose embedded runtime bundles it\)\.(?P<newline>\r?\n)\Z")


@normalize.rule("backup-pg-dump-missing-native-text")
def pg_dump_missing_native_text(obs: dict) -> None:
    """Oracle only (``ORACLE_RULES``): the frozen oracle's missing-pg_dump
    refusal also suggests the retired lite extra; the native one names the
    PostgreSQL client tools alone. Only a stderr that is exactly the
    oracle's line changes, keeping its line ending; the exit, the files and
    the native side printing the oracle's words still compare."""
    stderr = base64.b64decode(obs["stderr"])
    match = _PG_DUMP_MISSING.match(stderr)
    if match:
        native = (b"backup failed: pg_dump not found \xe2\x80\x94 install the PostgreSQL client tools."
                  + match["newline"])
        obs["stderr"] = base64.b64encode(native).decode()


normalize.ORACLE_RULES.add("backup-pg-dump-missing-native-text")

# ---------------------------------------------------------------- cases

RULES = ("backup-files",)
PG_DUMP_MISSING_RULES = RULES + ("backup-pg-dump-missing-native-text",)


@normalize.rule("backup-restoration")
def backup_restoration(obs: dict) -> None:
    """Require the restoration observation even when both arms omitted it."""
    if "restore" not in obs:
        obs.setdefault("vacuous", []).append("backup restoration observation missing")


def _have_pg0() -> bool:
    return PG0.is_dir() and any((p / "bin").is_dir() for p in PG0.iterdir())


def cases() -> list[Case]:
    """Every case with Docker unreachable: both arms detect a Docker bank
    by inspecting the stack's containers, and a host running them (a
    developer's machine) must never be backed up or probed by this row."""
    sep = "\\" if WINDOWS else "/"
    out = _cases()
    for case in out:
        case.env.setdefault("PSEUDOLIFE_DOCKER", f"{{HOME}}{sep}no-docker")
    return out


def _cases() -> list[Case]:
    # DSN cases need the bundled pg_dump this host's home carries.
    have_pg0 = _have_pg0()
    dsn = _source() if have_pg0 else "postgresql://unused"
    absent = _bank.url(ABSENT_DB) if have_pg0 else "postgresql://unused"
    pg0_bin = str(_pg0_version() / "bin") if have_pg0 else ""
    dsn_platforms = ("windows", "linux") if have_pg0 else ()
    sep = "\\" if WINDOWS else "/"
    data = ["--data-dir", f"{{HOME}}{sep}bank"]
    no_pg_dump = {"PATH": f"{{HOME}}{sep}no-bin"}
    return [
        Case("help", ["backup", "--help"]),
        *[Case(f"help-stdout-closed-{flag.lstrip('-')}", ["backup", flag],
               stdout_closed=True, rules=("python-stdout-closed-trailer",))
          for flag in ["--help", "-h"]],
        *[Case(f"help-columns-{width}", ["backup", "-h"], env={"COLUMNS": str(width)})
          for width in (20, 40, 60, 100, 120, "1_00", "１００", "999999999999999999999999999999")],
        Case("help-columns-malformed-multiple-signs", ["backup", "--help"],
             env={"COLUMNS": "++" + "9" * 4301}),
        Case("file-mode-argparse-equals-repeat-abbrev",
             ["backup", "--data-dir=absent", f"--data={{HOME}}{sep}bank", "--keep=+1e1", "--keep-days=.5"],
             setup=tree(), rules=RULES),
        Case("file-mode-parent-paths",
             ["backup", "--data-dir", f"{{HOME}}{sep}bank{sep}notes-ü{sep}..",
              "--out", f"{{HOME}}{sep}bank{sep}empty{sep}..{sep}backups"],
             setup=tree(), rules=RULES),
        Case("file-mode-pathlib-spelling",
             ["backup", "--data-dir", f"{{HOME}}{sep}bank{sep}.{sep}", "--keep-days", "1_0"],
             setup=tree(), rules=RULES),
        *[Case(f"argparse-{label}", ["backup", *argv]) for label, argv in [
            ("missing-value", ["--out"]), ("unknown", ["--unknown"]),
            ("option-space-value", ["--keep-days", "--out=two words"]),
            ("invalid-float", ["--keep=oops"]), ("help-inline-error", ["--help=value"]),
            ("help-after-unknown", ["--unknown", "-h"]),
            ("help-short-tail", ["-hx"]), ("help-short-cluster", ["-hh"]),
            ("help-short-cluster-tail", ["-hhx"]), ("help-short-equals", ["-h=hh"]),
            ("help-short-unknown-equals", ["-hx=foo"]),
            ("help-short-cluster-equals", ["-hh=foo"]),
            ("help-short-option-tail", ["-h-h"]),
            ("negative-exponent-value", ["--keep-days", "-1e3"]),
        ]],
        *[Case(f"file-mode-keep-{label}", ["backup", *data, f"--keep-days={value}"],
               setup=tree(), rules=RULES) for label, value in [
            ("negative", "-1"), ("nan", "nan"),
            ("infinity", "Infinity"), ("unicode", "١_٠.٥"),
        ]],
        Case("argparse-keep-zero", ["backup", "--keep-days=0", "--help"]),
        # Windows clock ticks make independently created archives at zero
        # retention nondeterministic. The named CI exception records the
        # reference measurement; native boundary/API proofs cover retention.
        Case("file-mode-keep-zero", ["backup", *data, "--keep-days=0"],
             setup=tree(), platforms=("linux",), rules=RULES),
        *[Case(f"argparse-negative-{label}",
               ["backup", "--data-dir", "absent-fixture", "--keep-days", value])
          for label, value in [("newline", "-1\n"), ("unicode-newline", "-١\n"),
                               ("newer-unicode", "-\U0001e4f0")]],
        Case("member-kinds-roundtrip", ["backup", *data], setup=member_kinds,
             after=restore_members, rules=RULES + ("backup-restoration",)),
        Case("raw-rotation-names", ["backup", *data], setup=raw_rotation,
             platforms=("linux",), rules=RULES),
        Case("missing-absolute", ["backup", "--data-dir", f"{{HOME}}{sep}absent-µ"]),
        Case("missing-relative", ["backup", "--data-dir", "absent-µ"]),
        Case("file-mode", ["backup", *data], setup=tree(), rules=RULES),
        # Without --data-dir the oracle asks whether Docker holds the bank:
        # PATH stays inside the home, so no arm reaches this host's docker.
        Case("file-mode-env-data-dir", ["backup"],
             env={"PSEUDOLIFE_MCP_DATA_DIR": f"{{HOME}}{sep}bank", **no_pg_dump},
             setup=tree(), rules=RULES, programs=("docker",)),
        Case("file-mode-cwd-data", ["backup"], env=no_pg_dump, setup=tree("cwd/data"),
             rules=RULES, programs=("docker",)),
        Case("file-mode-data-dir-dot", ["backup", "--data-dir", "."],
             setup=working_directory(tree(), "bank"), rules=RULES),
        Case("file-mode-out-dot", ["backup", *data, "--out", "."],
             setup=working_directory(tree(bdir_rel="elsewhere"), "elsewhere"), rules=RULES),
        Case("file-mode-out-absolute-keep-half-day",
             ["backup", *data, "--out", f"{{HOME}}{sep}elsewhere", "--keep-days", "0.5"],
             setup=tree(bdir_rel="elsewhere"), rules=RULES),
        Case("file-mode-out-relative", ["backup", *data, "--out", "bk"],
             setup=tree(bdir_rel="cwd/bk"), rules=RULES),
        Case("file-mode-out-direct-child",
             ["backup", *data, "--out", f"{{HOME}}{sep}bank{sep}mybk"],
             setup=tree(bdir_rel="bank/mybk"), rules=RULES),
        Case("file-mode-keep-one-minute", ["backup", *data, "--keep-days", "0.0007"],
             setup=tree(), rules=RULES),
        Case("file-mode-empty-data-dir", ["backup", *data],
             setup=lambda arm: (arm.home / "bank").mkdir(), rules=RULES),
        Case("file-mode-stdout-closed", ["backup", *data], setup=tree(), stdout_closed=True,
             rules=RULES + ("backup-stdout-closed",)),
        *[Case(f"discovery-permission-{kind}", ["backup", *data],
               env={"PSEUDOLIFE_MCP_DATABASE_URL": "postgresql://unused", **no_pg_dump},
               setup=discovery_denied(metadata_error=kind == "metadata"),
               after=restore_pg0_permissions, platforms=("linux",), programs=("pg_dump",),
               rules=("backup-discovery-traceback",))
          for kind in ("metadata", "read-dir")],
        # DSN cases look pg_dump up (the home's ~/.pg0 bundle, then PATH):
        # core's preflight proves PATH finds none outside the home, except
        # in dsn-path, which runs this host's bundled pg_dump from its PATH.
        Case("dsn-pg0-bundle", ["backup", *data],
             env={"PSEUDOLIFE_MCP_DATABASE_URL": dsn, **no_pg_dump},
             setup=with_pg0(tree()), after=check_bank, platforms=dsn_platforms, rules=RULES, timeout=120,
             programs=("pg_dump",)),
        Case("dsn-path", ["backup", *data, "--keep-days", "10"],
             env={"PSEUDOLIFE_MCP_DATABASE_URL": dsn,
                  "PATH": pg0_bin + os.pathsep + f"{{HOME}}{sep}no-bin"},
             setup=tree(), after=check_bank, platforms=dsn_platforms, rules=RULES, timeout=120,
             real_programs=("pg_dump",)),
        # pg_dump is found only in an absolute PATH directory: a decoy in
        # the working directory, under ".", "bin" or an empty entry, is not
        # run by either arm (it would exit 99).
        Case("dsn-pg-dump-relative-path-skipped", ["backup", *data],
             env={"PSEUDOLIFE_MCP_DATABASE_URL": "postgresql://unused",
                  "PATH": os.pathsep.join(["", ".", "bin", f"{{HOME}}{sep}no-bin"])},
             setup=with_decoy_pg_dump(tree()), rules=PG_DUMP_MISSING_RULES,
             programs=("pg_dump", "docker")),
        Case("dsn-pg-dump-missing", ["backup", *data],
             env={"PSEUDOLIFE_MCP_DATABASE_URL": dsn, **no_pg_dump},
             setup=tree(), platforms=dsn_platforms, rules=PG_DUMP_MISSING_RULES, programs=("pg_dump",)),
        Case("dsn-pg-dump-fails", ["backup", *data],
             env={"PSEUDOLIFE_MCP_DATABASE_URL": absent, **no_pg_dump},
             setup=with_pg0(tree()), after=drop_pg0, platforms=dsn_platforms, rules=RULES, timeout=60,
             programs=("pg_dump",)),
        Case("posix-symlink-member", ["backup", *data], setup=with_symlink,
             platforms=("linux",), rules=RULES),
    ]
