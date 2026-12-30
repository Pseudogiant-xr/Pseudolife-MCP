"""``ops/restore.ps1|.sh -Apply``: a real restore never loses the backup it
restores, nor any other (#2512).

The safety backup a real restore takes first used to rotate like a daily one,
so a dump or state archive older than ``KeepDays`` in ``data/backups`` was
deleted by the restore that had been asked to use it. The state archive is
read only after that, once ``/data`` has been emptied, so the restore then
stopped with the bank replaced and the state gone.

The real restore and backup scripts run from a temp repo. ``docker`` is a stub
whose ``run`` knows the scripts' container commands, word for word. It
runs the archive check and the unpacking with this machine's ``tar`` and
``awk`` on a throwaway folder, clears that folder itself and refuses any other
command, so neither a delete nor a file name is ever run by a shell.
Nothing here touches a real container or backup folder.
"""

from __future__ import annotations

import gzip
import io
import os
import shlex
import shutil
import subprocess
import tarfile
import time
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
STAMP = "20261201-030000"
OTHER = "20261130-030000"
# What a killed copy to the mirror leaves; a daily backup clears it.
LEFTOVER = f"pseudolife_memory-{OTHER}.sql.gz.part"
DAY = 86400

# scenario -> (age of the staged backups in days, damage to the state archive)
SCENARIOS = {
    "old": (22, None),
    "fresh": (1, None),
    "stop_failed": (1, None),
    "outage": (1, None),
    "cut_short": (1, "cut"),
    "not_an_archive": (1, "text"),
    # These pass `tar tzf` alone: a tar cut between two files and compressed
    # afterwards, the same after a file that ends in zeros (as a whole tar
    # does), and an empty one.
    "cut_between_files": (1, "member"),
    "cut_after_zeros": (1, "zeros"),
    "empty_archive": (1, "empty"),
    # Without a state archive: the database alone.
    "old_database_only": (22, None),
    "fresh_database_only": (1, None),
    "stopped": (1, None),
    "stopped_database_only": (1, None),
    "helper_failed": (1, None),
    "missing_copy": (1, None),
    "unpack_failed": (1, None),
    "legacy": (1, None),
    "legacy_start": (1, None),
    "imported": (1, None),
    "store_error": (1, None),
    "marker_error": (1, None),
    "store_reply_error": (1, None),
    "marker_reply_error": (1, None),
}
DAMAGED = [name for name, (_, damage) in SCENARIOS.items() if damage]
# Sound backups whose file names a shell would split, expand or run.
NAMES = {
    "name_spaces": "copy of  {}",
    "name_brackets": "copy [1] {}",
    "name_shell": "a & b; $(touch ran) `touch ran` $HOME %PATH% ' #{{x,y}} {}",
}
if os.name != "nt":  # characters Windows does not allow in a file name
    NAMES["name_posix_only"] = 'a:b "c" * ? | < >\n{}'
    NAMES["name_ends_in_a_line_break"] = "{}\n"
SCENARIOS |= dict.fromkeys(NAMES, (1, None))
# The same archives rehearsed instead of restored.
REHEARSALS = {f"rehearse_{name}": SCENARIOS[name] for name in ["fresh", *DAMAGED, *NAMES]}

_DUMP = gzip.compress(
    b"--\n" + b"".join(b"COPY public.%s (id) FROM stdin;\n1\n\\.\n" % t
                       for t in (b"entries", b"facts", b"lessons"))
    + b"-- PostgreSQL database dump complete\n")


def _tar(*texts: bytes) -> bytes:
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w") as archive:
        for number, text in enumerate(texts):
            member = tarfile.TarInfo("config.yaml" if number == 0 else f"file{number}")
            member.size = len(text)
            archive.addfile(member, io.BytesIO(text))
    return raw.getvalue()


def _state(damage: str | None = None) -> bytes:
    tar = _tar(b"restored", bytes(1024), b"more")
    return {
        None: gzip.compress(tar),
        "cut": gzip.compress(tar)[:-12],
        "text": b"not an archive",
        # One header block and one data block: the first file, whole.
        "member": gzip.compress(tar[:1024]),
        "zeros": gzip.compress(tar[:2560]),
        "empty": gzip.compress(b""),
    }[damage]


