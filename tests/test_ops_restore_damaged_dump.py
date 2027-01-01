"""``ops/restore.ps1|.sh`` refuse a cut or damaged dump before they change
anything, and never take a failed unpacking for a finished restore (#2720).

The scripts replayed ``gunzip -c <dump> | psql`` in the container's ``sh``,
which has no ``pipefail``: psql took the end of a cut dump for the end of a
whole one, and the restore said "Restore complete" with rows missing.

The real scripts run from a temp repo. ``docker`` is a stub whose ``exec`` runs
the script's own command with this machine's ``sh``, ``gunzip`` and ``awk`` in
a throwaway folder that stands in for the container; ``psql`` keeps what is
replayed into it. ``ops/backup`` is a stub. No real container or database is
touched.
"""

from __future__ import annotations

import gzip
import re
import shutil
from pathlib import Path

import pytest

from tests.ops_harness import (
    BASH,
    PWSH,
    Scenario,
    hermetic_env,
    run_ps1_batch,
    run_sh_batch,
    scenario_dir,
)

REPO = Path(__file__).resolve().parents[1]
MARKER = b"-- PostgreSQL database dump complete"
NAME = "pseudolife_memory-20261001-000000.sql.gz"

_ROWS = b"".join(b"%d\tmemory %d of the bank\n" % (n, n * 7919) for n in range(4000))
_BODY = (b"SET client_encoding = 'UTF8';\n"
         b"COPY public.entries (id, body) FROM stdin;\n" + _ROWS + b"\\.\n"
         b"COPY public.facts (id, body) FROM stdin;\n" + _ROWS + b"\\.\n"
         b"CREATE INDEX entries_id ON public.entries (id);\n")
_END = b"--\n" + MARKER + b"\n--\n\n"
WHOLE = _BODY + _END
# A one-column table whose value is the last line of a dump.
_QUOTED = b"COPY public.quotes (body) FROM stdin;\n" + MARKER + b"\nanother\n"

_GZ = gzip.compress(WHOLE, mtime=0)


def _flipped(at: int) -> bytes:
    data = bytearray(_GZ)
    data[at] ^= 0x10
    return bytes(data)


