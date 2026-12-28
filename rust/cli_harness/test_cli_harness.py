"""Offline self-tests: the comparator reports every kind of difference,
each named rule rewrites only the span it validates, and the external-program
preflight refuses a lookup that leaves the home. No CLI runs here (the
preflight's child is the interpreter itself)."""

from __future__ import annotations

import base64
import os
import sys
import time
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from cli_harness import compare, core, normalize  # noqa: E402


def b64(data: bytes) -> str:
    return base64.b64encode(data).decode()


def obs(exit=0, stdout=b"", stderr=b"", files=None, window=None, **extra) -> dict:
    now = time.time()
    return {"home": "/tmp/h", "utc_offset": time.localtime(now).tm_gmtoff,
            "exit": exit, "stdout": b64(stdout), "stderr": b64(stderr),
            "files": {k: "file:" + b64(v) for k, v in (files or {}).items()},
            "window": window or [now - 1, now + 1], **extra}


def test_equal_observations_have_no_diff():
    assert compare.diff(obs(stdout=b"x"), obs(stdout=b"x"), ()) == []


@pytest.mark.skipif(os.name != "nt", reason="Windows 8.3 path aliases")
@pytest.mark.parametrize("encoding", ["raw", "json", "url"])
@pytest.mark.parametrize("reported", ["short", "long"])
def test_home_tokens_accept_long_paths_under_short_temp(tmp_path, encoding, reported):
    import ctypes
    import json
    from urllib.parse import quote
    from cli_harness import runner

    temp = tmp_path / "long temporary directory"
    temp.mkdir()
    short_path = ctypes.windll.kernel32.GetShortPathNameW
    short_path.argtypes = [ctypes.c_wchar_p, ctypes.c_wchar_p, ctypes.c_uint32]
    short_path.restype = ctypes.c_uint32
    buffer = ctypes.create_unicode_buffer(32768)
    length = short_path(str(temp), buffer, len(buffer))
    assert 0 < length < len(buffer)
    alias = Path(buffer.value)
    if str(alias).casefold() == str(temp).casefold():
        pytest.skip("temporary volume does not create 8.3 aliases")
    assert alias.samefile(temp)
    encode = {"raw": lambda s: s, "json": lambda s: json.dumps(s)[1:-1],
              "url": lambda s: quote(s, safe="")}[encoding]
    observations = []
    for pid in (101, 202):
        home = alias / f"pl-cli-diff-{pid}" / "h"
        home.mkdir(parents=True)
        long_home = str(home.resolve())
        payload = (encode(long_home if reported == "long" else str(home))
                   + "/bank/backups/fixture").encode()
        unrelated = encode(str(temp / "another-home" / "backup")).encode()
        observed = obs(stdout=payload, stderr=payload, files={"path": payload})
        observed["home"] = str(home)
        observed["files"]["link"] = "link:" + payload.decode()
        observed["requests"] = [{"target": payload.decode(), "body": payload.decode()}]
        observed["files"]["unrelated"] = "file:" + b64(unrelated)
        # Live comparison runs after teardown; only the temp ancestor remains.
        home.rmdir()
        home.parent.rmdir()
        normalize.home_tokens(observed, str(home))
        expected = b"{HOME}/bank/backups/fixture"
        assert core.decode(observed, "stdout") == expected
        assert core.decode(observed, "stderr") == expected
        assert observed["files"] == {"path": "file:" + b64(expected),
                                     "unrelated": "file:" + b64(unrelated),
                                     "link": "link:" + expected.decode()}
        assert observed["requests"] == [{"target": expected.decode(), "body": expected.decode()}]
        # Recording must already have removed the whole disposable path before
        # host-identifier scrubbing; differing process ids cannot enter goldens.
        runner._scrub(observed, [(str(temp.resolve()).encode(), b"{USER_HOME}")])
        observations.append(core.decode(observed, "stdout"))
    assert observations[0] == observations[1]


@pytest.mark.skipif(os.name != "nt", reason="Windows 8.3 path aliases")
@pytest.mark.parametrize("short_side", ["home", "backup"])
def test_migrate_flat_backup_paths_accept_short_aliases(tmp_path, monkeypatch, short_side):
    import ctypes
    import json
    from types import SimpleNamespace
    from cli_harness.rows import migrate_flat

    home = tmp_path / "migration recovery home"
    home.mkdir()
    short_path = ctypes.windll.kernel32.GetShortPathNameW
    short_path.argtypes = [ctypes.c_wchar_p, ctypes.c_wchar_p, ctypes.c_uint32]
    short_path.restype = ctypes.c_uint32
    buffer = ctypes.create_unicode_buffer(32768)
    length = short_path(str(home), buffer, len(buffer))
    assert 0 < length < len(buffer)
    alias = Path(buffer.value)
    if str(alias).casefold() == str(home).casefold():
        pytest.skip("temporary volume does not create 8.3 aliases")
    assert alias.samefile(home)
    backups = home / "bank" / "backups" / "fixture"
    backups.mkdir(parents=True)
    paths = {}
    for field in ("dump", "state"):
        path = backups / field
        path.write_bytes(b"fixture")
        paths[field] = str(alias / path.relative_to(home) if short_side == "backup" else path)
    before = {"tables": {"entries": [json.dumps({"id": 1, "band": "working"})],
                         "meta": []}, "sequences": {}}
    current = {"tables": {"entries": [json.dumps({"id": 1, "band": "flat"})],
                          "meta": [json.dumps({"key": "writer_lease_epoch", "value": 1}),
                                   json.dumps({"key": migrate_flat.MARKER,
                                               "value": {"backup": paths}})]}, "sequences": {}}
    monkeypatch.setattr(migrate_flat._bank, "dump", lambda _: current)
    arm = SimpleNamespace(home=alias if short_side == "home" else home,
                          state={"before": before})
    observed = {"exit": 0}
    migrate_flat.after(arm, observed)
    marker = json.loads(observed["db"]["tables"]["meta"][1])
    assert marker["value"]["backup"] == {
        field: "{HOME}/bank/backups/fixture/" + field for field in ("dump", "state")}


def _reports(path) -> dict:
    """What ``connect`` prints of ``path``: a line of text, or ``--json``."""
    import json
    return {"text": f"wrote it\n  backup: {path}\r\n".encode(),
            "row file": json.dumps({"rows": [{"file": str(path), "backup": None}]}).encode(),
            "row backup": json.dumps({"rows": [{"file": None, "backup": str(path)}]}).encode(),
            "rollback": json.dumps({"rollback": [{"file": None, "backup": str(path)}]}).encode()}


REPORTED_AS = ("text", "row file", "row backup", "rollback")


@pytest.mark.parametrize("form", REPORTED_AS)
def test_a_reported_path_outside_the_home_is_refused(tmp_path, form):
    from types import SimpleNamespace
    from cli_harness.rows import connect

    home = tmp_path / "h"
    (home / "kept").mkdir(parents=True)
    (tmp_path / "h-other").mkdir()
    arm = SimpleNamespace(name="rust", home=home)
    for inside in (home / "kept" / "previous", home / ".claude.json"):
        connect._check_reported_paths(arm, obs(stdout=_reports(inside)[form]))
    for outside in (tmp_path / "elsewhere" / "previous", tmp_path / "h-other" / "previous",
                    home / ".." / "elsewhere"):
        with pytest.raises(AssertionError, match="outside its home"):
            connect._check_reported_paths(arm, obs(stdout=_reports(outside)[form]))


@pytest.mark.skipif(os.name != "nt", reason="Windows 8.3 path aliases")
@pytest.mark.parametrize("form", REPORTED_AS)
@pytest.mark.parametrize("short_side", ["home", "reported"])
def test_a_reported_path_may_name_the_home_by_its_other_name(tmp_path, short_side, form):
    import ctypes
    from types import SimpleNamespace
    from cli_harness.rows import connect

    temp = tmp_path / "long temporary directory"
    (temp / "h" / "kept").mkdir(parents=True)
    (temp / "h" / "kept" / "previous").write_bytes(b"fixture")
    (temp / "other").mkdir()
    short_path = ctypes.windll.kernel32.GetShortPathNameW
    short_path.argtypes = [ctypes.c_wchar_p, ctypes.c_wchar_p, ctypes.c_uint32]
    short_path.restype = ctypes.c_uint32
    buffer = ctypes.create_unicode_buffer(32768)
    length = short_path(str(temp), buffer, len(buffer))
    assert 0 < length < len(buffer)
    alias = Path(buffer.value)
    if str(alias).casefold() == str(temp).casefold():
        pytest.skip("temporary volume does not create 8.3 aliases")
    home, reported = (alias, temp) if short_side == "home" else (temp, alias)
    arm = SimpleNamespace(name="rust", home=home / "h")
    for name in ("previous", "not written yet"):
        said = _reports(reported / "h" / "kept" / name)[form]
        connect._check_reported_paths(arm, obs(stdout=said))
    with pytest.raises(AssertionError, match="outside its home"):
        connect._check_reported_paths(arm, obs(stdout=_reports(reported / "other" / "previous")[form]))


# The committed migrate_flat Linux golden replays on hosted CI (#2115), whose
# PostgreSQL and account are not the recording host's: the row's own rule
# tokenizes the dump header's two version strings and a single archive owner.
FLAT_GOLDEN = Path(__file__).resolve().parent / "goldens" / "migrate_flat.linux.json"
FLAT_CASE = "custom-capacity"
FLAT_RULES = ("flat-migration-files",)


@pytest.fixture
def flat_case(monkeypatch) -> dict:
    """The committed case, its backup names read in the recording host's
    time zone (UTC, ``utc_offset`` 0) whatever this host's is."""
    import json
    from cli_harness.rows import backup, migrate_flat  # noqa: F401 - registers their rules
    case = json.loads(FLAT_GOLDEN.read_text(encoding="utf-8"))["cases"][FLAT_CASE]
    assert case["utc_offset"] == 0

    def in_window(stamp: bytes, window: list[float]) -> bool:
        return any(time.strftime("%Y%m%d-%H%M%S", time.gmtime(t)) == stamp.decode()
                   for t in range(int(window[0]) - 1, int(window[1]) + 2))
    monkeypatch.setattr(backup, "_in_window", in_window)
    return case


def _rewrite_flat_backup(case: dict, *, dump=None, owners=None) -> dict:
    """``case`` with its dump text passed through ``dump`` and its state
    archive's members given ``owners`` ((uid, gid, uname, gname) per member;
    members beyond the archive's are added as copies of its last)."""
    import copy
    import gzip
    import io
    import tarfile
    out = copy.deepcopy(case)
    for name, value in out["files"].items():
        if not value.startswith("file:"):
            continue
        raw = base64.b64decode(value[5:])
        if name.endswith(".sql.gz") and dump:
            raw = gzip.compress(dump(gzip.decompress(raw)), mtime=0)
        elif name.endswith(".tar.gz") and owners:
            members = []
            with tarfile.open(fileobj=io.BytesIO(raw), mode="r:gz") as tar:
                for member in tar.getmembers():
                    members.append((member, tar.extractfile(member).read() if member.isreg() else None))
            while len(members) < len(owners):
                last, data = members[-1]
                extra = copy.copy(last)
                extra.name = f"{last.name}.{len(members)}"
                members.append((extra, data))
            # One owner per member, so no member is dropped from the rewrite.
            assert len(owners) == len(members), (len(owners), len(members))
            buffer = io.BytesIO()
            with tarfile.open(fileobj=buffer, mode="w:gz") as tar:
                for (member, data), (uid, gid, uname, gname) in zip(members, owners):
                    member.uid, member.gid, member.uname, member.gname = uid, gid, uname, gname
                    tar.addfile(member, io.BytesIO(data) if data is not None else None)
            raw = buffer.getvalue()
        out["files"][name] = "file:" + b64(raw)
    return out


def _flat_diff(want: dict, got: dict) -> list:
    """The replay's difference; a rule that refuses an observation (an owner
    name this host's NSS does not give that id) is a difference too."""
    try:
        return compare.diff(want, got, FLAT_RULES, labels=("golden", "candidate"))
    except ValueError as exc:
        return [f"refused: {exc}"]


def _server_version(text: bytes, version: bytes) -> bytes:
    import re
    return re.sub(rb"(?m)^(-- Dumped from database version ).*$", rb"\g<1>" + version, text)


def _recorded_server_version(case: dict) -> bytes:
    import gzip
    import re
    dumps = [gzip.decompress(base64.b64decode(value[5:])) for name, value in case["files"].items()
             if name.endswith(".sql.gz") and value.startswith("file:")]
    assert len(dumps) == 1, len(dumps)
    found = re.search(rb"(?m)^-- Dumped from database version ([^\r\n]+)", dumps[0])
    assert found, "the recorded dump names no server version"
    return found.group(1)


def _another_server(case: dict):
    """A dump rewrite to a server version the case was not recorded against,
    so the version check is never vacuous whichever server the golden came
    from: a hosted runner's pg0 18.1, or a Debian 18.6 server when the golden
    was itself recorded on 18.1."""
    recorded = _recorded_server_version(case)
    version = next(v for v in (b"18.1", b"18.6 (Debian 18.6-1.pgdg12+2)") if v != recorded)

    def rewrite(text: bytes) -> bytes:
        changed = _server_version(text, version)
        assert changed != text, "the rewrite left the server version unchanged"
        return changed
    return rewrite


def test_another_server_never_rewrites_to_the_recorded_version(flat_case):
    # Near-miss for the helper: whichever version the golden recorded, the
    # rewrite moves off it (an 18.1 golden is rewritten to the Debian 18.6).
    for recorded in (b"18.1", b"18.6 (Debian 18.6-1.pgdg12+2)", b"17.4"):
        case = _rewrite_flat_backup(flat_case, dump=lambda text, v=recorded: _server_version(text, v))
        assert _recorded_server_version(case) == recorded
        moved = _rewrite_flat_backup(case, dump=_another_server(case))
        assert _recorded_server_version(moved) != recorded


def test_migrate_flat_golden_replays_on_another_server_and_account(flat_case):
    # Another server (see _another_server) and a hosted runner's account (uid 1001).
    case = flat_case
    owner = (1001, 1001, "runner", "runner")
    candidate = _rewrite_flat_backup(case, dump=_another_server(case), owners=[owner])
    assert _flat_diff(case, candidate) == []
    # Several members with that one owner still tokenize.
    golden = _rewrite_flat_backup(case, owners=[(1000, 1000, "dev", "dev")] * 2)
    assert _flat_diff(golden, _rewrite_flat_backup(case, owners=[owner] * 2)) == []


def test_migrate_flat_rule_still_reports_a_changed_dump_body(flat_case):
    case = flat_case
    changed = _rewrite_flat_backup(case, dump=lambda text: text.replace(b"SET lock_timeout = 0;",
                                                                         b"SET lock_timeout = 1;", 1))
    assert _flat_diff(case, changed)
    # The header line itself is tokenized only once: a second copy stays raw.
    doubled = _rewrite_flat_backup(case, dump=lambda text: text + b"-- Dumped by pg_dump version 18.1\n")
    assert _flat_diff(case, doubled)


def test_migrate_flat_rule_keeps_two_owners_raw(flat_case):
    # One owner is host identity; members owned by two accounts are a real
    # difference, so they stay raw (and are checked against this host's NSS).
    case = flat_case
    golden = _rewrite_flat_backup(case, owners=[(1000, 1000, "dev", "dev")] * 2)
    mixed = _rewrite_flat_backup(case, owners=[(1001, 1001, "runner", "runner"), (0, 0, "root", "root")])
    assert _flat_diff(golden, mixed)