def _pair(stamp: str, name: str = "") -> tuple[str, str]:
    pattern = NAMES.get(name.removeprefix("rehearse_"), "{}")
    return (pattern.format(f"pseudolife_memory-{stamp}.sql.gz"),
            pattern.format(f"pseudolife_state-{stamp}.tgz"))


def _stage(root: Path, name: str, suffix: str) -> Path:
    age, damage = {**SCENARIOS, **REHEARSALS}[name]
    sdir = scenario_dir(root, name)
    (sdir / "repo" / "ops").mkdir(parents=True)
    for script in ("backup", "restore"):
        shutil.copy(REPO / "ops" / f"{script}{suffix}", sdir / "repo" / "ops")
    (sdir / "artifact.sql.gz").write_bytes(_DUMP)
    (sdir / "volume").mkdir()
    (sdir / "volume" / "config.yaml").write_text("live", encoding="utf-8")
    if name in {"stop_failed", "outage"}:
        (sdir / name).touch()
    if name.startswith("stopped") or name in {"helper_failed", "missing_copy", "unpack_failed"}:
        (sdir / "stopped").touch()
    then = time.time() - age * DAY
    for folder in (sdir / "repo" / "data" / "backups", sdir / "mirror"):
        folder.mkdir(parents=True)
        (folder / LEFTOVER).write_bytes(b"x")
        for stamp in (STAMP, OTHER):
            dump, state = _pair(stamp, name)
            (folder / dump).write_bytes(_DUMP)
            (folder / state).write_bytes(_state(damage if stamp == STAMP else None))
            for file in (dump, state):
                when = then - DAY if name in {"stop_failed", "helper_failed"} and stamp == OTHER else then
                os.utime(folder / file, (when, when))
    return sdir


# Only run these exact commands, with the paths redirected into the sandbox.
SAVE = "tar czf /pl_state -C /data . && gzip -t /pl_state && tar tzf /pl_state > /dev/null"
SAVE_LOCAL = SAVE.replace("/pl_state", '"$1"').replace("/data", '"$2"')
CONTAINER_COMMANDS = {
    ".sh": ('tar tzf "$1" > /dev/null && tar tzRf "$1" '
            '| awk "END { exit !(NR > 1 && /Block of NULs/) }"',
            'find /data -mindepth 1 -delete && tar xzf "$1" -C /data'),
    ".ps1": ("set -f; IFS=; tar tzf $1 > /dev/null && tar tzRf $1 "
             "| awk 'END { exit !(NR > 1 && /Block of NULs/) }'",
             "set -f; IFS=; find /data -mindepth 1 -delete && tar xzf $1 -C /data"),
}