# name -> the backup file's bytes
DAMAGED = {
    "cut": _GZ[: len(_GZ) * 2 // 3],
    "cut_in_the_last_bytes": _GZ[:-3],
    "damaged_byte": _flipped(len(_GZ) // 2),
    "damaged_checksum": _flipped(-6),
    "not_compressed": WHOLE,
    # Whole gzip files that hold a part of a dump.
    "no_last_line": gzip.compress(_BODY),
    "quotes_the_last_line": gzip.compress(_BODY + _QUOTED),
}
# name -> (the file's bytes, the SQL that must reach psql)
SOUND = {
    "whole": (_GZ, WHOLE),
    # pg_dump since August 2025 closes with \unrestrict, after its last line.
    "unrestrict": (gzip.compress(WHOLE + b"\\unrestrict abc\n\n"), WHOLE + b"\\unrestrict abc\n\n"),
    "data_holds_the_last_line": (gzip.compress(_BODY + _QUOTED + b"\\.\n" + _END),
                                 _BODY + _QUOTED + b"\\.\n" + _END),
    "crlf": (gzip.compress(WHOLE.replace(b"\n", b"\r\n")), WHOLE.replace(b"\n", b"\r\n")),
    "two_gzip_members": (gzip.compress(WHOLE[:50000]) + gzip.compress(WHOLE[50000:]), WHOLE),
    # gunzip warns about these and returns 2, or skips them.
    "bytes_after_the_end": (_GZ + b"more", WHOLE),
    "zeros_after_the_end": (_GZ + bytes(512), WHOLE),
}
FAULTS = {
    # The check reads a whole file; the read for the replay then fails.
    "replay_cannot_unpack": _GZ,
    "check_cannot_run": _GZ,
    # Something else removes the copy from the container before it is read.
    "copy_is_gone": _GZ,
}
FILES = {**DAMAGED, **{name: data for name, (data, _) in SOUND.items()}, **FAULTS}
MODES = ["apply", "rehearse"]

_PSQL = """#!/bin/sh
case "$*" in
    *ON_ERROR_STOP=1*) cat > replayed.sql ;;
    *"SELECT count"*) echo 5 ;;
esac
"""
_GUNZIP_FAILS_ONCE_CHECKED = """#!/bin/sh
if [ -e checked ]; then gzip -d "$@" | head -c 2000; echo "gzip: Input/output error" >&2; exit 1; fi
: > checked
exec gzip -d "$@"
"""
_GUNZIP_LOSES_THE_COPY = '#!/bin/sh\nrm -f "$2"\nexec gzip -d "$@"\n'
# The daemon answers /health after a real restore that starts it again.
_SH_HEALTH = """
curl() { echo '{"status":"ok"}'; }
export -f curl
"""
_PS1_HEALTH = """
function global:Invoke-RestMethod { return [pscustomobject]@{status="ok"} }
"""
_AWK_CANNOT_RUN = "#!/bin/sh\necho 'awk: cannot run' >&2\nexit 126\n"

_SH_STUB = r'''
export SCENARIO_DIR
docker() (
    echo "docker $*" >> "$SCENARIO_DIR/calls.log"
    [ "$1" = exec ] || return 0
    shift
    local a interactive=0 args=()
    if [ "$1" = -i ]; then interactive=1; shift; fi
    shift
    for a in "$@"; do args+=("${a//\/tmp\/pl_restore/./pl_restore}"); done
    if [ "$interactive" -eq 0 ]; then exec < /dev/null; fi
    cd "$SCENARIO_DIR/container" && PATH="$PWD/bin:$PATH" "${args[@]}"
)
export -f docker
'''

_PS1_STUB = r'''
$global:Sandbox = $ScenarioDir
function global:docker {
    $a = @($args | ForEach-Object { "$_" })
    Add-Content -LiteralPath "$global:Sandbox/calls.log" -Value "docker $($a -join ' ')"
    $global:LASTEXITCODE = 0
    if ($a[0] -eq "cp") {
        Copy-Item -LiteralPath $a[1] -Destination "$global:Sandbox/container/$($a[2] -replace '^[^:]+:/tmp/', '')"
        return
    }
    if ($a[0] -ne "exec") { return }
    if ($a[2] -eq "mkdir") { # Git Bash cannot set a folder's mode
        New-Item -ItemType Directory "$global:Sandbox/container/$($a[-1] -replace '^/tmp/', '')" | Out-Null
        return
    }
    $command = @($a | Select-Object -Skip 2 | ForEach-Object { $_.Replace("/tmp/pl_restore", "./pl_restore") })
    Push-Location -LiteralPath "$global:Sandbox/container"
    try { & $global:Bash -c 'PATH="$PWD/bin:$PATH"; exec "$@"' _ @command } finally { Pop-Location }
}
'''


def _stage(root: Path, name: str, mode: str, suffix: str) -> Path:
    sdir = scenario_dir(root, f"{mode}_{name}")
    ops, backups, tools = sdir / "repo" / "ops", sdir / "repo" / "data" / "backups", sdir / "container" / "bin"
    for folder in (ops, backups, tools):
        folder.mkdir(parents=True)
    shutil.copy(REPO / "ops" / f"restore{suffix}", ops)
    if suffix == ".ps1":
        (ops / "backup.ps1").write_text(
            'Add-Content -LiteralPath "$global:Sandbox/calls.log" -Value "backup"\n', encoding="utf-8")
    else:
        backup = ops / "backup.sh"
        backup.write_text('#!/usr/bin/env bash\necho backup >> "$SCENARIO_DIR/calls.log"\n',
                          encoding="utf-8", newline="\n")
        backup.chmod(0o755)
    (backups / NAME).write_bytes(FILES[name])
    stubs = {"psql": _PSQL}
    if name == "replay_cannot_unpack":
        stubs["gunzip"] = _GUNZIP_FAILS_ONCE_CHECKED
    if name == "check_cannot_run":
        stubs["awk"] = _AWK_CANNOT_RUN
    if name == "copy_is_gone":
        stubs["gunzip"] = _GUNZIP_LOSES_THE_COPY
    for tool, text in stubs.items():
        (tools / tool).write_text(text, encoding="utf-8", newline="\n")
        (tools / tool).chmod(0o755)
    return sdir


# The options a rehearsal runs with -> what a restore must then reach.
PRINTED = {
    "the_stock_bank": ((), ("pseudolife-mcp-postgres", "pseudolife-mcp-daemon", "pseudolife_memory", "pseudolife")),
    "another_bank": (("pgc", "dmn", "mydb", "alice"), ("pgc", "dmn", "mydb", "alice")),
}


def _printed(root: Path, suffix: str, target: str) -> Scenario:
    """A rehearsal, and then the last line that it printed, run as printed.
    Its dump is the older of two, in a folder whose name needs quoting."""
    name = f"printed_{target}"
    sdir = _stage(root, "whole", name, suffix)
    sdir = sdir.rename(sdir.with_name(name))
    backups = sdir / "repo" / "data" / "backups"
    (backups / "pseudolife_memory-20261002-000000.sql.gz").write_bytes(FILES["cut"])
    folder = sdir / "last month's copy"
    folder.mkdir()
    dump = (backups / NAME).rename(folder / NAME).as_posix()
    script = (sdir / "repo" / "ops" / f"restore{suffix}").as_posix()
    options, _ = PRINTED[target]
    if suffix == ".ps1":
        names = ("-Container", "-DaemonContainer", "-Db", "-User")
        given = "".join(f" {option} {value}" for option, value in zip(names, options))
        return Scenario(name, f"$global:Bash = '{BASH}'\n{_PS1_STUB}{_PS1_HEALTH}", (
            f"& {{ & \"{script}\" -BackupFile \"{dump}\"{given} 6>&1 | Set-Content -LiteralPath \"{sdir}/rehearsal.txt\"; "
            f"Add-Content -LiteralPath \"{sdir}/calls.log\" -Value 'the printed command'; "
            f"Invoke-Expression (Get-Content -LiteralPath \"{sdir}/rehearsal.txt\" | Select-Object -Last 1) }}"))
    names = ("--container", "--daemon-container", "--db", "--user")
    given = "".join(f" {option} {value}" for option, value in zip(names, options))
    return Scenario(name, _SH_STUB + _SH_HEALTH, (
        f'bash "{script}" --backup-file "{dump}"{given} > "$SCENARIO_DIR/rehearsal.txt" && '
        'echo "the printed command" >> "$SCENARIO_DIR/calls.log" && '
        'eval "$(tail -n 1 "$SCENARIO_DIR/rehearsal.txt")"'))


def _runs(root: Path, suffix: str):
    scenarios = []
    for mode in MODES:
        for name in FILES:
            sdir = _stage(root, name, mode, suffix)
            script = (sdir / "repo" / "ops" / f"restore{suffix}").as_posix()
            dump = (sdir / "repo" / "data" / "backups" / NAME).as_posix()
            if suffix == ".ps1":
                setup = f"$global:Bash = '{BASH}'\n{_PS1_STUB}"
                invoke = f'& "{script}" -BackupFile "{dump}"'
                apply = " -Container pgc -Db mydb -Apply -NoStart"
            else:
                setup = _SH_STUB
                invoke = f'bash "{script}" --backup-file "{dump}"'
                apply = " --container pgc --db mydb --apply --no-start"
            scenarios.append(Scenario(f"{mode}_{name}", setup, invoke + (apply if mode == "apply" else "")))
    scenarios += [_printed(root, suffix, target) for target in PRINTED]
    run = run_ps1_batch if suffix == ".ps1" else run_sh_batch
    return run(root, scenarios, env=hermetic_env())


@pytest.fixture(scope="module")
def sh_batch(tmp_path_factory):
    if BASH is None:
        pytest.skip("bash not available")
    return _runs(tmp_path_factory.mktemp("restore_damaged_sh"), ".sh")


@pytest.fixture(scope="module")
def ps1_batch(tmp_path_factory):
    if PWSH is None or BASH is None:
        pytest.skip("PowerShell or bash not available")
    return _runs(tmp_path_factory.mktemp("restore_damaged_ps1"), ".ps1")


@pytest.fixture(params=["ps1", "sh"])
def restore(request):
    return request.getfixturevalue(f"{request.param}_batch")


def _said(res) -> str:
    return res.stdout + res.stderr


def _refused_unchanged(res) -> None:
    said, calls = _said(res), res.lines("calls.log")
    assert res.returncode != 0, res.detail()
    assert "Restore complete" not in said and "Rehearsal PASSED" not in said, res.detail()
    assert "Nothing was restored and nothing was changed" in said, res.detail()
    assert not any("DATABASE" in c or c.startswith(("docker stop", "backup")) for c in calls), res.detail()
    assert not (res.dir / "container" / "replayed.sql").exists(), res.detail()
    assert not list((res.dir / "container").glob("pl_restore*")), res.detail()


@pytest.mark.parametrize("mode", MODES)
@pytest.mark.parametrize("name", list(DAMAGED))
def test_a_damaged_dump_is_refused_before_anything_changes(restore, name, mode):
    res = restore[f"{mode}_{name}"]
    _refused_unchanged(res)
    said = _said(res)
    part = name in ("no_last_line", "quotes_the_last_line")
    assert ("is not a whole database dump" if part else "is damaged, cut off or could not be read") in said, res.detail()
    assert f"{NAME} is " in said and re.search(r"with -(-backup-file|BackupFile) <path>", said), res.detail()
    assert ("If gzip names an input/output error, run this again first" in said) is not part, res.detail()


@pytest.mark.parametrize("mode", MODES)
@pytest.mark.parametrize("name", list(SOUND))
def test_a_whole_dump_is_restored(restore, name, mode):
    res = restore[f"{mode}_{name}"]
    assert res.returncode == 0, res.detail()
    assert ("Restore complete" if mode == "apply" else "Rehearsal PASSED") in _said(res), res.detail()
    replayed = (res.dir / "container" / "replayed.sql").read_bytes()
    assert replayed == SOUND[name][1], f"{len(replayed)} bytes were replayed" + res.detail()


@pytest.mark.parametrize("target", list(PRINTED))
def test_a_passed_rehearsal_prints_the_command_that_restores_that_dump(restore, target):
    """Run as printed, it replaces the bank that was rehearsed for, with the
    dump that was rehearsed: not the default bank, and not a newer dump."""
    res = restore[f"printed_{target}"]
    container, daemon, db, user = PRINTED[target][1]
    rehearsal = (res.dir / "rehearsal.txt").read_text(encoding="utf-8-sig")
    assert "Rehearsal PASSED" in rehearsal and f"To replace the database '{db}' with this backup" in rehearsal, rehearsal
    assert res.returncode == 0 and "Restore complete" in _said(res), rehearsal + res.detail()
    calls = res.lines("calls.log")
    start = calls.index("the printed command")
    assert not any(f"DATABASE IF EXISTS {db}" in c or "docker stop" in c for c in calls[:start]), res.detail()
    after = calls[start:]
    assert "backup" in after and f"docker stop {daemon}" in after, res.detail()
    dropped = next(c for c in after if "DROP DATABASE" in c)
    assert dropped == (f"docker exec {container} psql -q -U {user} -d postgres -c "
                       f"DROP DATABASE IF EXISTS {db}"), res.detail()
    assert any(f"ON_ERROR_STOP=1 -U {user} -d {db}" in c for c in after), res.detail()
    assert (res.dir / "container" / "replayed.sql").read_bytes() == WHOLE, res.detail()


def test_an_unpacking_that_fails_during_the_replay_names_the_way_back(restore):
    res = restore["apply_replay_cannot_unpack"]
    said = " ".join(_said(res).split())
    assert res.returncode != 0 and "Restore complete" not in said, res.detail()
    assert "RESTORE FAILED mid-way: mydb now holds only a part of the backup" in said, res.detail()
    assert re.search(r"with (--apply --backup-file|-Apply -BackupFile) <the safety dump>", said), res.detail()
    assert "The line 'Dumping ...' above names the safety dump" in said, res.detail()
    assert re.search(r"and with (--no-start|-NoStart) if you used it", said), res.detail()
    assert "take the safety dump of that run instead" in said, res.detail()
    assert not any(c.startswith("docker start") for c in res.lines("calls.log")), res.detail()


@pytest.mark.parametrize("name", ["backup.sh", "backup.ps1"])
def test_the_backup_prints_the_line_that_the_way_back_points_to(name):
    script = (REPO / "ops" / name).read_text(encoding="utf-8")
    assert re.search(r'^(echo|Write-Host) "Dumping .* -> \$out"$', script, re.M)


def test_an_unpacking_that_fails_during_the_rehearsal_does_not_pass(restore):
    res = restore["rehearse_replay_cannot_unpack"]
    assert res.returncode != 0 and "Rehearsal PASSED" not in _said(res), res.detail()


@pytest.mark.parametrize("mode", MODES)
@pytest.mark.parametrize("name", ["check_cannot_run", "copy_is_gone"])
def test_a_check_that_cannot_run_does_not_blame_the_file(restore, mode, name):
    res = restore[f"{mode}_{name}"]
    _refused_unchanged(res)
    said = _said(res)
    assert "could not check the backup" in said, res.detail()
    assert "is damaged" not in said and "is not a whole" not in said, res.detail()