def test_backup_row_rule_still_compares_owner_and_version(flat_case):
    # The backup row's shared rule is unchanged: owner ids and the server
    # version are still compared there.
    from cli_harness.rows import backup  # noqa: F401 - registers its rule
    if os.name == "nt":
        mine, other = (1000, 1000, "dev", "dev"), (1001, 1001, "runner", "runner")
    else:
        import grp
        import pwd
        # Owners this host's NSS names, so the rule compares rather than refuses.
        mine = (os.getuid(), os.getgid(), pwd.getpwuid(os.getuid()).pw_name, grp.getgrgid(os.getgid()).gr_name)
        other = (0, 0, pwd.getpwuid(0).pw_name, grp.getgrgid(0).gr_name)
        if mine[:2] == other[:2]:
            pytest.skip("running as root: no second account to compare")
    golden = _rewrite_flat_backup(flat_case, owners=[mine])
    for candidate in (_rewrite_flat_backup(flat_case, owners=[other]),
                      _rewrite_flat_backup(golden, dump=_another_server(golden))):
        assert compare.diff(golden, candidate, ("backup-files",), labels=("golden", "candidate"))


@pytest.mark.skipif(os.name == "nt", reason="POSIX umask inheritance")
@pytest.mark.parametrize("inherited", [0o002, 0o077])
@pytest.mark.parametrize("mode", [["--record-candidate"], ["--golden"]])
def test_harness_process_pins_only_recorded_fixture_and_child_modes(tmp_path, inherited, mode):
    import json
    import subprocess

    entry = Path(__file__).with_name("__main__.py")
    script = r'''
import json, os, pathlib, stat, subprocess, sys
os.umask(int(sys.argv[2]))
entry, root = sys.argv[1], pathlib.Path(sys.argv[3])
sys.path.insert(0, str(pathlib.Path(entry).parent.parent))
from cli_harness import runner
try:
    runner.main(["--row", "doctor", "--case", "absent-umask-case", *json.loads(sys.argv[4])])
except SystemExit as error:
    assert error.code != 0
(root / "fixture").mkdir()
(root / "fixture/input").write_bytes(b"fixture")
subprocess.run([sys.executable, "-c", "from pathlib import Path; Path('child').write_bytes(b'fixture')"], cwd=root, check=True)
print(json.dumps([stat.S_IMODE((root / path).stat().st_mode)
                  for path in ("fixture", "fixture/input", "child")]))
'''
    result = subprocess.run([sys.executable, "-B", "-c", script, str(entry),
                             str(inherited), str(tmp_path), json.dumps(mode)], capture_output=True, text=True)
    assert result.returncode == 0, result.stderr
    expected = 0o022
    assert json.loads(result.stdout.splitlines()[-1]) == [0o777 & ~expected, 0o666 & ~expected, 0o666 & ~expected]


@pytest.mark.parametrize("fault", [
    {"mismatches": ["fifo:missing"]},
    {"hardlink_same_inode": False},
    {"socket_omitted": False},
])
@pytest.mark.parametrize("both_arms", [False, True])
def test_backup_restore_fault_controls_are_rejected(fault, both_arms):
    good = {"mismatches": [], "hardlink_same_inode": True, "socket_omitted": True}
    bad = dict(good, **fault)
    assert compare.diff(obs(restore=bad if both_arms else good), obs(restore=bad), ())


@pytest.mark.parametrize("restore", [None, {}, {"archive_missing": True},
                                    {"mismatches": [], "hardlink_same_inode": 1,
                                     "socket_omitted": True}])
def test_backup_restore_requires_complete_typed_success(restore):
    good = {"mismatches": [], "hardlink_same_inode": True, "socket_omitted": True}
    assert compare.diff(obs(restore=good), obs(restore=restore), ())


def test_backup_restore_case_requires_observations_from_both_arms(monkeypatch):
    from cli_harness.rows import backup
    monkeypatch.setattr(backup, "_have_pg0", lambda: False)
    case = next(case for case in backup.cases() if case.id == "member-kinds-roundtrip")
    good = {"mismatches": [], "hardlink_same_inode": True, "socket_omitted": True}
    assert compare.diff(obs(restore=good), obs(restore=good), case.rules) == []
    assert compare.diff(obs(), obs(), case.rules)


def test_snapshot_keeps_read_error_for_an_unfollowable_directory(tmp_path, monkeypatch):
    directory = tmp_path / "profile"
    directory.mkdir()
    try:
        directory.read_bytes()
    except OSError as error:
        expected = f"unreadable:{error.__class__.__name__}"
    else:
        pytest.fail("directory fixture must refuse a file read")
    original = Path.is_dir
    monkeypatch.setattr(Path, "is_dir", lambda path: False if path == directory else original(path))
    assert core.snapshot(tmp_path)["profile"] == expected


@pytest.mark.parametrize("directory", ["bank/backups", "bank/mybk"])
@pytest.mark.parametrize("kind,extension", [("state", "tar.gz"), ("memory", "sql.gz")])
def test_backup_mode_paths_use_each_arms_validated_timestamp(directory, kind, extension):
    from cli_harness.rows import backup  # noqa: PLC0415
    start = 1_790_000_000
    names = [time.strftime(f"{directory}/pseudolife_lite_{kind}-%Y%m%d-%H%M%S.{extension}",
                           time.localtime(start + offset)) for offset in (0, 2)]
    a = obs(window=[start, start + 0.1], modes={names[0]: "0o600"})
    b = obs(window=[start + 2, start + 2.1], modes={names[1]: "0o600"})
    assert compare.diff(a, b, backup.RULES) == []
    # Timestamp substitution must preserve permissions and reject stale names.
    b["modes"][names[1]] = "0o644"
    assert compare.diff(a, b, backup.RULES)
    b["modes"] = {names[0]: "0o600"}
    assert compare.diff(a, b, backup.RULES)


def test_backup_mode_path_collisions_remain_visible():
    from cli_harness.rows import backup  # noqa: PLC0415
    start = 1_790_000_000
    names = [time.strftime("bank/backups/pseudolife_lite_state-%Y%m%d-%H%M%S.tar.gz",
                           time.localtime(start + offset)) for offset in (0, 1)]
    a = obs(window=[start, start + 1], modes={names[0]: "0o600"})
    b = obs(window=[start, start + 1], modes=dict.fromkeys(names, "0o600"))
    assert compare.diff(a, b, backup.RULES)


def test_login_file_inherited_everyone_grant_is_a_difference():
    from cli_harness.rows import test_login  # noqa: PLC0415
    project = test_login._acl_projection
    secure = project("O:<me>D:P(A;;FA;;;OW)")
    exposed = project("O:<me>D:P(A;;FA;;;OW)(A;ID;FR;;;WD)")
    assert compare.diff(obs(db={"file_acl": secure}), obs(db={"file_acl": exposed}), ())


@pytest.mark.parametrize("marker", ["unreadable", "unconvertible", "unconvertible-owner"])
def test_login_acl_capture_failure_is_refused(tmp_path, monkeypatch, marker):
    from cli_harness.rows import test_login  # noqa: PLC0415
    path = tmp_path / "login"
    path.write_bytes(b"fixture")
    monkeypatch.setattr(test_login, "WINDOWS", True)
    monkeypatch.setattr(test_login, "_sddl", lambda p: marker)
    with pytest.raises(ValueError, match="ACL capture"):
        test_login._permissions(path)


@pytest.mark.parametrize("marker", ["unreadable", "unconvertible", "unconvertible-owner"])
def test_login_acl_capture_failure_cannot_be_recorded(tmp_path, marker):
    from cli_harness import runner  # noqa: PLC0415
    path = tmp_path / "g.json"
    with pytest.raises(SystemExit, match="ACL capture"):
        runner.write_golden(path, {"cases": {"probe": obs(db={"file_acl": marker})}})
    assert not path.exists()


def test_foreign_trustee_fresh_rebinding_cannot_be_recorded(tmp_path, monkeypatch):
    from cli_harness import runner  # noqa: PLC0415
    from cli_harness.rows import test_login  # noqa: PLC0415
    projections = []
    for rid in (1001, 1002):
        monkeypatch.setattr(test_login, "_SID_SYMBOLS", {})
        sid = "S-1-5-21-" + f"100-200-300-{rid}"
        projections.append(test_login._acl_projection(f"O:<me>D:P(A;;FR;;;{sid})"))
    # Fresh processes assign the same encounter symbol to different trustees.
    assert projections[0] == projections[1]
    path = tmp_path / "g.json"
    with pytest.raises(SystemExit, match="unbound ACL identity"):
        runner.write_golden(path, {"cases": {"probe": obs(db={"file_acl": projections[0]})}})
    assert not path.exists()


@pytest.mark.parametrize("acl", ["unreadable", "unconvertible", "unconvertible-owner",
                                 {"owner": "<sid-1>", "protected": True, "aces": []}])
def test_invalid_acl_golden_cannot_be_replayed(monkeypatch, acl):
    from cli_harness import runner  # noqa: PLC0415
    def unexpected_run(*args):
        raise AssertionError("invalid golden must be refused before an arm runs")
    monkeypatch.setattr(core, "run_arm", unexpected_run)
    with pytest.raises(SystemExit, match="refusing golden"):
        runner.run_row("test_login", [core.Case("probe", [])], object(),
                       {"cases": {"probe": obs(db={"file_acl": acl})}}, False)


def test_verbose_diff_printing_survives_a_legacy_console_encoding(monkeypatch):
    import io  # noqa: PLC0415
    from cli_harness import runner  # noqa: PLC0415
    raw = io.BytesIO()
    output = io.TextIOWrapper(raw, encoding="cp1252", errors="strict")
    monkeypatch.setattr(sys, "stdout", output)
    monkeypatch.setattr(core, "run_arm", lambda *args: obs(stdout="\u0444".encode()))
    cases = [core.Case("first", []), core.Case("later", [])]
    golden = {"cases": {"first": obs(stdout=b"old"), "later": obs(stdout=b"old")}}
    results = runner.run_row("probe", cases, object(), golden, True)
    output.flush()
    assert list(results) == ["first", "later"]
    assert all(result["status"] == "DIFF" for result in results.values())
    assert b"\\u0444" in raw.getvalue()
    assert any("\u0444" in line for line in results["first"]["detail"])


def test_windows_acl_capture_only_directories_drop_inherited_aces(tmp_path, monkeypatch):
    from cli_harness.rows import test_login  # noqa: PLC0415
    path = tmp_path / "login"
    path.write_bytes(b"fixture")
    monkeypatch.setattr(test_login, "WINDOWS", True)
    sid = "S-1-5-21-100-200-300-1001"
    monkeypatch.setattr(test_login, "_sddl", lambda p:
                        f"O:<me>D:PAI(A;;FA;;;OW)(A;OICIID;FA;;;{sid})")
    captured = test_login._permissions(path, directory=True)
    assert captured == {"owner": "<me>", "protected": True, "aces": ["(A;;FA;;;OW)"]}
    assert len(test_login._permissions(path)["aces"]) == 2
    monkeypatch.setattr(test_login, "_sddl", lambda p: "O:BAD:P(A;;FR;;;OW)")
    assert test_login._permissions(path) != captured


@pytest.mark.skipif(os.name != "nt", reason="native Windows security descriptor")
def test_windows_hand_edited_login_fixture_has_bound_private_acl(tmp_path, monkeypatch):
    from types import SimpleNamespace  # noqa: PLC0415
    from cli_harness import credential_files  # noqa: PLC0415
    from cli_harness.rows import test_login  # noqa: PLC0415
    monkeypatch.setattr(test_login, "_seed_login", lambda *args, **kwargs: None)
    body = b"invalid byte: \xff"
    test_login._hand_edited(body)(SimpleNamespace(home=tmp_path), None)
    path = tmp_path / test_login.LOGIN_REL
    assert path.read_bytes() == body
    assert credential_files.windows_owner_only(path)


@pytest.mark.skipif(os.name != "nt", reason="native Windows security descriptor")
def test_native_login_file_inherited_everyone_grant_is_a_difference(tmp_path):
    import ctypes  # noqa: PLC0415
    from ctypes import wintypes  # noqa: PLC0415
    from cli_harness import credential_files  # noqa: PLC0415
    from cli_harness.rows import test_login  # noqa: PLC0415
    from rust.harness_support._windows_fixture_acl import secure_windows_file  # noqa: PLC0415
    path = tmp_path / "login"
    path.write_bytes(b"fixture")
    secure_windows_file(path)
    assert credential_files.windows_owner_only(path)
    before = test_login._permissions(path)
    advapi = ctypes.WinDLL("advapi32", use_last_error=True)
    convert = advapi.ConvertStringSecurityDescriptorToSecurityDescriptorW
    convert.argtypes = [wintypes.LPCWSTR, wintypes.DWORD,
                       ctypes.POINTER(ctypes.c_void_p), ctypes.c_void_p]
    convert.restype = wintypes.BOOL
    apply = advapi.SetFileSecurityW
    apply.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, ctypes.c_void_p]
    apply.restype = wintypes.BOOL
    free = ctypes.windll.kernel32.LocalFree
    free.argtypes = [ctypes.c_void_p]
    free.restype = ctypes.c_void_p
    descriptor = ctypes.c_void_p()
    sddl = f"O:{test_login._my_sid()}D:P(A;;FA;;;OW)(A;ID;FA;;;WD)"
    assert convert(sddl, 1, ctypes.byref(descriptor), None)
    try:
        assert apply(str(path), 0x80000005, descriptor)  # owner and protected DACL
    finally:
        free(descriptor)
    assert not credential_files.windows_owner_only(path)
    after = test_login._permissions(path)
    assert compare.diff(obs(db={"file_acl": before}), obs(db={"file_acl": after}), ())
    assert after["protected"]
    assert "(A;ID;FA;;;WD)" in after["aces"]


@pytest.mark.skipif(os.name != "nt", reason="native Windows security descriptor")
def test_native_acl_capture_keeps_the_owner_dacl_separator(tmp_path):
    import re  # noqa: PLC0415
    from cli_harness.rows import test_login  # noqa: PLC0415
    path = tmp_path / "file"
    path.write_bytes(b"fixture")
    valid = re.fullmatch(r"O:[^:]+D:.*", test_login._sddl(path)) is not None
    assert valid


def test_windows_acl_projection_binds_creator_owner_and_preserves_foreign_identities(monkeypatch):
    from cli_harness.rows import test_login  # noqa: PLC0415
    monkeypatch.setattr(test_login, "_SID_SYMBOLS", {}, raising=False)
    monkeypatch.setattr(test_login, "_MY_ALIASES", {"<me>", "LA"}, raising=False)
    project = test_login._acl_projection
    assert project("O:<me>D:", creator_owner="<me>") == project(
        "O:S-1-5-32-544D:AI", creator_owner="S-1-5-32-544")
    assert project("O:<me>D:", creator_owner="BA") != project("O:BAD:", creator_owner="BA")
    assert project("O:LAD:P(A;;FA;;;LA)") == project("O:<me>D:P(A;;FA;;;<me>)")
    assert project("O:BAD:P(A;;FA;;;OW)") != project("O:<me>D:P(A;;FA;;;OW)")
    sid = "S-1-5-21-100-200-300-1001"
    cloud = "S-1-12-1-" + "1-2-3-4"
    first = project(f"O:<me>D:P(A;;FA;;;{sid})(D;;FR;;;{sid})")
    other = project(f"O:<me>D:P(A;;FA;;;{cloud})(D;;FR;;;{cloud})")
    assert first != other
    assert first["aces"][0].split(';')[-1] == first["aces"][1].split(';')[-1]
    assert "S-1-" not in str(first) + str(other)
    assert project("O:<me>D:P(A;;FA;;;OW)") != project("O:<me>D:(A;;FA;;;OW)")


def test_connect_runtime_image_projection_requires_exact_fixture_bytes(tmp_path):
    from cli_harness.rows import connect  # noqa: PLC0415
    image = tmp_path / "runtime"
    projected = []
    for seed in (b"host image one", b"host image two"):
        image.write_bytes(seed)
        before = image.read_bytes(), image.stat().st_mode
        captured = obs(files={"runtime": seed})
        captured["runtime_image"] = connect._runtime_image_binding(image, seed, tmp_path.resolve())
        projected.append(normalize.apply(captured, ("connect-runtime-image",), None))
        assert (image.read_bytes(), image.stat().st_mode) == before
    assert projected[0]["files"] == projected[1]["files"]
    # A target writing the final marker must not masquerade as a validated image.
    invalid = obs(files={"runtime": b"<validated-fixture-runtime-image>\n"})
    invalid["runtime_image"] = connect._runtime_image_binding(image, b"host image two",
                                                            tmp_path.resolve())
    assert compare.diff(projected[1], invalid, ("connect-runtime-image",))