_PS1_STUB = r'''
$global:Sandbox = $ScenarioDir
function global:Invoke-RestMethod { return [pscustomobject]@{status="ok"} }
function global:docker {
    $a = @($args | ForEach-Object { "$_" })
    $line = $a -join " "
    Add-Content -LiteralPath "$global:Sandbox/calls.log" -Value "docker $line"
    $global:LASTEXITCODE = 0
    if (($a[0] -eq "stop" -or $line -like "exec * rm -rf */tmp/pl_restore-*") -and
        (Test-Path "$global:Sandbox/outage")) { throw "Docker unavailable" }
    if ($a[0] -eq "stop" -and (Test-Path "$global:Sandbox/stop_failed")) {
        $global:LASTEXITCODE = 1
        return
    }
    if ($global:Case -eq "helper_failed" -and $line -like "exec * rm -rf */tmp/pl_restore-*") {
        throw "Docker unavailable during cleanup"
    }
    if ($a[0] -eq "inspect") { return "daemon:test" }
    if ($line -like "exec * tar czf *" -and (Test-Path "$global:Sandbox/stopped")) {
        $global:LASTEXITCODE = 1
        return
    }
    if ($a[0] -eq "cp" -and $a[1] -like "*:/tmp/pl_*") {
        Copy-Item -LiteralPath "$global:Sandbox/artifact.sql.gz" -Destination $a[2]
        return
    }
    if ($line -like "exec * psql -tA *") { return "5" }
    if ($a[0] -eq "exec" -and $line -like "*reference_chroma_import*") {
        if ($global:Case -eq "marker_error") { $global:LASTEXITCODE = 1; return }
        if ($global:Case -eq "marker_reply_error") { return "t", "extra" }
        if ($global:Case -eq "imported") { return "t" }
        return "f"
    }
    if ($a[0] -ne "run") { return }
    if ($a[-1] -like "*/data/chromadb/chroma.sqlite3*") {
        if ($global:Case -eq "store_error") { throw "Docker unavailable" }
        if ($global:Case -eq "store_reply_error") { return "absent", "extra" }
        if ($global:Case -in "legacy", "legacy_start", "imported", "marker_error", "marker_reply_error") { return "present" }
        return "absent"
    }
    if ($a[-1] -ceq $global:Save) {
        if ($global:Case -eq "helper_failed") { $global:LASTEXITCODE = 1; return }
        if ($global:Case -eq "missing_copy") { return }
        $file = ($a | Where-Object { $_ -like "*:/pl_state" }) -replace ':/pl_state$', ''
        Push-Location -LiteralPath "$global:Sandbox/repo/data/backups"
        try { & $global:Bash -c "$global:GnuTar $global:SaveLocal" _ (Split-Path $file -Leaf) ../../../volume }
        finally { Pop-Location }
        return
    }
    $folder = @($a | Where-Object { $_ -like "*:/pl_backup:ro" })[0] -replace ':/pl_backup:ro$', ''
    $command, $zero, $path = $a[-3..-1]
    if ($zero -cne "_" -or -not $path.StartsWith("/pl_backup/")) { throw "refused to run: $line" }
    if ($command -ceq $global:Unpack) {
        Remove-Item "$global:Sandbox/volume/*" -Force
        if ($global:Case -eq "unpack_failed") { $global:LASTEXITCODE = 1; return }
        $command = 'set -f; IFS=; tar xzf $1 -C ../../../volume'
    } elseif ($command -cne $global:Check) { throw "refused to run: $line" }
    Push-Location -LiteralPath $folder
    try { & $global:Bash -c "$global:GnuTar $command" _ $path.Replace("/pl_backup/", "./") } finally { Pop-Location }
}
'''

_SH_STUB = r'''
export SCENARIO_DIR
curl() { echo '{"status":"ok"}'; }
export -f curl
docker() {
    echo "docker $*" >> "$SCENARIO_DIR/calls.log"
    case "$1" in
        stop) if [ -e "$SCENARIO_DIR/stop_failed" ] || [ -e "$SCENARIO_DIR/outage" ]; then return 1; fi ;;
        inspect) echo "daemon:test" ;;
        exec) case "$*" in
            *" rm -f /tmp/pl_restore-"*) if [ -e "$SCENARIO_DIR/outage" ]; then return 1; fi ;;
            *"cat >"*) cat > /dev/null ;;
            *"reference_chroma_import"*)
                [ "$CASE" != marker_error ] || return 124
                if [ "$CASE" = marker_reply_error ]; then echo t; echo extra; return; fi
                if [ "$CASE" = imported ]; then echo t; else echo f; fi ;;
            *"psql -tA"*) echo 5 ;;
            *" tar czf "*) if [ -e "$SCENARIO_DIR/stopped" ]; then return 1; fi ;;
        esac ;;
        cp) case "$2" in *:/tmp/pl_*) cp "$SCENARIO_DIR/artifact.sql.gz" "$3" ;; esac ;;
        run)
            local folder="" file="" command="${*: -3:1}" path="${*: -1}" a
            for a in "$@"; do
                case "$a" in *:/pl_backup:ro) folder="${a%:/pl_backup:ro}" ;; esac
                case "$a" in *:/pl_state) file="${a%:/pl_state}" ;; esac
            done
            if [[ $path == *"/data/chromadb/chroma.sqlite3"* ]]; then
                case "$CASE" in
                    store_error) return 1 ;;
                    store_reply_error) echo absent; echo extra ;;
                    legacy|legacy_start|imported|marker_error|marker_reply_error) echo present ;;
                    *) echo absent ;;
                esac
                return
            elif [ "$path" = "$SAVE" ]; then
                [ "$CASE" != helper_failed ] || return 1
                [ "$CASE" != missing_copy ] || return 0
                bash -c "$GNU_TAR $SAVE_LOCAL" _ "$file" "$SCENARIO_DIR/volume"
                return
            elif [ "$command" = "$UNPACK" ]; then
                rm -f "$SCENARIO_DIR"/volume/*
                [ "$CASE" != unpack_failed ] || return 1
                command='tar xzf "$1" -C ../../../volume'
            elif [ "$command" != "$CHECK" ]; then
                echo "refused to run: $*" >&2; return 1
            fi
            (cd "$folder" && bash -c "$GNU_TAR $command" _ "./${path#/pl_backup/}")
            return ;;
    esac
    return 0
}
export -f docker
'''