def test_connect_runtime_image_projection_refuses_a_hard_link(tmp_path):
    from cli_harness.rows import connect  # noqa: PLC0415
    outside = tmp_path / "outside"
    outside.write_bytes(b"fixture")
    image = tmp_path / "runtime"
    os.link(outside, image)
    assert connect._runtime_image_binding(image, b"fixture", tmp_path.resolve())["safe"] is False
    assert outside.read_bytes() == b"fixture"


def test_connect_runtime_image_projection_refuses_a_path_outside_its_bound_home(tmp_path):
    from cli_harness.rows import connect  # noqa: PLC0415
    home = tmp_path / "home"
    home.mkdir()
    image = tmp_path / "outside"
    image.write_bytes(b"fixture")
    assert connect._runtime_image_binding(image, b"fixture", home.resolve())["safe"] is False
    assert image.read_bytes() == b"fixture"


# The arm's own probe, then a child of the arm's interpreter posting /mcp
# with a credential, as connect's handshake child does.
_ARM_SCRIPT = """
import subprocess, sys, urllib.request
url = sys.argv[1]
urllib.request.urlopen(url + "/health", timeout=30).read()
subprocess.run([sys.executable, "-c", '''
import sys, urllib.request
request = urllib.request.Request(sys.argv[1] + "/mcp", data=b'{"jsonrpc": "2.0"}',
                                 headers={"Authorization": "Bearer child-credential"})
urllib.request.urlopen(request, timeout=30).read()
''', url], check=True)
"""


def _connect_arm_requests(python: str) -> list:
    """The requests a fixture daemon attributes to an arm that runs
    ``_ARM_SCRIPT`` under ``python``, the arm's pid recorded the way the row
    records it."""
    import subprocess  # noqa: PLC0415
    from types import SimpleNamespace  # noqa: PLC0415
    from cli_harness.rows import connect  # noqa: PLC0415
    port, url = connect._target()
    daemon = connect.Daemon(port, url=url, auth=False)
    try:
        proc = subprocess.Popen([python, "-I", "-c", _ARM_SCRIPT, url])
        connect._arm_pid(SimpleNamespace(name="python", daemon=daemon), proc)
        assert proc.wait(timeout=60) == 0
        return daemon.requests()
    finally:
        daemon.close()


def test_connect_attributes_the_oracle_probe_through_a_venv_launcher(tmp_path):
    """A Windows venv's python.exe is a launcher that runs the interpreter
    as its child, so the pid the harness started is not the pid holding the
    oracle's sockets; connect's own /health must still be connect's, and the
    handshake child's /mcp post still the handshake child's. (On POSIX the
    venv's python is a symlink and the arm is the interpreter itself.)"""
    import subprocess  # noqa: PLC0415
    venv = tmp_path / "venv"
    subprocess.run([sys.executable, "-m", "venv", "--without-pip", str(venv)], check=True)
    python = venv / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
    from cli_harness.rows import connect  # noqa: PLC0415
    assert connect._redirects(str(python)) is (os.name == "nt")
    requests = _connect_arm_requests(str(python))
    assert [(r["method"], r["target"]) for r in requests] == [
        ("GET", "/health"), ("handshake-credentials", "/mcp")]
    assert requests[-1]["headers"] == {"authorization": "Bearer child-credential"}


def test_connect_keeps_a_direct_interpreter_childs_requests_out_of_its_own():
    """The near miss: an arm that is its own interpreter keeps every other
    process's requests out of connect's own, its direct children's too."""
    python = getattr(sys, "_base_executable", None) or sys.executable
    from cli_harness.rows import connect  # noqa: PLC0415
    assert connect._redirects(python) is False
    requests = _connect_arm_requests(python)
    assert [(r["method"], r["target"]) for r in requests] == [
        ("GET", "/health"), ("handshake-credentials", "/mcp")]
    assert requests[-1]["headers"] == {"authorization": "Bearer child-credential"}


def test_connect_refuses_to_attribute_when_the_launcher_probe_fails(tmp_path):
    """A probe that cannot run fails the case as a harness fault: falling
    back to the started pid would drop connect's own requests and blame the
    candidate. The hook runs on a thread, so the error waits for requests()."""
    from types import SimpleNamespace  # noqa: PLC0415
    from cli_harness.rows import connect  # noqa: PLC0415
    port, url = connect._target()
    daemon = connect.Daemon(port, url=url, auth=False)
    try:
        proc = SimpleNamespace(pid=os.getpid(), args=[str(tmp_path / "missing-python.exe")])
        connect._arm_pid(SimpleNamespace(name="python", daemon=daemon), proc)
        with pytest.raises(RuntimeError, match="runs in a child process"):
            daemon.requests()
    finally:
        daemon.close()


@pytest.mark.parametrize("failure, check", [("symlink", "not_symlink"),
                                          ("directory", "regular"),
                                          ("hardlink", "single_link"),
                                          ("reparse", "no_reparse"),
                                          ("outside", "contained"), ("missing", "stat")])
def test_runtime_image_refusal_names_each_metadata_predicate(tmp_path, monkeypatch, failure, check):
    from types import SimpleNamespace  # noqa: PLC0415
    from cli_harness.rows import connect  # noqa: PLC0415
    root = tmp_path / "home"
    root.mkdir()
    image = root / "runtime"
    image.write_bytes(b"seed")
    if failure == "directory":
        image.unlink()
        image.mkdir()
    elif failure == "missing":
        image.unlink()
    elif failure == "hardlink":
        os.link(image, root / "second")
    elif failure == "outside":
        image = tmp_path / "outside"
        image.write_bytes(b"seed")
    elif failure == "symlink":
        monkeypatch.setattr(Path, "is_symlink", lambda path: path == image)
    elif failure == "reparse":
        original = Path.lstat
        info = image.lstat()
        altered = SimpleNamespace(st_mode=info.st_mode, st_nlink=info.st_nlink,
                                  st_file_attributes=0x400)
        monkeypatch.setattr(Path, "lstat", lambda path: altered if path == image else original(path))
    captured = obs(files={"runtime": b"seed"})
    captured["runtime_image"] = connect._runtime_image_binding(image, b"seed", root.resolve())
    projected = normalize.apply(captured, ("connect-runtime-image",), None)
    assert projected["runtime_image"]["checks"][check] is False
    detail = compare.diff(captured, captured, ("connect-runtime-image",))
    assert any(check in line for line in detail)
    assert all(str(tmp_path) not in line for line in detail)


@pytest.mark.parametrize("data", [None, b"changed"])
def test_runtime_image_refusal_names_capture_and_hash_checks(tmp_path, data):
    from cli_harness.rows import connect  # noqa: PLC0415
    image = tmp_path / "runtime"
    image.write_bytes(b"seed")
    captured = obs(files={} if data is None else {"runtime": data})
    captured["runtime_image"] = connect._runtime_image_binding(image, b"seed", tmp_path.resolve())
    projected = normalize.apply(captured, ("connect-runtime-image",), None)
    check = "captured" if data is None else "hash_match"
    assert projected["runtime_image"]["validation"][check] is False
    assert check in projected["vacuous"]
    assert str(tmp_path) not in projected["vacuous"]


def test_runtime_image_key_uses_the_resolved_contained_path(tmp_path):
    from cli_harness.rows import connect  # noqa: PLC0415
    (tmp_path / "subdirectory").mkdir()
    image = tmp_path / "subdirectory" / ".." / "runtime"
    image.write_bytes(b"seed")
    binding = connect._runtime_image_binding(image, b"seed", tmp_path.resolve())
    assert binding["safe"] is True
    assert binding["path"] == "runtime"
    captured = obs(files={"runtime": b"seed"}, runtime_image=binding)
    assert "vacuous" not in normalize.apply(captured, ("connect-runtime-image",), None)


@pytest.mark.skipif(os.name != "nt", reason="native Windows short-path alias")
def test_runtime_image_short_path_matches_the_snapshot_key(tmp_path):
    import ctypes  # noqa: PLC0415
    from ctypes import wintypes  # noqa: PLC0415
    from cli_harness.rows import connect  # noqa: PLC0415
    root = tmp_path / "long runtime fixture directory"
    root.mkdir()
    get_short = ctypes.WinDLL("kernel32", use_last_error=True).GetShortPathNameW
    get_short.argtypes = [wintypes.LPCWSTR, wintypes.LPWSTR, wintypes.DWORD]
    get_short.restype = wintypes.DWORD
    buffer = ctypes.create_unicode_buffer(32768)
    count = get_short(str(root), buffer, len(buffer))
    assert count and count < len(buffer)
    short = Path(buffer.value)
    if short == root:
        pytest.skip("filesystem does not supply 8.3 aliases")
    image = short / "runtime"
    image.write_bytes(b"seed")
    binding = connect._runtime_image_binding(image, b"seed", root.resolve())
    assert binding["safe"] is True
    assert binding["path"] == "runtime"
    captured = obs(runtime_image=binding)
    captured["files"] = core.snapshot(short)
    assert "vacuous" not in normalize.apply(captured, ("connect-runtime-image",), None)


def test_runtime_image_does_not_follow_a_rebound_home(tmp_path, monkeypatch):
    from cli_harness.rows import connect  # noqa: PLC0415
    root = tmp_path / "home"
    root.mkdir()
    image = root / "runtime"
    image.write_bytes(b"seed")
    bound_root = root.resolve()  # Captured before the command can change the home.
    outside = tmp_path / "outside"
    original = Path.resolve
    monkeypatch.setattr(Path, "resolve", lambda path: outside / "runtime" if path == image
                        else outside if path == root else original(path))
    binding = connect._runtime_image_binding(image, b"seed", bound_root)
    assert binding["safe"] is False
    assert binding["checks"]["contained"] is False


def test_recording_runtime_input_projection_refuses_the_final_marker_as_a_mutation(tmp_path,
                                                                                 monkeypatch):
    from cli_harness import runner  # noqa: PLC0415
    from cli_harness.rows import connect  # noqa: PLC0415
    image = tmp_path / "runtime"
    image.write_bytes(b"<validated-fixture-runtime-image>\n")
    captured = obs(files={"runtime": image.read_bytes()})
    captured["runtime_image"] = connect._runtime_image_binding(image, b"original seed",
                                                             tmp_path.resolve())
    monkeypatch.setattr(core, "run_arm", lambda *args: captured)
    output = tmp_path / "golden.json"
    monkeypatch.setattr(runner, "_golden_path", lambda row: output)
    candidate = tmp_path / "pseudolife-stdio"
    candidate.write_bytes(b"not a real binary")
    case = core.Case("fixture", [], rules=("connect-runtime-image",))
    report = runner.record_candidate("connect", [case], [case], core.Target("rust", []), candidate,
                                     write=True)
    assert "runtime fixture image failed" in report["refused"]["fixture"]
    assert not report["written"] and not output.exists()


def test_runtime_image_projection_never_opens_a_fixture_for_writing(tmp_path, monkeypatch):
    from cli_harness.rows import connect  # noqa: PLC0415
    image = tmp_path / "runtime"
    seed = b"fixture"
    image.write_bytes(seed)
    captured = obs(files={"runtime": seed})

    def forbidden_open(*args, **kwargs):
        raise AssertionError("projection must use captured bytes, not open a path")

    monkeypatch.setattr(Path, "open", forbidden_open)
    captured["runtime_image"] = connect._runtime_image_binding(image, seed, tmp_path.resolve())
    result = normalize.apply(captured, ("connect-runtime-image",), None)
    assert result["runtime_image"]["validated"] is True
    assert "vacuous" not in result


def test_transfer_default_name_normalizes_file_and_mode_keys_only_after_validation():
    from cli_harness.rows import transfer  # noqa: F401, PLC0415 - registers rules
    rule = ("transfer-default-name",)
    now = 1791591851

    def exported(moment, *, name=None, mode="0o600", content=b"archive", offset=0):
        name = name or time.strftime("pseudolife-export-%Y%m%d-%H%M%S.zip",
                                     time.gmtime(moment + offset))
        return dict(obs(stdout=f"Exported to {name}\n".encode(),
                        files={name: content}, window=[moment, moment + 0.1],
                        modes={name: mode}), utc_offset=offset)

    a, b = exported(now), exported(now + 1)
    assert compare.diff(a, b, rule) == []
    assert compare.diff(a, exported(now + 1, offset=11 * 3600), rule) == []
    assert compare.diff(a, exported(now + 1, mode="0o644"), rule)
    assert compare.diff(a, exported(now + 1, content=b"changed"), rule)
    valid_name = next(iter(a["files"]))
    for name in ("pseudolife-export-20261010-0324.zip",
                 "pseudolife-export-20261310-032411.zip",
                 "pseudolife-export-20261010-992411.zip",
                 "prefix-" + valid_name,
                 valid_name + ".extra",
                 "pseudolife-export-20000101-000000.zip"):
        bad = exported(now, name=name)
        normalized = normalize.apply(bad, rule, None)
        assert normalized["stdout"] == bad["stdout"]
        assert list(normalized["files"]) == [name]
        assert list(normalized["modes"]) == [name]
        assert compare.diff(a, bad, rule)
    # Renaming two keys to one must preserve the extra observed file/mode.
    duplicate = exported(now)
    other = time.strftime("pseudolife-export-%Y%m%d-%H%M%S.zip", time.gmtime(now + 1))
    duplicate["files"][other] = "file:" + b64(b"archive")
    duplicate["modes"][other] = "0o600"
    assert compare.diff(a, duplicate, rule)


def test_mail_expired_listener_after_renewal(tmp_path, monkeypatch):
    from types import SimpleNamespace
    from cli_harness.rows import mail
    token = "a" * 32
    path = tmp_path / f"{mail.KEY}.{token}.wait-armed"
    arm = SimpleNamespace(started=100.0)
    # LF bytes match the listener producer on both platforms.
    for observed, expiry in [(103.0, 101.0), (108.0, 106.0)]:
        path.write_bytes(f"{token}\n{expiry}\n".encode())
        monkeypatch.setattr(mail.time, "time", lambda: observed)
        assert mail.listener_shape(arm, path, 20.0) != "valid"


def test_mail_listener_clock_resolution_and_upper_bound(tmp_path, monkeypatch):
    from types import SimpleNamespace
    from cli_harness.rows import mail
    token = "a" * 32
    path = tmp_path / f"{mail.KEY}.{token}.wait-armed"
    arm = SimpleNamespace(started=100.0)
    monkeypatch.setattr(mail.time, "time", lambda: 108.0)
    for expiry, valid in [(107.5, True), (107.0, False), (128.0, True), (130.0, False),
                          (float("inf"), False), (float("nan"), False)]:
        path.write_bytes(f"{token}\n{expiry}\n".encode())
        assert (mail.listener_shape(arm, path, 20.0) == "valid") is valid


def test_mail_renewal_can_rewrite_identical_expiry_bytes(tmp_path, monkeypatch):
    import os
    from types import SimpleNamespace
    from cli_harness.rows import mail
    token = "a" * 32
    path = tmp_path / f"{mail.KEY}.{token}.wait-armed"
    path.write_bytes(f"{token}\n128.0\n".encode())
    arm = SimpleNamespace(started=100.0, home=tmp_path, state={})
    ticks = iter([0.0, 1.0, 2.0, 20.0])
    monkeypatch.setattr(mail.time, "monotonic", lambda: next(ticks))
    monkeypatch.setattr(mail.time, "time", lambda: 108.0)
    monkeypatch.setattr(mail.p, "digest_dir", lambda _home: tmp_path)
    def rewrite(_seconds):
        modified = path.stat().st_mtime_ns + 100_000_000
        os.utime(path, ns=(modified, modified))
    monkeypatch.setattr(mail.time, "sleep", rewrite)
    rings = []
    monkeypatch.setattr(mail.p, "write_ring", lambda *args, root: rings.append((root, args)))
    mail.renewed_listener(arm, SimpleNamespace(poll=lambda: None))
    assert arm.state["listener"] == "valid"
    assert [root for root, _ in rings] == [tmp_path]