# The daemon's image has GNU tar, whose listing the check reads. macOS has it
# as gtar, if at all.
_GNU_TAR = "export LC_ALL=C; if command -v gtar > /dev/null; then tar() { gtar \"$@\"; }; fi;"


def _need_gnu_tar() -> None:
    if BASH is None:
        pytest.skip("bash not available")
    version = subprocess.run([BASH, "-c", f"{_GNU_TAR} tar --version"],
                             capture_output=True, text=True, timeout=60).stdout
    if "GNU tar" not in version:
        pytest.skip("GNU tar not available")


def _ps1_quote(text: str) -> str:
    return "'" + text.replace("'", "''") + "'"


def _scenarios(root: Path, suffix: str) -> list[Scenario]:
    scenarios = []
    ps1 = suffix == ".ps1"
    quote = _ps1_quote if ps1 else shlex.quote
    check, unpack = map(quote, CONTAINER_COMMANDS[suffix])
    for name in [*SCENARIOS, *REHEARSALS]:
        sdir = _stage(root, name, suffix)
        script = (sdir / "repo" / "ops" / f"restore{suffix}").as_posix()
        dump, state = (quote((sdir / "repo" / "data" / "backups" / f).as_posix())
                       for f in _pair(STAMP, name))
        mirror = (sdir / "mirror").as_posix()
        if ps1:
            setup = (f"$global:Bash = '{BASH}'\n$global:GnuTar = {quote(_GNU_TAR)}\n"
                     f"$global:Case = '{name}'\n$global:Save = {quote(SAVE)}\n"
                     f"$global:SaveLocal = {quote(SAVE_LOCAL)}\n"
                     f"$global:Check = {check}\n$global:Unpack = {unpack}\n{_PS1_STUB}\n"
                     f"$env:PSEUDOLIFE_BACKUP_MIRROR = '{mirror}'\n"
                     "$env:PSEUDOLIFE_BACKUP_MIRROR_KEEP = $null")
            invoke = f'& "{script}" -BackupFile {dump}'
            option, apply, no_start = f" -StateArchive {state}", " -Apply", " -NoStart"
        else:
            setup = (f"export GNU_TAR={quote(_GNU_TAR)} CHECK={check} UNPACK={unpack}\n"
                     f"export CASE={name} SAVE={quote(SAVE)} SAVE_LOCAL={quote(SAVE_LOCAL)}\n"
                     f"{_SH_STUB}\nexport PSEUDOLIFE_BACKUP_MIRROR='{mirror}'")
            invoke = f'bash "{script}" --backup-file {dump}'
            option, apply, no_start = f" --state-archive {state}", " --apply", " --no-start"
        if name in {"stop_failed", "helper_failed"}:
            # The automatic choice can change after the safety backup.
            invoke = f'& "{script}"' if ps1 else f'bash "{script}"'
        if not name.endswith("_database_only"):
            invoke += option
        if name not in REHEARSALS:
            invoke += apply
            if name != "legacy_start":
                invoke += no_start
        scenarios.append(Scenario(name, setup, invoke))
    return scenarios


@pytest.fixture(scope="module")
def ps1_batch(tmp_path_factory):
    if PWSH is None:
        pytest.skip("PowerShell not on PATH")
    _need_gnu_tar()
    root = tmp_path_factory.mktemp("restore_keeps_ps1")
    return run_ps1_batch(root, _scenarios(root, ".ps1"), env=hermetic_env())


@pytest.fixture(scope="module")
def sh_batch(tmp_path_factory):
    _need_gnu_tar()
    root = tmp_path_factory.mktemp("restore_keeps_sh")
    return run_sh_batch(root, _scenarios(root, ".sh"), env=hermetic_env())


@pytest.fixture(params=["ps1", "sh"])
def restore(request):
    return request.getfixturevalue(f"{request.param}_batch")