@pytest.mark.parametrize("invalid", [b"wrong-token\n128.0\n", b"a" * 32 + b"\n100.0\n"])
def test_mail_renewal_does_not_mix_file_generations(tmp_path, monkeypatch, invalid):
    import io
    from types import SimpleNamespace
    from cli_harness.rows import mail
    token = "a" * 32
    path = tmp_path / f"{mail.KEY}.{token}.wait-armed"
    path.write_bytes(f"{token}\n128.0\n".encode())
    original_open = Path.open
    original_fstat = os.fstat
    reads = 0
    snapshots = {}
    class Snapshot(io.BytesIO):
        def fileno(self):
            return -1
        def read(self, *args):
            nonlocal reads
            raw = super().read(*args)
            reads += 1
            if reads == 2:
                # Synthetic handles let this interleaving run on Windows,
                # where a real open reader can block replacement itself.
                replacement = tmp_path / "replacement"
                replacement.write_bytes(invalid)
                modified = snapshots[-1].st_mtime_ns + 100_000_000
                os.utime(replacement, ns=(modified, modified))
                replacement.replace(path)
            return raw
    def opening(candidate, mode="r", *args, **kwargs):
        if candidate != path or mode != "rb":
            return original_open(candidate, mode, *args, **kwargs)
        with original_open(candidate, mode, *args, **kwargs) as stream:
            raw = stream.read()
            snapshots[-1] = original_fstat(stream.fileno())
        return Snapshot(raw)
    monkeypatch.setattr(Path, "open", opening)
    monkeypatch.setattr(mail.os, "fstat", lambda fd: snapshots[fd] if fd == -1
                        else original_fstat(fd))
    ticks = iter([0.0, 1.0, 2.0, 3.0, 20.0])
    monkeypatch.setattr(mail, "time", SimpleNamespace(
        monotonic=lambda: next(ticks), time=lambda: 108.0, sleep=lambda _seconds: None))
    monkeypatch.setattr(mail.p, "digest_dir", lambda _home: tmp_path)
    def write_ring(*_args, root):
        assert root == tmp_path

    monkeypatch.setattr(mail.p, "write_ring", write_ring)
    arm = SimpleNamespace(started=100.0, home=tmp_path, state={})
    mail.renewed_listener(arm, SimpleNamespace(poll=lambda: None))
    assert arm.state["listener"] == ["valid", f"raw:{path.name}:{invalid!r}"]
    assert reads == 3


@pytest.mark.parametrize("error", [PermissionError, FileNotFoundError])
def test_mail_armed_listener_retries_a_transient_read(tmp_path, monkeypatch, error):
    from types import SimpleNamespace
    from cli_harness.rows import mail
    token = "a" * 32
    path = tmp_path / f"{mail.KEY}.{token}.wait-armed"
    path.write_bytes(f"{token}\n128.0\n".encode())
    arm = SimpleNamespace(home=tmp_path, state={})
    reads = []
    original = Path.read_bytes
    def read(candidate):
        if candidate == path:
            reads.append(candidate)
            if len(reads) == 1:
                raise error("waiter is replacing its record")
        return original(candidate)
    monkeypatch.setattr(Path, "read_bytes", read)
    ticks = iter([0.0, 1.0, 2.0, 20.0])
    actions = []
    def sleep(_seconds):
        assert arm.state == {}
        assert actions == []
    monkeypatch.setattr(mail, "time", SimpleNamespace(
        monotonic=lambda: next(ticks), time=lambda: 108.0, sleep=sleep))
    monkeypatch.setattr(mail.p, "digest_dir", lambda _home: tmp_path)
    mail.armed_then(lambda current: actions.append(current))(arm, SimpleNamespace(poll=lambda: None))
    assert arm.state["listener"] == "valid"
    assert reads == [path, path]
    assert actions == [arm]


@pytest.mark.parametrize("error", [PermissionError, FileNotFoundError])
@pytest.mark.parametrize("operation", ["open", "read", "fstat"])
@pytest.mark.parametrize("failed_tick", [0, 1])
def test_mail_renewed_listener_retries_a_transient_record(
        tmp_path, monkeypatch, error, operation, failed_tick):
    from contextlib import contextmanager
    from types import SimpleNamespace
    from cli_harness.rows import mail
    token = "a" * 32
    path = tmp_path / f"{mail.KEY}.{token}.wait-armed"
    path.write_bytes(f"{token}\n128.0\n".encode())
    arm = SimpleNamespace(started=100.0, home=tmp_path, state={})
    tick = 0
    calls = []
    original_open = Path.open
    original_fstat = os.fstat
    record_fd = None
    def observe():
        calls.append(tick)
        if tick == failed_tick:
            raise error("waiter is replacing its record")
    @contextmanager
    def opening(candidate, mode="r", *args, **kwargs):
        nonlocal record_fd
        record = candidate == path and mode == "rb"
        if record and operation == "open":
            observe()
        with original_open(candidate, mode, *args, **kwargs) as stream:
            if not record:
                yield stream
                return
            def read():
                if operation == "read":
                    observe()
                return stream.read()
            record_fd = stream.fileno()
            try:
                yield SimpleNamespace(read=read, fileno=stream.fileno)
            finally:
                record_fd = None
    def fstat(fd):
        if fd == record_fd and operation == "fstat":
            observe()
        return original_fstat(fd)
    monkeypatch.setattr(Path, "open", opening)
    monkeypatch.setattr(mail.os, "fstat", fstat)
    rings = []
    def sleep(_seconds):
        nonlocal tick
        assert arm.state == {}
        assert rings == []
        tick += 1
        # First successfully observed record stays unchanged through the
        # failed tick; only the third tick contains an observed renewal.
        if tick == 2:
            path.write_bytes(f"{token}\n128.5\n".encode())
    ticks = iter([0.0, 1.0, 2.0, 3.0, 20.0])
    monkeypatch.setattr(mail, "time", SimpleNamespace(
        monotonic=lambda: next(ticks), time=lambda: 108.0, sleep=sleep))
    monkeypatch.setattr(mail.p, "digest_dir", lambda _home: tmp_path)
    monkeypatch.setattr(mail.p, "write_ring", lambda *args, root: rings.append((root, args)))
    mail.renewed_listener(arm, SimpleNamespace(poll=lambda: None))
    assert arm.state["listener"] == "valid"
    assert tick == 2
    assert rings == [(tmp_path, (mail._paths(tmp_path)["ring"], 7, "rung", "urgent"))]
    assert calls == [0, 1, 2]


def test_episode_health_trickle_leaves_scheduler_headroom_without_a_total_deadline():
    from cli_harness.rows import episode

    case = next(c for c in episode.cases() if c.id == "start-health-trickle")
    daemon = case.daemon()
    try:
        trickle = daemon.routes["/health"]
        # Validate the intended schedule without spending a live socket's
        # deadline on an artificial sleep. The wire row exercises both clients.
        assert trickle.delay + 0.18 < 0.25
        pieces = (len(trickle.raw()) + trickle.chunk - 1) // trickle.chunk
        assert (pieces - 1) * trickle.delay > 0.25
    finally:
        daemon.close()


def test_each_field_difference_is_reported():
    base = obs(stdout=b"a", stderr=b"e", files={"f": b"1"})
    assert compare.diff(base, obs(exit=1, stdout=b"a", stderr=b"e", files={"f": b"1"}), ())
    assert compare.diff(base, obs(stdout=b"b", stderr=b"e", files={"f": b"1"}), ())
    assert compare.diff(base, obs(stdout=b"a", stderr=b"E", files={"f": b"1"}), ())
    assert compare.diff(base, obs(stdout=b"a", stderr=b"e", files={"f": b"2"}), ())
    assert compare.diff(base, obs(stdout=b"a", stderr=b"e", files={}), ())
    assert compare.diff(base, obs(stdout=b"a", stderr=b"e", files={"f": b"1", "g": b""}), ())
    def req(target):
        return [{"method": "GET", "target": target, "headers": [], "body": ""}]
    assert compare.diff(dict(base, requests=req("/a")), dict(base, requests=req("/b")), ())
    assert compare.diff(dict(base, listener="valid"), dict(base, listener="never-armed"), ())
    assert compare.diff(dict(base, modes={"f": "0o600"}), dict(base, modes={"f": "0o644"}), ())
    assert compare.diff(dict(base, db={"t": [[1]]}), dict(base, db={"t": [[2]]}), ())


def test_home_path_is_tokenized_in_streams_and_files():
    a = obs(stderr=b"no file at /tmp/h/x", files={"log": b"/tmp/h/y"})
    b = dict(obs(stderr=b"no file at /other/x", files={"log": b"/other/y"}), home="/other")
    assert compare.diff(a, b, ()) == []


def _rang(clock: str, elapsed: int) -> bytes:
    return (f"wait-mail: the daemon rang for addressed mail at {clock} (rung urgent, "
            f"watermark 7, {elapsed} s after arming):\n").encode()


def test_mail_clock_accepts_each_arms_own_window_only():
    now = time.time()
    window = [now, now + 1]
    clock = time.strftime("%H:%M:%S", time.localtime(now))
    stale = time.strftime("%H:%M:%S", time.localtime(now - 3600))
    a = obs(stderr=_rang(clock, 0), window=window,
            files={"d/ledger.log": f"{int(now)}\twait\tabcd\t7\t3\trung urgent\n".encode()})
    b = obs(stderr=_rang(clock, 1), window=window,
            files={"d/ledger.log": f"{int(now) + 1}\twait\tabcd\t7\t3\trung urgent\n".encode()})
    assert compare.diff(a, b, ("mail-clock",)) == []
    out_of_window = obs(stderr=_rang(stale, 0), window=window,
                        files={"d/ledger.log": b"12\twait\tabcd\t7\t3\trung urgent\n"})
    assert compare.diff(a, out_of_window, ("mail-clock",))
    # Elapsed longer than the window is not normalized.
    assert compare.diff(a, obs(stderr=_rang(clock, 99), window=window, files={
        "d/ledger.log": f"{int(now)}\twait\tabcd\t7\t3\trung urgent\n".encode()}),
        ("mail-clock",))
    # Other ledger columns stay exact.
    assert compare.diff(a, obs(stderr=_rang(clock, 0), window=window, files={
        "d/ledger.log": f"{int(now)}\twake\tabcd\t7\t3\trung urgent\n".encode()}),
        ("mail-clock",))


def test_mail_clock_uses_the_recording_hosts_offset():
    # A golden recorded at UTC+11 replays on a UTC host: its clock is judged
    # on the recording host's clock, not the replaying host's.
    now = time.time()
    window = [now, now + 1]
    eleven = 11 * 3600
    clock = time.strftime("%H:%M:%S", time.gmtime(now + eleven))
    golden = dict(obs(stderr=_rang(clock, 0), window=window), utc_offset=eleven)
    utc_clock = time.strftime("%H:%M:%S", time.gmtime(now))
    candidate = dict(obs(stderr=_rang(utc_clock, 0), window=window), utc_offset=0)
    assert compare.diff(golden, candidate, ("mail-clock",)) == []
    wrong = dict(golden, utc_offset=0)
    if clock != utc_clock:
        assert compare.diff(wrong, candidate, ("mail-clock",))


def test_requests_compare_every_field_by_case_insensitive_name_and_flag_repeats():
    def req(headers, target="/a?x=1"):
        return {"method": "GET", "target": target, "headers": headers, "body": ""}
    base = obs(requests=[req([["Host", "h"], ["User-Agent", "Python-urllib/3.11"],
                              ["Accept-Encoding", "identity"]])])
    same = obs(requests=[req([["user-agent", "Python-urllib/3.11"], ["host", "h"],
                              ["accept-encoding", "identity"]])])
    assert compare.diff(base, same, ()) == []
    added = obs(requests=[req([["Host", "h"], ["User-Agent", "Python-urllib/3.11"],
                               ["Accept-Encoding", "identity"], ["Accept", "*/*"]])])
    assert compare.diff(base, added, ())
    assert compare.diff(base, obs(requests=[req([["Host", "h"],
                                                 ["User-Agent", "Python-urllib/3.11"]])]), ())
    assert compare.diff(base, obs(requests=[req([["Host", "h"]], "/a?x=2")]), ())
    repeated = obs(requests=[req([["Host", "h"], ["User-Agent", "Python-urllib/3.11"],
                                  ["Authorization", "a"], ["authorization", "a"]])])
    assert compare.diff(base, repeated, ())


def test_shutdown_flush_maps_only_the_exact_trailer():
    line = b"wait-mail: could not write the mail to stdout (<x>); left it unshown.\r\n"
    trailer = (b"Exception ignored in: <_io.TextIOWrapper name='<stdout>' mode='w' "
               b"encoding='utf-8'>\r\nOSError: [Errno 22] Invalid argument\r\n")
    python = obs(exit=120, stderr=line + trailer)
    rust = obs(exit=2, stderr=line)
    assert compare.diff(python, rust, ("python-shutdown-flush",)) == []
    assert compare.diff(python, rust, ())
    # Exit 120 without the trailer, or the trailer with another exit, stays.
    assert compare.diff(obs(exit=120, stderr=line), rust, ("python-shutdown-flush",))
    assert compare.diff(obs(exit=1, stderr=line + trailer), rust, ("python-shutdown-flush",))
    assert compare.diff(obs(exit=120, stderr=line + trailer + b"more\n"), rust,
                        ("python-shutdown-flush",))


# The Python shim's teardown block from the self-hosted Windows worker
# (w1c-doctor healthy-host-claude-code, run 41210925170, 2026-10-31).
_LIB = rb'  File "C:\actions-runner\toolcache\Python\3.11.18\x64\Lib\asyncio' + b"\\"
_ABORTED = (b"[WinError 995] The I/O operation has been aborted because of either a thread exit "
            b"or an application request\r\n")
PROACTOR_ABORT = (
    b"Error on reading from the event loop self pipe\r\n"
    b"loop: <ProactorEventLoop running=True closed=False debug=False>\r\n"
    b"Traceback (most recent call last):\r\n"
    + _LIB + b'windows_events.py", line 471, in finish_recv\r\n'
    b"    return ov.getresult()\r\n"
    b"           ^^^^^^^^^^^^^^\r\n"
    b"OSError: " + _ABORTED + b"\r\n"
    b"During handling of the above exception, another exception occurred:\r\n\r\n"
    b"Traceback (most recent call last):\r\n"
    + _LIB + b'proactor_events.py", line 792, in _loop_self_reading\r\n'
    b"    f.result()  # may raise\r\n"
    b"    ^^^^^^^^^^\r\n"
    + _LIB + b'windows_events.py", line 854, in _poll\r\n'
    b"    value = callback(transferred, key, ov)\r\n"
    b"            ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^\r\n"
    + _LIB + b'windows_events.py", line 475, in finish_recv\r\n'
    b"    raise ConnectionResetError(*exc.args)\r\n"
    b"ConnectionResetError: " + _ABORTED)