def _folders(res) -> tuple[Path, Path]:
    return res.dir / "repo" / "data" / "backups", res.dir / "mirror"


def _volume(res) -> str:
    file = res.dir / "volume" / "config.yaml"
    return file.read_text(encoding="utf-8") if file.exists() else "<emptied>"


@pytest.mark.parametrize("name", list(SCENARIOS))
def test_a_restore_removes_no_backup(restore, name):
    res = restore[name]
    for folder in _folders(res):
        for file in (*_pair(STAMP, name), *_pair(OTHER, name), LEFTOVER):
            assert (folder / file).exists(), f"{folder.name}/{file} is gone" + res.detail()


@pytest.mark.parametrize("name", ["stop_failed", "outage"])
def test_a_failed_stop_keeps_the_bank_and_its_sessions(restore, name):
    res = restore[name]
    calls = res.lines("calls.log")
    assert "docker stop pseudolife-mcp-daemon" in calls, res.detail()
    assert not any("pg_terminate_backend" in c or "DROP DATABASE" in c or "tar xzf" in c
                   for c in calls), res.detail()
    assert res.returncode != 0 and "Restore complete" not in res.stdout, res.detail()
    assert _volume(res) == "live", res.detail()
    ps1 = (res.dir / "repo" / "ops" / "restore.ps1").exists()
    if ps1 and name == "outage":
        assert any(" rm -rf " in c and "/tmp/pl_restore-" in c for c in calls), res.detail()
    assert "The bank is unchanged" in res.stderr and "docker stop pseudolife-mcp-daemon" in res.stderr, res.detail()
    retry = res.stderr.split("The bank is unchanged", 1)[1]
    assert ("-BackupFile" if ps1 else "--backup-file") in retry and "same options" in retry, res.detail()
    assert _pair(STAMP)[0] in retry, res.detail()


@pytest.mark.parametrize("name", ["old", "fresh", *NAMES])
def test_a_restore_puts_the_state_back(restore, name):
    """Whatever the files are called: a name is never run as a command."""
    res = restore[name]
    assert res.returncode == 0, res.detail()
    assert _volume(res) == "restored", res.detail()
    assert not list(res.dir.rglob("ran")), res.detail()


@pytest.mark.parametrize("name", ["old_database_only", "fresh_database_only", "stopped_database_only"])
def test_a_database_restore_leaves_the_state_alone(restore, name):
    res = restore[name]
    assert res.returncode == 0, res.detail()
    assert _volume(res) == "live", res.detail()
    assert not any(c.startswith("docker run") for c in res.lines("calls.log")), res.detail()


@pytest.mark.parametrize("name", ["fresh", "stopped", "unpack_failed"])
def test_the_stopped_state_can_be_recovered_even_after_a_failed_unpack(restore, name):
    res = restore[name]
    failed = name == "unpack_failed"
    assert (res.returncode != 0) == failed, res.detail()
    assert _volume(res) == ("<emptied>" if failed else "restored"), res.detail()
    saved = list(_folders(res)[0].glob("pseudolife_safety_state-*.tgz"))
    assert len(saved) == 1 and saved[0].name in res.stdout, res.detail()
    assert not saved[0].match("pseudolife_state-*.tgz"), res.detail()
    with tarfile.open(saved[0]) as archive:
        assert archive.extractfile("./config.yaml").read() == b"live", res.detail()
    calls = res.lines("calls.log")
    save = next(i for i, c in enumerate(calls) if "--volumes-from pseudolife-mcp-daemon:ro" in c)
    assert calls.index("docker stop pseudolife-mcp-daemon") < save < next(
        i for i, c in enumerate(calls) if "pg_terminate_backend" in c), res.detail()
    if failed:
        assert "STATE RESTORE FAILED" in res.stderr and saved[0].name in res.stderr, res.detail()