def test_proactor_abort_maps_only_the_oracles_exact_closing_block():
    rule = ("python-proactor-self-pipe-abort",)
    line = b"[shim] connected\r\n"
    assert compare.diff(obs(stderr=line + PROACTOR_ABORT), obs(stderr=line), rule) == []
    assert compare.diff(obs(stderr=PROACTOR_ABORT), obs(), rule) == []
    assert compare.diff(obs(stderr=line + PROACTOR_ABORT), obs(stderr=line), ())
    # The native side printing it, another error, later output, a second
    # block or a block not at a line start all stay diffs.
    assert compare.diff(obs(stderr=line), obs(stderr=line + PROACTOR_ABORT), rule)
    assert compare.diff(obs(stderr=line + PROACTOR_ABORT.replace(b"995", b"10054")), obs(stderr=line), rule)
    assert compare.diff(obs(stderr=line + PROACTOR_ABORT.replace(b"_loop_self_reading", b"_loop_reading")),
                        obs(stderr=line), rule)
    assert compare.diff(obs(stderr=line + PROACTOR_ABORT + b"more\r\n"), obs(stderr=line), rule)
    assert compare.diff(obs(stderr=line + PROACTOR_ABORT * 2), obs(stderr=line), rule)
    assert compare.diff(obs(stderr=b"x" + PROACTOR_ABORT), obs(stderr=b"x"), rule)
    # The two header lines are required: the native side matching the
    # residue a looser rule would leave still differs.
    header, body = PROACTOR_ABORT.split(b"\r\n", 2)[:2], PROACTOR_ABORT.split(b"\r\n", 2)[2]
    other = b"Task exception was never retrieved\r\n"
    assert compare.diff(obs(stderr=line + other + body), obs(stderr=line + other), rule)
    assert compare.diff(obs(stderr=line + body), obs(stderr=line), rule)
    assert header[0] == b"Error on reading from the event loop self pipe"


def test_oracle_rules_skip_the_native_observation():
    native = obs(stderr=PROACTOR_ABORT)
    rule = ("python-proactor-self-pipe-abort",)
    assert normalize.apply(native, rule, native["home"])["stderr"] == native["stderr"]
    assert normalize.apply(native, rule, native["home"], oracle=True)["stderr"] == b64(b"")


def test_restore_busy_rule_maps_only_the_oracles_holder_span():
    rule = ("restore-busy-holders",)
    tail = b"; nothing was changed. Run this again when it has finished\n"
    oracle = b"restore failed: another pseudolife-mcp update is running (pid 4242)" + tail
    native = b"restore failed: another pseudolife-mcp update, restore or backup is running (pid 4242)" + tail
    assert compare.diff(obs(stderr=oracle), obs(stderr=native), rule) == []
    assert compare.diff(obs(stderr=oracle), obs(stderr=native), ())
    # The native side keeping the oracle's words, another pid, another tail,
    # or the text anywhere but the start of stderr all stay diffs.
    assert compare.diff(obs(stderr=oracle), obs(stderr=oracle), rule)
    assert compare.diff(obs(stderr=oracle), obs(stderr=native.replace(b"4242", b"4243")), rule)
    assert compare.diff(obs(stderr=oracle), obs(stderr=native.replace(b"nothing was changed", b"x")), rule)
    assert compare.diff(obs(stderr=b"x" + oracle), obs(stderr=b"x" + native), rule)
    from cli_harness.rows import restore
    busy = [case for case in restore._docker_cases() if case.id == "docker-lock-busy"]
    assert len(busy) == 1 and busy[0].rules == rule


def test_doctor_rows_take_the_proactor_abort_rule():
    from cli_harness.rows import doctor
    assert "python-proactor-self-pipe-abort" in doctor.RULES


def test_rules_apply_to_copies_not_the_raw_observation():
    raw = obs(exit=120, stderr=b"x")
    normalize.apply(raw, ("python-shutdown-flush",), raw["home"])
    assert raw["exit"] == 120


def test_home_removal_waits_out_a_briefly_held_file(tmp_path):
    import threading
    from cli_harness import core
    home = tmp_path / "h"
    (home / "d").mkdir(parents=True)
    held = (home / "d" / "digest.txt").open("w")
    held.write("7\n")
    held.flush()
    threading.Timer(0.5, held.close).start()
    core._remove(home)
    assert not home.exists()


def test_home_removal_retries_injected_sharing_violations(tmp_path, monkeypatch):
    import os
    from cli_harness import core
    home = tmp_path / "h"
    (home / "d").mkdir(parents=True)
    (home / "d" / "digest.txt").write_text("7")
    real, calls = os.unlink, []

    def flaky(path, *args, **kwargs):
        calls.append(path)
        if len(calls) <= 2:
            raise PermissionError(13, "being used by another process")
        return real(path, *args, **kwargs)
    monkeypatch.setattr(os, "unlink", flaky)
    core._remove(home)
    assert not home.exists() and len(calls) >= 3


def test_home_removal_gives_up_after_its_deadline(tmp_path, monkeypatch):
    import os
    import pytest
    from cli_harness import core
    home = tmp_path / "h"
    home.mkdir()
    (home / "digest.txt").write_text("7")

    def stuck(path, *args, **kwargs):
        raise PermissionError(13, "being used by another process")
    monkeypatch.setattr(os, "unlink", stuck)
    monkeypatch.setattr(core, "_RETRY_SECONDS", 0.3)
    with pytest.raises(PermissionError):
        core._remove(home)


def test_episode_title_minute_rewrites_only_an_in_window_minute():
    now = time.time()
    offset = time.localtime(now).tm_gmtoff

    def body(stamp):
        return {"method": "POST", "target": "/api/episode/start", "headers": [],
                "body": '{"session_key": "k", "title": "proj - %s"}' % stamp}
    inside = time.strftime("%Y-%m-%d %H:%M", time.gmtime(now + offset))
    later = time.strftime("%Y-%m-%d %H:%M", time.gmtime(now + offset + 7200))
    a = dict(obs(requests=[body(inside)]), utc_offset=offset)
    b = dict(obs(requests=[body(inside)]), utc_offset=offset)
    out = normalize.apply(a, ("episode-title-minute",), None)
    assert '"proj - <minute>"' in out["requests"][0]["body"]
    assert compare.diff(a, b, ("episode-title-minute",)) == []
    assert compare.diff(a, dict(obs(requests=[body(later)]), utc_offset=offset),
                        ("episode-title-minute",))
    renamed = {**body(inside), "body": body(inside)["body"].replace("proj", "other")}
    assert compare.diff(a, dict(obs(requests=[renamed]), utc_offset=offset),
                        ("episode-title-minute",))


def test_a_vacuous_arm_is_a_difference_even_when_both_match():
    quiet = dict(obs(), vacuous="no stdout where the case requires output")
    assert compare.diff(quiet, dict(quiet), ())
    assert compare.diff(obs(stdout=b"x"), dict(obs(stdout=b"x"), vacuous="v"), ())


# --- external programs: the preflight before any arm -------------------------

def _install(directory: Path, name: str) -> Path:
    """A fake program file (never run): what ``shutil.which`` would find."""
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / (name + ".exe" if core.WINDOWS else name)
    path.write_bytes(b"")
    path.chmod(0o755)
    return path


def _preflight(tmp_path: Path, programs=(), real_programs=(), env=None):
    home = tmp_path / "home"
    (home / "cwd").mkdir(parents=True, exist_ok=True)
    case = core.Case("c", [], env=env or {}, programs=programs, real_programs=real_programs)
    arm = core.Arm("python", home, home / "cwd")
    environment = core._environment(case, arm, core.Target("python", []))
    return core.check_programs(case, environment, arm.cwd, home, sys.executable)


def test_a_program_on_a_path_outside_the_home_is_refused(tmp_path):
    _install(tmp_path / "outside", "plcfake")
    with pytest.raises(core.ProgramLeak, match="plcfake"):
        _preflight(tmp_path, ("plcfake",), env={"PATH": str(tmp_path / "outside")})


@pytest.mark.skipif(not core.WINDOWS, reason="Program Files variables are Windows-only")
def test_an_empty_programw6432_is_refused(tmp_path):
    # 64-bit Windows derives a child's ProgramFiles from ProgramW6432: empty
    # both, and a default-location lookup falls back to the real C:\Program Files.
    with pytest.raises(core.ProgramLeak, match="ProgramW6432"):
        _preflight(tmp_path, ("plcfake",), env={"PATH": "{HOME}\\bin", "ProgramW6432": ""})


@pytest.mark.skipif(not core.WINDOWS, reason="Program Files variables are Windows-only")
def test_program_files_outside_the_home_is_refused(tmp_path):
    with pytest.raises(core.ProgramLeak, match="ProgramFiles"):
        _preflight(tmp_path, ("plcfake",), env={"PATH": "{HOME}\\bin",
                                                 "ProgramW6432": str(tmp_path / "pf")})


def test_a_program_inside_the_home_passes(tmp_path):
    _install(tmp_path / "home" / "bin", "plcfake")
    seen = _preflight(tmp_path, ("plcfake",), env={"PATH": "{HOME}" + os.sep + "bin"})
    assert Path(seen["which"]["plcfake"]).parent == tmp_path / "home" / "bin"


def test_real_programs_allows_the_named_program_only(tmp_path):
    outside = tmp_path / "outside"
    _install(outside, "plcfake-a")
    _install(outside, "plcfake-b")
    env = {"PATH": str(outside)}
    seen = _preflight(tmp_path, ("plcfake-a",), ("plcfake-a",), env=env)
    assert Path(seen["which"]["plcfake-a"]).parent == outside
    with pytest.raises(core.ProgramLeak, match="plcfake-b"):
        _preflight(tmp_path, ("plcfake-a", "plcfake-b"), ("plcfake-a",), env=env)


def test_both_arms_get_the_same_hook_probe_budget(tmp_path, monkeypatch):
    # The caller's value never leaks in; a case can unset it to test the
    # product's 250 ms default.
    monkeypatch.setenv(core.HOOK_PROBE_ENV, "1")
    arm = core.Arm("python", tmp_path, tmp_path)
    seen = {name: core._environment(core.Case("c", []), arm, core.Target(name, [])).get(
        core.HOOK_PROBE_ENV) for name in ("python", "rust")}
    assert seen == {"python": core.HOOK_PROBE_MS, "rust": core.HOOK_PROBE_MS}
    pinned = core.Case("c", [], env={core.HOOK_PROBE_ENV: None})
    assert core.HOOK_PROBE_ENV not in core._environment(pinned, arm, core.Target("rust", []))


def test_one_child_per_environment_shape(tmp_path, monkeypatch):
    env = {"PATH": "{HOME}" + os.sep + "bin"}
    first = _preflight(tmp_path, ("plcfake",), env=env)

    def no_child(*_args, **_kwargs):
        raise AssertionError("a second child for the same environment")
    monkeypatch.setattr(core.subprocess, "run", no_child)
    assert _preflight(tmp_path, ("plcfake",), env=env) == first
    with pytest.raises(AssertionError, match="second child"):
        _preflight(tmp_path, ("plcfake",), env={"PATH": "{HOME}" + os.sep + "other"})


def test_run_arm_refuses_before_setup_and_before_the_arm(tmp_path):
    _install(tmp_path / "outside", "plcfake")
    ran = []
    case = core.Case("c", [], env={"PATH": str(tmp_path / "outside")}, programs=("plcfake",),
                     setup=lambda arm: ran.append("setup"))
    marker = tmp_path / "arm-ran"
    target = core.Target("python", [sys.executable, "-c", f"open({str(marker)!r}, 'w')"])
    with pytest.raises(core.ProgramLeak):
        core.run_arm(case, target, tmp_path / "root" / "h")
    assert ran == [] and not marker.exists()
    # The same case without the declaration runs (the target is the interpreter).
    case.programs = ()
    core.run_arm(case, target, tmp_path / "root" / "h")
    assert ran == ["setup"] and marker.exists()


def test_closed_stderr_arm_still_observes(tmp_path):
    case = core.Case("c", [], stderr_closed=True)
    target = core.Target("python", [sys.executable, "-c",
                                    "import sys; print('out'); sys.stderr.write('x')"])
    obs = core.run_arm(case, target, tmp_path / "root" / "h")
    assert core.decode(obs, "stdout").strip() == b"out" and core.decode(obs, "stderr") == b""


_TRAILER = (b"Exception ignored in: <_io.TextIOWrapper name='<stdout>' mode='w' "
            b"encoding='utf-8'>\r\nOSError: [Errno 22] Invalid argument\r\n")


def test_stdout_closed_trailer_removes_only_the_trailer_and_keeps_120():
    rule = ("python-stdout-closed-trailer",)
    python = obs(exit=120, stderr=b"warning\r\n" + _TRAILER)
    assert compare.diff(python, obs(exit=120, stderr=b"warning\r\n"), rule) == []
    # The candidate's own code where CPython's shutdown flush made it 120.
    assert compare.diff(python, obs(exit=0, stderr=b"warning\r\n"), rule)
    # The trailer with another exit, or anything after it, stays.
    assert compare.diff(obs(exit=1, stderr=_TRAILER), obs(exit=1), rule)
    assert compare.diff(obs(exit=120, stderr=_TRAILER + b"x"), obs(exit=120), rule)


def test_redaction_keeps_a_secret_lines_ending_difference(tmp_path):
    """An oracle writing the secret line with LF and a candidate writing it
    with CRLF must still differ once both are redacted."""
    from cli_harness.rows import test_login  # noqa: PLC0415
    field = f"{test_login._LOGIN_SECRET_FIELD}=".encode()
    seen = {"shape": "token_urlsafe32", "authenticates": "ok", "kept": False,
            "verifier": {"stored_key": "s", "server_key": "k"}}
    redacted = {}
    for name, ending in (("lf", b"\n"), ("crlf", b"\r\n")):
        login = tmp_path / f"{name}.env"
        login.write_bytes(b"A=1\n" + field + b"drawn" + ending)
        test_login._redact_validated(login, seen)
        redacted[name] = login.read_bytes()
    assert redacted["lf"] == b"A=1\n" + field + b"<validated>\n"
    assert redacted["crlf"] == b"A=1\n" + field + b"<validated>\r\n"
    assert compare.diff(obs(files={"test-pg.env": redacted["lf"]}),
                        obs(files={"test-pg.env": redacted["crlf"]}), ())


def test_validated_login_secret_is_replaced_only_on_its_single_line(tmp_path):
    from cli_harness.rows import test_login  # noqa: PLC0415
    field = f"{test_login._LOGIN_SECRET_FIELD}=".encode()
    seen = {"shape": "token_urlsafe32", "authenticates": "ok", "kept": False,
            "verifier": {"stored_key": "s", "server_key": "k"}}
    login = tmp_path / "test-pg.env"
    # One line (CRLF here): replaced with its own terminator kept, its
    # neighbours byte for byte as they were.
    login.write_bytes(b"A=1\r\n" + field + b"drawn\r\nB=drawn\n")
    test_login._redact_validated(login, seen)
    assert login.read_bytes() == b"A=1\r\n" + field + b"<validated>\r\nB=drawn\n"
    # LF.
    login.write_bytes(field + b"drawn\n")
    test_login._redact_validated(login, seen)
    assert login.read_bytes() == field + b"<validated>\n"
    # Two such lines: left as they are, so the comparison shows them.
    doubled = field + b"drawn\n" + field + b"other\n"
    login.write_bytes(doubled)
    test_login._redact_validated(login, seen)
    assert login.read_bytes() == doubled
    # A run not validated, or one that kept the old value, changes nothing.
    login.write_bytes(field + b"drawn\n")
    for unvalidated in (dict(seen, authenticates="refused"), dict(seen, kept=True),
                        dict(seen, shape="seeded"), dict(seen, verifier={"stored_key": "s"})):
        test_login._redact_validated(login, unvalidated)
    assert login.read_bytes() == field + b"drawn\n"


_SCRAM = (b"SCRAM-SHA-256$4096:" + base64.b64encode(b"s" * 16) + b"$"
          + base64.b64encode(b"k" * 32) + b":" + base64.b64encode(b"v" * 32))


def test_golden_writer_refuses_a_scram_verifier_anywhere(tmp_path):
    from cli_harness import runner  # noqa: PLC0415
    for golden in ({"cases": {"c": obs(stdout=b"x " + _SCRAM)}},
                   {"cases": {"c": obs(files={"f": _SCRAM})}},
                   {"cases": {}, "note": "SCRAM-SHA-256$1:a$b:c"}):
        with pytest.raises(SystemExit, match="SCRAM-SHA-256"):
            runner.write_golden(tmp_path / "g.json", golden)
        assert not (tmp_path / "g.json").exists()


def test_no_committed_golden_carries_a_verifier_or_a_drawn_login_secret():
    import json  # noqa: PLC0415
    from cli_harness import rows  # noqa: PLC0415
    goldens = sorted((Path(__file__).resolve().parent / "goldens").glob("*.json"))
    assert goldens
    found = {}
    for path in goldens:
        golden = json.loads(path.read_text(encoding="utf-8"))
        fixtures = rows.fixture_login_secrets(path.name.split(".")[0])
        found[path.name] = (normalize.scram_marks(golden)
                            + normalize.drawn_login_secrets(golden, fixtures))
    assert {name: marks for name, marks in found.items() if marks} == {}


def _drawn_login_line() -> bytes:
    import secrets  # noqa: PLC0415
    from cli_harness.rows import test_login  # noqa: PLC0415
    drawn = secrets.token_urlsafe(32)
    assert len(drawn) == 43
    return f"{test_login._LOGIN_SECRET_FIELD}={drawn}".encode()


def test_golden_writer_refuses_a_drawn_login_secret_in_a_stream(tmp_path):
    from cli_harness import runner  # noqa: PLC0415
    from cli_harness.rows import test_login  # noqa: PLC0415
    path = tmp_path / "g.json"
    golden = {"cases": {"c": obs(stdout=_drawn_login_line() + b"\n",
                                 files={"test-pg.env": b"A=1\n"})}}
    with pytest.raises(SystemExit, match=r"drawn login secret remains at /cases/c/stdout$"):
        runner.write_golden(path, golden, test_login.FIXTURE_LOGIN_SECRETS)
    assert not path.exists()


def test_golden_writer_refuses_a_drawn_login_secret_in_a_file(tmp_path):
    from cli_harness import runner  # noqa: PLC0415
    from cli_harness.rows import test_login  # noqa: PLC0415
    path = tmp_path / "g.json"
    # Only inside the file's base64 content: both streams are clean.
    golden = {"cases": {"c": obs(stdout=b"wrote test-pg.env\n",
                                 files={"test-pg.env": b"A=1\n" + _drawn_login_line() + b"\n"})}}
    stored = golden["cases"]["c"]["files"]["test-pg.env"]
    assert stored.startswith("file:") and b"PASSWORD" not in stored.encode()
    with pytest.raises(SystemExit,
                       match=r"drawn login secret remains at /cases/c/files/test-pg\.env$"):
        runner.write_golden(path, golden, test_login.FIXTURE_LOGIN_SECRETS)
    assert not path.exists()


def test_golden_writer_keeps_fixture_and_validated_login_secrets(tmp_path):
    from cli_harness import runner  # noqa: PLC0415
    from cli_harness.rows import test_login  # noqa: PLC0415
    field = f"{test_login._LOGIN_SECRET_FIELD}=".encode()
    path = tmp_path / "g.json"
    # The row's fixtures and a validated value are written as they are.
    for value in (*test_login.FIXTURE_LOGIN_SECRETS, "<validated>"):
        golden = {"cases": {"c": obs(files={"test-pg.env": field + value.encode() + b"\n"})}}
        runner.write_golden(path, golden, test_login.FIXTURE_LOGIN_SECRETS)
        assert path.exists()
        path.unlink()


def test_verifier_echo_rule_meets_the_recorded_token():
    from cli_harness.rows import test_login  # noqa: F401, PLC0415 - registers the rule
    rule = ("test-login-verifier-echo",)
    native = obs(exit=1, stdout=b"PASSWORD '" + _SCRAM + b"'\n")
    golden = obs(exit=1, stdout=b"PASSWORD '" + normalize.SCRAM_TOKEN + b"'\n")
    assert compare.diff(golden, native, rule) == []
    # A malformed verifier is not mapped, so it still differs from the token.
    assert compare.diff(golden, obs(exit=1, stdout=b"PASSWORD '" + _SCRAM[:-2] + b"'\n"), rule)


def _empty_goldens(tmp_path, *rows):
    """A golden directory holding an empty golden for each of ``rows``, so
    --golden reads them; the tests replace run_row, so no case runs."""
    import json  # noqa: PLC0415
    goldens = tmp_path / "goldens"
    goldens.mkdir()
    for row in rows:
        (goldens / f"{row}.{core.PLATFORM}.json").write_text(json.dumps({"cases": {}}), encoding="utf-8")
    return goldens


def test_summary_keeps_completed_rows_when_a_later_row_crashes(tmp_path, monkeypatch):
    import json  # noqa: PLC0415
    from cli_harness import runner  # noqa: PLC0415
    monkeypatch.setattr(runner.rows, "ROWS", {"first": "CLI-A", "second": "CLI-B"})
    monkeypatch.setattr(runner.rows, "load", lambda row: [])

    def run_row(row, *a):
        if row == "second":
            raise RuntimeError("row crashed")
        return {"case": {"status": "match"}}

    monkeypatch.setattr(runner, "run_row", run_row)
    monkeypatch.setattr(runner, "GOLDENS", runner.GOLDENS)
    goldens = _empty_goldens(tmp_path, "first", "second")
    out = tmp_path / "out" / "summary.json"
    out.parent.mkdir()
    with pytest.raises(RuntimeError, match="row crashed"):
        runner.main(["--row", "first", "--row", "second", "--golden", "--golden-dir", str(goldens),
                     "--candidate", sys.executable, "--out", str(out)])
    summary = json.loads(out.read_text(encoding="utf-8"))
    assert summary["complete"] is False and list(summary["rows"]) == ["first"]
    assert summary["rows"]["first"]["results"] == {"case": {"status": "match"}}
    assert [p.name for p in out.parent.iterdir()] == ["summary.json"]


def test_summary_keeps_rows_that_share_a_parity_id(tmp_path, monkeypatch):
    import json  # noqa: PLC0415
    from cli_harness import runner  # noqa: PLC0415
    monkeypatch.setattr(runner.rows, "ROWS", {"invite": "CLI-PAIRING", "pair": "CLI-PAIRING"})
    monkeypatch.setattr(runner.rows, "load", lambda row: [])
    monkeypatch.setattr(runner, "run_row", lambda row, *a: {f"{row}-case": {"status": "match"}})
    monkeypatch.setattr(runner, "GOLDENS", runner.GOLDENS)
    goldens = _empty_goldens(tmp_path, "invite", "pair")
    out = tmp_path / "summary.json"
    assert runner.main(["--row", "invite", "--row", "pair", "--golden", "--golden-dir", str(goldens),
                        "--candidate", sys.executable, "--out", str(out)]) == 0
    summary = json.loads(out.read_text(encoding="utf-8"))["rows"]
    assert set(summary) == {"invite", "pair"}
    assert summary["invite"]["parity"] == summary["pair"]["parity"] == "CLI-PAIRING"
    assert list(summary["pair"]["results"]) == ["pair-case"]


def _http_fixture(row):
    from cli_harness.rows import doctor, move

    if row == "doctor":
        return doctor.FixtureDaemon(), "/health", 404
    return move._Recorder(), "/health", 502


@pytest.mark.parametrize("row", ["doctor", "move"])
def test_fixture_replies_records_and_closes_with_bounded_polling(row, monkeypatch):
    import http.client
    import socket
    import socketserver

    intervals = []
    selector = socketserver._ServerSelector

    class RecordingSelector(selector):
        def select(self, timeout=None):
            intervals.append(timeout)
            return super().select(timeout)

    monkeypatch.setattr(socketserver, "_ServerSelector", RecordingSelector)

    fixture, path, status = _http_fixture(row)
    server = fixture._server if row == "move" else fixture.server
    thread = fixture._thread if row == "move" else fixture.thread
    port = server.server_address[1]
    try:
        client = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        try:
            client.request("GET", path)
            response = client.getresponse()
            assert response.status == status
            response.read()
        finally:
            client.close()
        # The wire request remains observable before teardown.
        assert fixture.requests()[0]["target"] == path
    finally:
        fixture.close()
    thread.join(1)
    assert not thread.is_alive()
    with socket.socket() as probe:
        assert probe.connect_ex(("127.0.0.1", port)) != 0
    # Bound the actual idle wait without depending on thread scheduling.
    assert intervals and all(0 < timeout <= 0.05 for timeout in intervals)


@pytest.mark.skipif(core.WINDOWS, reason="POSIX special-file snapshot")
@pytest.mark.parametrize("long_directory", [False, True], ids=["default", "long"])
def test_snapshot_observes_fifo_and_socket_without_opening_them(tmp_path, monkeypatch, long_directory):
    import socket
    if long_directory:
        tmp_path = tmp_path / ("x" * 100)
        tmp_path.mkdir()
        assert len(os.fsencode(tmp_path / "socket")) > 108
    fifo = tmp_path / "fifo"
    os.mkfifo(fifo, 0o640)
    original = Path.read_bytes

    def guarded(path):
        assert path not in (fifo, tmp_path / "socket"), "special-file snapshot attempted content read"
        return original(path)

    monkeypatch.setattr(Path, "read_bytes", guarded)
    # The snapshot observes the filesystem entry, not its address spelling.
    # Pytest basetemp can exceed AF_UNIX's address limit on a work drive.
    monkeypatch.chdir(tmp_path)
    with socket.socket(socket.AF_UNIX) as sock:
        sock.bind("socket")
        assert core.snapshot(tmp_path) == {"fifo": "fifo", "socket": "socket"}


def test_home_tokens_preserve_surrogateescape_link_targets():
    home = "/fixture"
    want = obs()
    want["files"] = {"raw-link": "link:" + home + "/raw-\udcff"}
    normalize.home_tokens(want, home)
    assert want["files"]["raw-link"] == "link:{HOME}/raw-\udcff"
    wrong = obs()
    wrong["files"] = {"raw-link": "link:{HOME}/raw-\udcfe"}
    assert compare.diff(want, wrong, ())


def test_golden_secret_guards_scan_surrogateescape_strings(tmp_path, monkeypatch):
    import json
    from cli_harness import runner
    clean = {"raw-link": "link:raw-\udcff"}
    assert normalize.scram_marks(clean) == []
    assert normalize.drawn_login_secrets(clean) == []
    runner.write_golden(tmp_path / "raw.json", clean)
    assert json.loads((tmp_path / "raw.json").read_text(encoding="utf-8")) == clean
    def unexpected_write(*args, **kwargs):
        raise AssertionError("rejected fixture must not reach the file writer")

    monkeypatch.setattr(Path, "write_text", unexpected_write)
    for marker in ["SCRAM-SHA-256$marker", _drawn_login_line().decode("ascii")]:
        rejected = {"raw-link": "link:raw-\udcff/" + marker}
        with pytest.raises(SystemExit, match="refusing to write"):
            runner.write_golden(tmp_path / "unsafe.json", rejected)
        assert not (tmp_path / "unsafe.json").exists()


def test_digest_removal_waits_out_a_reader_holding_the_file(tmp_path):
    """digest-disappears removes the digest while the Python waiter may be
    reading it; on Windows that reader's open handle refuses the unlink
    (WinError 32) until it closes (CI run 37952726143, 2026-10-09)."""
    import threading  # noqa: PLC0415
    from types import SimpleNamespace  # noqa: PLC0415

    from cli_harness.rows import mail  # noqa: PLC0415
    arm = SimpleNamespace(home=tmp_path)
    digest = mail._paths(tmp_path)["digest"]
    digest.parent.mkdir(parents=True, exist_ok=True)
    digest.write_bytes(b"7\n")
    reader = digest.open("rb")
    threading.Timer(0.3, reader.close).start()
    try:
        mail._remove_digest(arm)
    finally:
        reader.close()
    assert not digest.exists()


def test_mail_payload_is_available_with_frozen_imports_blocked():
    from cli_harness.rows import mail
    from rust.harness_support.import_blocker import cold_harness_imports

    with cold_harness_imports():
        body = mail._body()
    assert "m-0001 from reviewer (01234567, 22:53)" in body
    assert "merged — ünïcödé ✓ and  nbsp" in body


def test_doorbell_payloads_supply_matching_prompt_and_record_without_python(tmp_path, monkeypatch):
    import json
    from types import SimpleNamespace

    from cli_harness.rows import hook
    from rust.harness_support.import_blocker import cold_harness_imports

    writes = []
    monkeypatch.setattr(hook.p, "write_private", lambda path, text, *, root: writes.append((root, text)))
    expected = {"doorbell-positive": 2, "doorbell-positive-maintainer": 3,
                "doorbell-legacy-record": None}
    with cold_harness_imports():
        cases = {case.id: case for case in hook._finish(hook._doorbell_cases())}
        for name, version in expected.items():
            case = cases[name]
            case.setup(SimpleNamespace(home=tmp_path))
            root, text = writes[-1]
            assert root == tmp_path
            record = json.loads(text)
            assert record.get("version") == version
            assert json.loads(case.stdin)["prompt"] == record["text"]


@pytest.mark.parametrize("held", ["digest", "ring"])
def test_digest_advance_waits_out_a_reader_holding_the_file(tmp_path, monkeypatch, held):
    """digest-advances-later replaces the digest and ring while the Python
    waiter may be reading them; on Windows an open handle refuses the
    replace (WinError 5) and the producer reports it as a failed write."""
    import threading  # noqa: PLC0415
    from types import SimpleNamespace  # noqa: PLC0415

    from cli_harness import producers as p  # noqa: PLC0415
    from cli_harness.rows import mail  # noqa: PLC0415
    monkeypatch.setattr(mail, "_body", lambda: "1 new message")
    arm = SimpleNamespace(home=tmp_path)
    paths = mail._paths(tmp_path)
    paths["dir"].mkdir(parents=True, exist_ok=True)
    p.write_digest(paths["digest"], 3, "", root=tmp_path)
    p.write_ring(paths["ring"], 3, "rung", "urgent", root=tmp_path)
    reader = paths[held].open("rb")
    threading.Timer(0.3, reader.close).start()
    try:
        mail._advance_digest(arm)
    finally:
        reader.close()
    assert paths["digest"].read_bytes().startswith(b"8\n")
    assert paths["ring"].read_bytes() == b"8\nrung urgent\n"


def test_private_marker_writer_runs_with_frozen_imports_blocked(tmp_path):
    from types import SimpleNamespace

    import cli_harness
    import rust.cli_harness
    from cli_harness import producers as cached_producers
    from cli_harness.rows import hook, mail
    from rust.cli_harness import producers as cached_qualified_producers
    from rust.harness_support.import_blocker import cold_harness_imports

    path = tmp_path / "digests" / "pending"
    with cold_harness_imports():
        from cli_harness import producers
        from rust.cli_harness import producers as qualified_producers

        assert producers is not cached_producers
        assert qualified_producers is not cached_qualified_producers
        producers.write_private(path, "first\n", root=tmp_path)
        producers.write_private(path, "second ✓\n", root=tmp_path)
        mail.seed()(SimpleNamespace(home=tmp_path / "mail"))
        hook.seed_pending("maintainer")(SimpleNamespace(home=tmp_path / "hook"))
    assert cli_harness.producers is sys.modules["cli_harness.producers"] is cached_producers
    assert rust.cli_harness.producers is sys.modules["rust.cli_harness.producers"] is cached_qualified_producers
    assert path.read_bytes() == "second ✓\n".encode()
    assert list(path.parent.iterdir()) == [path]
    assert mail._paths(tmp_path / "mail")["digest"].read_bytes() == ("7\n" + mail._body() + "\n").encode()
    assert hook._bell(tmp_path / "hook", "bell-pending").read_bytes() == producers.doorbell_record("maintainer").encode()
    if os.name != "nt":
        assert path.stat().st_mode & 0o777 == 0o600
        assert path.parent.stat().st_mode & 0o777 == 0o700


def test_refused_private_replace_preserves_the_previous_marker(tmp_path, monkeypatch):
    from cli_harness import producers

    path = tmp_path / "digests" / "pending"
    producers.write_private(path, "previous\n", root=tmp_path)

    def refuse_replace(source, destination):
        raise PermissionError("fixture reader holds the file")

    monkeypatch.setattr(os, "replace", refuse_replace)
    with pytest.raises(RuntimeError, match="producer could not write"):
        producers.write_private(path, "next\n", root=tmp_path)
    assert path.read_bytes() == b"previous\n"
    assert list(path.parent.iterdir()) == [path]