@pytest.mark.parametrize("name", ["helper_failed", "missing_copy"])
def test_without_a_safety_copy_neither_database_nor_state_is_replaced(restore, name):
    res = restore[name]
    assert res.returncode != 0 and _volume(res) == "live", res.detail()
    assert not any("pg_terminate_backend" in c or "DROP DATABASE" in c or "tar xzf" in c
                   for c in res.lines("calls.log")), res.detail()
    assert "could not save" in (res.stdout + res.stderr).lower(), res.detail()
    ps1 = (res.dir / "repo" / "ops" / "restore.ps1").exists()
    retry = res.stderr.split("Could not save", 1)[-1]
    assert ("-BackupFile" if ps1 else "--backup-file") in retry and "same options" in retry, res.detail()
    assert _pair(STAMP)[0] in retry, res.detail()
    assert "Safety state archive:" not in res.stdout, res.detail()
    assert not list(_folders(res)[0].glob("pseudolife_safety_state-*")), res.detail()


@pytest.mark.parametrize("name", ["old", "fresh", "old_database_only", "fresh_database_only"])
def test_the_safety_backup_is_still_complete(restore, name):
    """Its dump, state and manifest, in both folders, and the daemon's record."""
    res = restore[name]
    for folder in _folders(res):
        new = [p.name for p in folder.iterdir() if STAMP not in p.name and OTHER not in p.name
               and not p.name.startswith("pseudolife_safety_state-")]
        assert sorted(n.split("-")[0] for n in new) == [
            "pseudolife_manifest", "pseudolife_memory", "pseudolife_state"], res.detail()
    assert any(line.endswith(":/data/last-backup.json") for line in res.lines("calls.log")), res.detail()
    assert "Retained last" not in res.stdout, res.detail()


@pytest.mark.parametrize("name", DAMAGED)
def test_an_unreadable_state_archive_stops_before_anything_changes(restore, name):
    res = restore[name]
    assert res.returncode != 0, res.detail()
    assert _volume(res) == "live", res.detail()
    said = res.stdout + res.stderr
    assert "cannot read the state archive" in said and "Nothing was changed" in said, res.detail()
    calls = res.lines("calls.log")
    assert not any("DROP DATABASE" in c or c.startswith("docker stop") for c in calls), res.detail()


@pytest.mark.parametrize("name", ["fresh", *NAMES])
def test_a_rehearsal_passes_a_sound_archive(restore, name):
    res = restore[f"rehearse_{name}"]
    assert res.returncode == 0 and "Rehearsal PASSED" in res.stdout, res.detail()
    assert _volume(res) == "live", res.detail()
    assert not list(res.dir.rglob("ran")), res.detail()


@pytest.mark.parametrize("name", DAMAGED)
def test_a_rehearsal_refuses_what_a_restore_refuses(restore, name):
    res = restore[f"rehearse_{name}"]
    assert res.returncode != 0, res.detail()
    said = res.stdout + res.stderr
    assert "cannot read the state archive" in said and "PASSED" not in said, res.detail()


@pytest.mark.parametrize("name", [
    "legacy", "legacy_start", "fresh", "imported", "store_error", "marker_error",
    "store_reply_error", "marker_reply_error",
])
def test_restore_reports_documents_still_outside_the_bank(restore, name):
    res = restore[name]
    assert res.returncode == 0 and _volume(res) == "restored", res.detail()
    calls = res.lines("calls.log")
    probe = next(i for i, c in enumerate(calls) if "/data/chromadb/chroma.sqlite3" in c)
    assert next(i for i, c in enumerate(calls) if "tar xzf" in c) < probe, res.detail()
    assert "--volumes-from pseudolife-mcp-daemon:ro" in calls[probe], res.detail()
    marker = [i for i, c in enumerate(calls) if "reference_chroma_import" in c]
    assert bool(marker) == (name not in {"fresh", "store_error", "store_reply_error"}), res.detail()
    starts = [i for i, c in enumerate(calls) if c.startswith("docker start ")]
    assert bool(starts) == (name == "legacy_start"), res.detail()
    if starts:
        assert probe < marker[0] < starts[0], res.detail()
    assert "Restore complete" in res.stdout, res.detail()
    tail = res.stdout.split("Restore complete", 1)[1]
    assert ("notes are back" in tail) == name.startswith("legacy"), res.detail()
    assert ("Could not check" in tail) == name.endswith("_error"), res.detail()
    if name.startswith("legacy"):
        assert "not readable yet" in tail and "Nothing was lost" in tail, res.detail()
    if name.startswith("legacy") or name.endswith("_error"):
        assert "configuration.md#recover-documents-from-an-old-backup" in tail, res.detail()
    if marker:
        assert "timeout -k 2 10 psql" in calls[marker[0]], res.detail()