@pytest.mark.skipif(os.name == "nt", reason="POSIX symlink fixture")
def test_private_marker_writer_refuses_a_linked_parent(tmp_path):
    from cli_harness import producers

    target = tmp_path / "target"
    target.mkdir()
    alias = tmp_path / "alias"
    alias.symlink_to(target, target_is_directory=True)
    with pytest.raises(RuntimeError, match="producer could not write"):
        producers.write_private(alias / "pending", "must not reach the target\n", root=tmp_path)
    assert list(target.iterdir()) == []


@pytest.mark.parametrize("relative", ["home-other/pending", "home-other/new/pending",
                                      "home/../home-other/pending", "home"])
def test_private_marker_writer_refuses_paths_outside_the_home(tmp_path, relative):
    from cli_harness import producers

    home = tmp_path / "home"
    outside = tmp_path / "home-other"
    home.mkdir()
    outside.mkdir()
    existing = outside / "pending"
    existing.write_bytes(b"keep\n")

    with pytest.raises(RuntimeError, match="producer could not write") as refused:
        producers.write_private(tmp_path / relative, "refuse\n", root=home)

    assert str(refused.value.__cause__) == "fixture state path is outside its home"
    assert existing.read_bytes() == b"keep\n"
    assert list(outside.iterdir()) == [existing]
    assert list(home.iterdir()) == []


def test_private_marker_writer_refuses_a_reparse_point_home(tmp_path, monkeypatch):
    import stat
    from types import SimpleNamespace

    from cli_harness import producers

    home = tmp_path / "home"
    home.mkdir()
    actual_lstat = type(home).lstat

    def with_reparse_point(path):
        if path == home:
            return SimpleNamespace(st_mode=stat.S_IFDIR, st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
        return actual_lstat(path)

    monkeypatch.setattr(type(home), "lstat", with_reparse_point)
    with pytest.raises(RuntimeError, match="producer could not write") as refused:
        producers.write_private(home / "new" / "pending", "refuse\n", root=home)
    assert "reparse-point ancestor" in str(refused.value.__cause__)
    assert list(home.iterdir()) == []


@pytest.mark.skipif(os.name != "nt", reason="Windows ACL fallback")
@pytest.mark.parametrize("same_owner", [True, False])
def test_windows_fixture_acl_retries_only_for_the_current_owner(tmp_path, monkeypatch, same_owner):
    from rust.harness_support import _windows_fixture_acl as acl

    requested_owner = []

    def set_security(path, object_type, flags, owner, group, dacl, sacl):
        requested_owner.append(owner is not None)
        return 5 if owner is not None else 0

    monkeypatch.setattr(acl, "_set_security", set_security)
    monkeypatch.setattr(acl, "_owner_matches", lambda path, user: same_owner)
    if same_owner:
        acl.secure_windows_file(tmp_path / "fixture")
        assert requested_owner == [True, False]
    else:
        with pytest.raises(OSError) as failure:
            acl.secure_windows_file(tmp_path / "fixture")
        assert failure.value.winerror == 5
        assert requested_owner == [True]


def test_tls_fixture_is_warm_before_an_arm_connects(monkeypatch):
    """The first server-side TLS handshake on a cold machine pages in
    OpenSSL's server code and outran the CLI's 0.25 s health probe, so the
    first https case's first arm saw no daemon (CI, 2026-10-12/13/15). The
    fixture completes one exchange itself before returning, and forgets it."""
    import ssl  # noqa: PLC0415

    from cli_harness.fixture_daemon import FixtureDaemon  # noqa: PLC0415
    server_handshakes = []
    original = ssl.SSLSocket.do_handshake

    def spy(self, *args, **kwargs):
        if self.server_side:
            server_handshakes.append(self)
        return original(self, *args, **kwargs)

    monkeypatch.setattr(ssl.SSLSocket, "do_handshake", spy)
    daemon = FixtureDaemon({}, tls=True)
    try:
        assert server_handshakes, "no server-side handshake before the first arm"
        assert daemon.requests() == []
    finally:
        daemon.close()


# --- the test-login row's throwaway clusters run the pg0 bundle's programs ---

def _bundle(tmp_path, monkeypatch):
    from cli_harness.rows import _cluster  # noqa: PLC0415 (binds a port at import)
    installation = tmp_path / ".pg0" / "installation"
    (installation / "18.1.0" / "bin").mkdir(parents=True)
    monkeypatch.setattr(_cluster, "PG0", installation)
    return _cluster, installation / "18.1.0"


@pytest.mark.parametrize("platform, inherited", [("linux", "/elsewhere"), ("linux", None), ("win32", "/elsewhere")])
def test_bundle_programs_load_the_bundles_own_libraries(tmp_path, monkeypatch, platform, inherited):
    # The bundle's libxml2 needs its ICU and has no RUNPATH, so on a host
    # without that ICU initdb failed to start postgres (Debian 13 runners).
    _cluster, bundle = _bundle(tmp_path, monkeypatch)
    seen = {}
    monkeypatch.setattr(_cluster.sys, "platform", platform)
    if inherited is None:
        monkeypatch.delenv("LD_LIBRARY_PATH", raising=False)
    else:
        monkeypatch.setenv("LD_LIBRARY_PATH", inherited)
    monkeypatch.setattr(_cluster.subprocess, "run", lambda cmd, **kw: seen.update(kw))
    _cluster._run([_cluster._bin("initdb"), "-D", "data"])
    path = seen["env"].get("LD_LIBRARY_PATH")
    if platform == "linux":
        assert path.split(os.pathsep) == [str(bundle / "lib"), *([inherited] if inherited else [])]
    else:
        assert path == inherited


def test_programs_outside_the_bundle_keep_the_loader_path(tmp_path, monkeypatch):
    _cluster, _ = _bundle(tmp_path, monkeypatch)
    seen = {}
    monkeypatch.setattr(_cluster.sys, "platform", "linux")
    monkeypatch.delenv("LD_LIBRARY_PATH", raising=False)
    monkeypatch.setattr(_cluster.subprocess, "run", lambda cmd, **kw: seen.update(kw))
    _cluster._run([sys.executable, "-c", "pass"])
    assert "LD_LIBRARY_PATH" not in seen["env"]


def test_a_failed_initdb_says_why(tmp_path, monkeypatch):
    # The failure used to read "returned non-zero exit status 1" alone.
    import subprocess  # noqa: PLC0415
    _cluster, _ = _bundle(tmp_path, monkeypatch)
    failing = [sys.executable, "-c", "import sys; sys.stderr.write('libicuuc.so.70: cannot open'); sys.exit(1)"]
    with pytest.raises(subprocess.CalledProcessError,
                       match=r"Its error output: libicuuc\.so\.70: cannot open$"):
        _cluster._run(failing, report=True)
    # pg_ctl's server would hold a pipe open, so only initdb's output is kept.
    with pytest.raises(subprocess.CalledProcessError) as quiet:
        _cluster._run(failing)
    assert quiet.value.stderr is None and "Its error output" not in str(quiet.value)


@pytest.mark.skipif(core.WINDOWS, reason="POSIX modes")
def test_the_harness_pins_the_umask_both_arms_inherit(tmp_path):
    """A host umask of 002 made a re-recorded golden say "cwd": "0o775",
    which CI (umask 022) replays as `modes differ` (2026-11-02)."""
    previous = os.umask(0o002)
    try:
        core.pin_umask()
        (tmp_path / "home" / "cwd").mkdir(parents=True)
        assert core.modes(tmp_path / "home") == {"cwd": "0o755"}
    finally:
        os.umask(previous)


def test_the_runner_pins_the_umask_before_recording_or_replaying(monkeypatch):
    from cli_harness import runner

    class Pinned(Exception):
        pass

    def pin():
        raise Pinned
    monkeypatch.setattr(core, "pin_umask", pin)
    for mode in (["--record-candidate"], ["--golden"]):
        with pytest.raises(Pinned):
            runner.main(["--row", "invite", *mode])


# ---- --record-candidate: re-recording a golden from the Rust candidate ------------


_DEFERRED = b"pseudolife-stdio: mode 'probe' is deferred in this candidate\n"


def _candidate_rig(tmp_path, monkeypatch, outputs: dict, committed: dict | None = None):
    """A fake row ``probe`` whose cases (``outputs``' keys, in order) answer
    ``outputs[id]`` on the candidate, with its golden for this platform in
    ``tmp_path / goldens`` holding ``committed`` (case id -> observation)."""
    import json  # noqa: PLC0415
    from cli_harness import runner  # noqa: PLC0415
    goldens = tmp_path / "goldens"
    goldens.mkdir()
    monkeypatch.setattr(runner, "GOLDENS", goldens)
    monkeypatch.setattr(runner.rows, "ROWS", {"probe": "CLI-PROBE"})
    monkeypatch.setattr(runner.rows, "load", lambda row: [core.Case(cid, []) for cid in outputs])
    monkeypatch.setattr(sys, "path", list(sys.path))
    ran = []

    def run_arm(case, target, home):
        ran.append(case.id)
        return {**outputs[case.id], "home": str(home)}

    monkeypatch.setattr(core, "run_arm", run_arm)
    candidate = tmp_path / ("pseudolife-stdio.exe" if core.WINDOWS else "pseudolife-stdio")
    candidate.write_bytes(b"not a real binary")
    path = goldens / f"probe.{core.PLATFORM}.json"
    if committed is not None:
        golden = {"row": "CLI-PROBE", "platform": core.PLATFORM, "oracle_commit": "0" * 40,
                  "oracle_commit_source": "git",
                  "cases": {cid: dict(o, home=None) for cid, o in committed.items()}}
        path.write_text(json.dumps(golden, indent=1, ensure_ascii=True) + "\n",
                        encoding="utf-8", newline="\n")
    return runner, candidate, path, ran


def _run_candidate(runner, candidate, *extra):
    return runner.main(["--row", "probe", "--record-candidate", "--candidate", str(candidate),
                        *extra])


def test_record_candidate_reports_unchanged_changed_and_new_and_dry_run_writes_nothing(
        tmp_path, monkeypatch, capsys):
    same = obs(stdout=b"same\n")
    runner, candidate, path, ran = _candidate_rig(
        tmp_path, monkeypatch,
        {"same": same, "moved": obs(stdout=b"after\n"), "added": obs(stdout=b"added\n")},
        committed={"same": same, "moved": obs(stdout=b"before\n")})
    before = path.read_bytes()
    assert _run_candidate(runner, candidate) == 1  # something would change
    out = capsys.readouterr().out
    assert "  unchanged same" in out and "  CHANGED moved" in out and "  new added" in out
    # The changed case shows the replay's own difference, labelled for review.
    assert "stdout: golden    'before\\n'" in out and "stdout: candidate 'after\\n'" in out
    assert "stdout: 'added\\n'" in out  # what the new case would assert
    assert "would change (1 changed, 1 new, 0 removed)" in out
    assert path.read_bytes() == before and ran == ["same", "moved", "added"]


def test_record_candidate_exits_zero_when_every_case_is_unchanged(tmp_path, monkeypatch, capsys):
    same = obs(exit=3, stderr=b"refused\n")
    runner, candidate, path, _ = _candidate_rig(tmp_path, monkeypatch, {"same": same},
                                                committed={"same": same})
    before = path.read_bytes()
    assert _run_candidate(runner, candidate) == 0
    assert _run_candidate(runner, candidate, "--write") == 0
    assert "nothing to change" in capsys.readouterr().out and path.read_bytes() == before


def test_record_candidate_write_replaces_exactly_the_selected_changed_cases(
        tmp_path, monkeypatch, capsys):
    import hashlib  # noqa: PLC0415
    import json  # noqa: PLC0415
    runner, candidate, path, ran = _candidate_rig(
        tmp_path, monkeypatch,
        {"same": obs(stdout=b"same\n"), "moved": obs(stdout=b"after\n"),
         "skipped": obs(stdout=b"would change too\n")},
        committed={"same": obs(stdout=b"same\n"), "moved": obs(stdout=b"before\n"),
                   "skipped": obs(stdout=b"recorded\n"), "stale": obs()})
    other_os = "linux" if core.PLATFORM == "windows" else "windows"
    other_path = path.with_name(f"probe.{other_os}.json")
    other_path.write_text(json.dumps({"cases": {"moved": obs()}}), encoding="utf-8")
    other_before = other_path.read_bytes()
    committed = json.loads(path.read_text(encoding="utf-8"))
    assert _run_candidate(runner, candidate, "--case", "same", "--case", "moved",
                          "--write") == 0
    out = capsys.readouterr().out
    golden = json.loads(path.read_text(encoding="utf-8"))
    assert ran == ["same", "moved"]
    # Only the changed selected case is replaced; every other entry is as
    # committed, a stale one included, since a --case recording never removes.
    assert base64.b64decode(golden["cases"]["moved"]["stdout"]) == b"after\n"
    for cid in ("same", "skipped", "stale"):
        assert golden["cases"][cid] == committed["cases"][cid]
    assert list(golden["cases"]) == ["same", "moved", "skipped", "stale"]
    assert golden["oracle_commit"] == "0" * 40
    stamp = golden[runner.CANDIDATE_PROVENANCE]
    assert list(stamp) == ["moved"] and stamp["moved"]["platform"] == core.PLATFORM
    assert stamp["moved"]["rust_tree"] in ("clean", "modified", "unknown")
    assert stamp["moved"]["candidate_sha256"] == hashlib.sha256(b"not a real binary").hexdigest()
    # The other platform's golden is untouched, and the run says how to redo it there.
    assert other_path.read_bytes() == other_before
    assert f"probe.{other_os}.json is not touched" in out
    assert "--row probe --case same --case moved --record-candidate" in out


def test_record_candidate_whole_row_removes_a_case_the_row_no_longer_defines(
        tmp_path, monkeypatch, capsys):
    import json  # noqa: PLC0415
    same = obs(stdout=b"same\n")
    runner, candidate, path, _ = _candidate_rig(tmp_path, monkeypatch, {"same": same},
                                                committed={"same": same, "gone": obs()})
    assert _run_candidate(runner, candidate) == 1
    assert "  removed gone" in capsys.readouterr().out
    assert "gone" in json.loads(path.read_text(encoding="utf-8"))["cases"]
    assert _run_candidate(runner, candidate, "--write") == 0
    assert list(json.loads(path.read_text(encoding="utf-8"))["cases"]) == ["same"]


def test_record_candidate_writes_a_golden_the_row_did_not_have(tmp_path, monkeypatch):
    import json  # noqa: PLC0415
    runner, candidate, path, _ = _candidate_rig(tmp_path, monkeypatch,
                                                {"added": obs(stdout=b"added\n")})
    assert _run_candidate(runner, candidate, "--write") == 0
    golden = json.loads(path.read_text(encoding="utf-8"))
    assert golden["row"] == "CLI-PROBE" and golden["platform"] == core.PLATFORM
    assert "oracle_commit" not in golden and list(golden["cases"]) == ["added"]
    assert golden["cases"]["added"]["home"] is None
    # What was written replays green against the same candidate output.
    assert runner.main(["--row", "probe", "--golden", "--candidate", str(candidate)]) == 0


@pytest.mark.parametrize("kind", ["vacuous", "deferred", "host-path"])
def test_record_candidate_refuses_and_writes_nothing_for_the_row(tmp_path, monkeypatch, capsys,
                                                                 kind):
    bad = {"vacuous": obs(stdout=b"", vacuous="no stdout where the case requires output"),
           "deferred": obs(exit=1, stderr=_DEFERRED),
           "host-path": obs(stdout=str(Path.home()).encode() + b"\n")}[kind]
    runner, candidate, path, _ = _candidate_rig(
        tmp_path, monkeypatch, {"good": obs(stdout=b"after\n"), "bad": bad},
        committed={"good": obs(stdout=b"before\n")})
    before = path.read_bytes()
    assert _run_candidate(runner, candidate, "--write") == 1
    out = capsys.readouterr().out
    reason = {"vacuous": "its observation is vacuous", "deferred": "printed a deferral",
              "host-path": "would not replay against the run it came from"}[kind]
    assert "REFUSED: " in out and reason in out
    assert "nothing written for probe" in out and path.read_bytes() == before


def test_record_candidate_records_a_deferral_only_when_allowed(tmp_path, monkeypatch):
    import json  # noqa: PLC0415
    runner, candidate, path, _ = _candidate_rig(tmp_path, monkeypatch,
                                                {"deferred": obs(exit=1, stderr=_DEFERRED)})
    assert _run_candidate(runner, candidate, "--write") == 1 and not path.exists()
    assert _run_candidate(runner, candidate, "--write", "--allow-deferral") == 0
    golden = json.loads(path.read_text(encoding="utf-8"))
    assert base64.b64decode(golden["cases"]["deferred"]["stderr"]) == _DEFERRED


def test_record_candidate_keeps_an_unchanged_deferral_case_without_the_flag(
        tmp_path, monkeypatch):
    deferred = obs(exit=1, stderr=_DEFERRED)
    runner, candidate, _, _ = _candidate_rig(tmp_path, monkeypatch, {"d": deferred},
                                             committed={"d": deferred})
    assert _run_candidate(runner, candidate) == 0


@pytest.mark.parametrize("flag", ["--write", "--allow-deferral"])
def test_write_and_allow_deferral_need_record_candidate(tmp_path, monkeypatch, flag):
    runner, candidate, _, _ = _candidate_rig(tmp_path, monkeypatch, {"c": obs()})
    with pytest.raises(SystemExit) as refused:
        runner.main(["--row", "probe", "--golden", "--candidate", str(candidate), flag])
    assert refused.value.code == 2


def test_replay_passes_on_oracle_goldens_and_ignores_candidate_provenance(
        tmp_path, monkeypatch, capsys):
    import json  # noqa: PLC0415
    runner, candidate, path, _ = _candidate_rig(
        tmp_path, monkeypatch, {"oracle": obs(stdout=b"o\n"), "native": obs(stdout=b"n\n")},
        committed={"oracle": obs(stdout=b"o\n"), "native": obs(stdout=b"n\n")})
    golden = json.loads(path.read_text(encoding="utf-8"))
    # An oracle-recorded golden (no provenance at all) replays green.
    assert runner.main(["--row", "probe", "--golden", "--candidate", str(candidate)]) == 0
    # Provenance naming another commit, platform and binary changes nothing.
    golden[runner.CANDIDATE_PROVENANCE] = {"native": {
        "commit": "f" * 40, "rust_tree": "modified", "platform": "elsewhere",
        "candidate_sha256": "0" * 64}}
    path.write_text(json.dumps(golden), encoding="utf-8")
    assert runner.main(["--row", "probe", "--golden", "--candidate", str(candidate)]) == 0
    assert capsys.readouterr().out.count("2/2 match") == 2


def test_maintainer_case_repr_hides_dsn_but_child_receives_it(tmp_path, monkeypatch):
    import inspect
    import subprocess
    from _pytest.python import IdMaker
    from cli_harness.rows import maintainer

    fake_password = "SYNTHETIC_MAINTAINER_PASSWORD_7281"
    url = "postgresql://fixture:" + fake_password + "@127.0.0.1:9/pl_cf_repr"
    monkeypatch.setattr(maintainer._bank, "url", lambda _: url)
    case = maintainer.case("repr-safety", "rich", ["list"])
    assert fake_password not in repr(case)
    # Exercise pytest's actual default parameter-ID generation.
    options = {"func_name": "test_case"} if "func_name" in inspect.signature(IdMaker).parameters else {}
    identifiers = IdMaker(argnames=("case",), parametersets=[pytest.param(case)],
                          idfn=None, ids=None, config=None, nodeid="test_case", **options)
    assert all(fake_password not in value for value in identifiers.make_unique_parameterset_ids())
    arm = core.Arm("rust", tmp_path, tmp_path)
    target = core.Target("rust", [sys.executable])
    environment = core._environment(case, arm, target)
    environment["EXPECTED_DATABASE_URL"] = url
    script = ("import os; print(os.environ['PSEUDOLIFE_MCP_DATABASE_URL'] == "
              "os.environ['EXPECTED_DATABASE_URL'])")
    child = subprocess.run([sys.executable, "-I", "-c", script], env=environment,
                           capture_output=True, text=True, check=True, timeout=20)
    assert child.stdout.strip() == "True"


def test_login_case_credentials_have_safe_repr_and_keep_child_value(monkeypatch):
    import subprocess
    from cli_harness.rows import test_login
    marker = "recognisable-fake-password"
    monkeypatch.setattr(test_login._cluster, "SUPERUSER_PASSWORD", marker)
    case = test_login._admin_case("safe-credential-id", ["--admin-url", test_login.ADMIN_URL],
                                  env={"PSEUDOLIFE_MCP_DATABASE_URL": f"postgresql://u:{marker}@127.0.0.1:1/db"})
    assert marker not in repr(case)
    assert marker not in case.id
    assert str(case.env["PGPASSWORD"]) == marker
    assert str(case.env["PSEUDOLIFE_MCP_DATABASE_URL"]) == f"postgresql://u:{marker}@127.0.0.1:1/db"
    child = subprocess.run(
        [sys.executable, "-c", "import os; print(os.environ['PGPASSWORD'] == 'recognisable-fake-password' and 'recognisable-fake-password' in os.environ['PSEUDOLIFE_MCP_DATABASE_URL'])"],
        env={key: value for key, value in {"SYSTEMROOT": os.environ.get("SYSTEMROOT"), **case.env}.items() if value is not None},
        capture_output=True, check=True)
    assert child.stdout.strip() == b"True"


@pytest.mark.parametrize("windows", [False, True])
def test_login_stdout_failure_normalization_keeps_native_pipe_lf(monkeypatch, windows):
    from cli_harness.rows import test_login
    monkeypatch.setattr(test_login, "WINDOWS", windows)
    traceback = (b"Traceback (most recent call last):\n"
                 b'  File "test_login_cli.py", line 1, in main\n'
                 b"BrokenPipeError: closed\n"
                 b"Exception ignored in: <_io.TextIOWrapper name='<stdout>'>\n"
                 b"BrokenPipeError: closed\n")
    observed = obs(exit=120, stderr=traceback, arm="python")
    test_login.stdout_failure_rule(observed)
    assert base64.b64decode(observed["stderr"]) == b"test-login: stdout could not be written; restore stdout and retry\n"
    native = obs(exit=120, stderr=b"native stderr\r\n", arm="rust")
    before = dict(native)
    test_login.stdout_failure_rule(native)
    assert native == before
    malformed = obs(exit=120, stderr=b"not an oracle traceback\r\n", arm="python")
    before = dict(malformed)
    test_login.stdout_failure_rule(malformed)
    assert malformed == before


def test_test_login_seed_runs_with_frozen_imports_blocked(tmp_path):
    import re
    from types import SimpleNamespace
    from cli_harness.rows import test_login
    from rust.harness_support.import_blocker import cold_harness_imports

    scripts = []

    class Server:  # the container path's psql seam: one script per database
        def psql(self, script, dbname):
            scripts.append((dbname, script))

    home = tmp_path / "home"
    with cold_harness_imports():
        test_login._seed_login(SimpleNamespace(home=home), Server())
    assert [dbname for dbname, _ in scripts] == ["postgres", "template1"]
    roles, extensions = scripts[0][1], scripts[1][1]
    assert roles.startswith("BEGIN;\n") and roles.endswith("SELECT 'ok';\nCOMMIT;\n")
    assert f'CREATE ROLE "{test_login.ROLE}" WITH LOGIN CREATEDB NOSUPERUSER' in roles
    assert f'REVOKE CONNECT ON DATABASE "{test_login._cluster.BANK}" FROM PUBLIC;' in roles
    verifier = re.search(r"PASSWORD '(SCRAM-SHA-256\$[^']+)'", roles)[1]
    assert test_login._verifier_check(verifier, test_login.SEEDED_PASSWORD) == {
        "method": "SCRAM-SHA-256", "iterations": 4096, "salt_bytes": 16,
        "stored_key": True, "server_key": True}
    assert extensions == ('CREATE EXTENSION IF NOT EXISTS "vector";\n'
                          'ALTER EXTENSION "vector" UPDATE;\n')
    login = home / test_login.LOGIN_REL
    assert login.read_bytes() == (
        "# Pseudolife-MCP test login, written by `pseudolife-mcp test-login create`.\n"
        "# The PostgreSQL role the test suite logs in as: it creates and drops its own\n"
        "# databases and cannot connect to the bank. Not the bank owner's password.\n"
        "# Rotate with `pseudolife-mcp test-login create --rotate`.\n"
        f"{test_login.USER_KEY}={test_login.ROLE}\n"
        f"{test_login.PASSWORD_KEY}={test_login.SEEDED_PASSWORD}\n").encode()
    assert sorted(path.name for path in login.parent.iterdir()) == [login.name]
    if os.name == "nt":
        # What the row records for an owner-only login file.
        assert test_login._permissions(login) == {"owner": "<me>", "protected": True,
                                                  "aces": ["(A;;FA;;;OW)"]}
    else:
        umask = os.umask(0)
        os.umask(umask)
        assert login.stat().st_mode & 0o777 == 0o600
        # The folder keeps the default mode, as the command's own writer leaves it.
        assert login.parent.stat().st_mode & 0o777 == 0o777 & ~umask


@pytest.mark.parametrize("retried", [True, False])
def test_owner_only_writer_retries_a_refused_replace_as_the_client_writer_does(tmp_path, monkeypatch, retried):
    from rust.harness_support import private_fixture

    real, refusals = os.replace, []

    def replace(source, target):
        if not refusals:
            refusals.append(target)
            raise PermissionError(13, "the file is open in another process")
        return real(source, target)

    monkeypatch.setattr(private_fixture, "_RETRY_REPLACE", retried)
    monkeypatch.setattr(private_fixture.os, "replace", replace)
    path = tmp_path / ".pseudolife-mcp" / "x.token"
    if retried:
        private_fixture.write_owner_only(path, b"rotated-token")
        assert path.read_bytes() == b"rotated-token"
    else:
        with pytest.raises(PermissionError):
            private_fixture.write_owner_only(path, b"rotated-token")
        assert not path.exists()
    assert refusals == [path]
    assert [p.name for p in path.parent.iterdir()] == ([path.name] if retried else [])


def test_copied_hook_script_list_is_the_daemons():
    import re
    from cli_harness import _plugin_hooks

    health = (Path(__file__).resolve().parents[1] / "daemon/src/health.rs").read_text(encoding="utf-8")
    block = re.search(r"const HOOK_SCRIPTS: \[&str; \d+\] = \[(.*?)\];", health, re.S)[1]
    assert tuple(re.findall(r'"([^"]+)"', block)) == _plugin_hooks.HOOK_SCRIPTS
    hooks = Path(__file__).resolve().parents[2] / "plugin" / "hooks"
    assert re.fullmatch(r"[0-9a-f]{64}", _plugin_hooks.hooks_digest(hooks))
    assert _plugin_hooks.hooks_digest(hooks.parent) is None


def test_transport_credential_fixtures_run_with_frozen_imports_blocked(tmp_path):
    from rust.harness_support.import_blocker import cold_harness_imports
    from cli_harness import credential_files
    from cli_harness.rows import _process_start

    token = tmp_path / ".pseudolife-mcp" / "claude-code.token"
    bom = tmp_path / "bom.token"
    with cold_harness_imports():
        credential_files.write_token_file(token, "fixture-token")
        credential_files.write_token_file(bom, "\ufefffixture-token")
        status = credential_files.token_file_status(token)
        bom_status = credential_files.token_file_status(bom)
        missing = credential_files.token_file_status(tmp_path / "missing.token")
        started = _process_start._process_start(os.getpid())
        owner_only = credential_files.windows_owner_only(token) if os.name == "nt" else None
    assert token.read_bytes() == b"fixture-token"
    assert (status, bom_status, missing) == ("ready", "failed", "failed")
    assert started and started == _process_start._process_start(os.getpid())
    if os.name == "nt":
        assert owner_only is True
    else:
        assert token.stat().st_mode & 0o777 == 0o600
    from cli_harness._credential_checks import CredentialError
    with pytest.raises(CredentialError, match="invalid bearer token"):
        credential_files.write_token_file(tmp_path / "bad.token", "white space")


def test_transport_credential_rows_import_without_the_frozen_package():
    # A fresh interpreter, so the modules' top-level imports run under the
    # blocker (collection has already imported them here). Only imports: no
    # case is built, so no test login or database is read.
    import subprocess
    script = """\
import importlib
import sys
sys.path.insert(0, sys.argv[1])
from rust.harness_support.import_blocker import cold_harness_imports
with cold_harness_imports():
    for name in ("credential_files", "_credential_checks", "_plugin_hooks", "rows._process_start",
                 "rows.connect", "rows.console", "rows.doctor", "rows.pair", "rows.conductor_watch"):
        importlib.import_module("rust.cli_harness." + name)
assert not any(name == "pseudolife_memory" or name.startswith("pseudolife_memory.") for name in sys.modules)
"""
    repo = Path(__file__).resolve().parents[2]
    child = subprocess.run([sys.executable, "-I", "-c", script, str(repo)],
                           capture_output=True, text=True, timeout=60)
    assert child.returncode == 0, child.stderr


def test_the_runner_takes_only_replay_or_candidate_recording(monkeypatch, capsys):
    # The live mode (oracle beside candidate) and the oracle recorder left
    # with the Python oracle: no mode, or --record, is a usage error before
    # anything runs; --golden and --record-candidate (the near misses) parse.
    from cli_harness import runner  # noqa: PLC0415

    class Parsed(Exception):
        pass

    def parsed():
        raise Parsed
    monkeypatch.setattr(core, "pin_umask", parsed)
    for argv in (["--row", "mail"], ["--row", "mail", "--record"], ["--row", "mail", "--rec"],
                 ["--row", "mail", "--record-cand"], ["--row", "mail", "--gold"],
                 ["--row", "mail", "--oracle-python", sys.executable, "--golden"]):
        with pytest.raises(SystemExit) as refused:
            runner.main(argv)
        assert refused.value.code == 2, argv
    # Even a shortened recorder flag points to the replacement.
    capsys.readouterr()
    from types import SimpleNamespace

    with monkeypatch.context() as refused:
        refused.setattr("subprocess.run", lambda *a, **kw: pytest.fail("started a subprocess"))
        refused.setattr(runner, "_DATABASE_TURN_MARKER", SimpleNamespace(
            exists=lambda: pytest.fail("checked database turn")))
        for flags in (["--record"], ["--row", "mail", "--golden", "--record"],
                      ["--record", "--record-candidate"], ["--rec"], ["--record-cand"]):
            with pytest.raises(SystemExit) as error:
                runner.main(flags)
            assert error.value.code == 2
            message = capsys.readouterr().err
            assert "re-record from the candidate with --record-candidate" in message
            if flags[0] in ("--rec", "--record-cand"):
                assert "unrecognized arguments" in message
    for mode in ("--golden", "--record-candidate"):
        with pytest.raises(Parsed):
            runner.main(["--row", "mail", mode])


def test_replay_leaves_out_bank_and_live_only_cases():
    # Cases that needed real oracle daemons (bank) or ran live only
    # (golden False) are never replayed or recorded from the candidate.
    from cli_harness import runner  # noqa: PLC0415
    plain = core.Case("plain", [])
    bank = core.Case("bank", [], bank=True)
    live = core.Case("live", [], golden=False)
    assert runner._select([plain, bank, live], []) == [plain]
    for wanted in ("bank", "live"):
        with pytest.raises(SystemExit, match="unknown or skipped"):
            runner._select([plain, bank, live], [wanted])
