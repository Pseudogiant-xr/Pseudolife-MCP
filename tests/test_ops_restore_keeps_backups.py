"""``ops/restore.ps1|.sh -Apply``: a real restore never loses the backup it
restores, nor any other (#2512).

The safety backup a real restore takes first used to rotate like a daily one,
so a dump or state archive older than ``KeepDays`` in ``data/backups`` was
deleted by the restore that had been asked to use it. The state archive is
read only after that, once ``/data`` has been emptied, so the restore then
stopped with the bank replaced and the state gone.

The real restore and backup scripts run from a temp repo. ``docker`` is a stub
whose ``run`` does to a throwaway folder what the container would do to
``/data``. Nothing here touches a real container or backup folder.
"""

from __future__ import annotations

import gzip
import io
import os
import shutil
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
DAY = 86400

# scenario -> (age of the staged backups in days, damage to the state archive)
SCENARIOS = {
    "old": (22, None),
    "fresh": (1, None),
    "cut_short": (1, "cut"),
    "not_an_archive": (1, "text"),
    # Without a state archive: the database alone.
    "old_database_only": (22, None),
    "fresh_database_only": (1, None),
}

_DUMP = gzip.compress(
    b"--\n" + b"".join(b"COPY public.%s (id) FROM stdin;\n1\n\\.\n" % t
                       for t in (b"entries", b"facts", b"lessons"))
    + b"-- PostgreSQL database dump complete\n")


def _state(text: bytes) -> bytes:
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w:gz") as archive:
        member = tarfile.TarInfo("config.yaml")
        member.size = len(text)
        archive.addfile(member, io.BytesIO(text))
    return raw.getvalue()


def _pair(stamp: str) -> tuple[str, str]:
    return f"pseudolife_memory-{stamp}.sql.gz", f"pseudolife_state-{stamp}.tgz"


def _stage(root: Path, name: str, suffix: str) -> Path:
    age, damage = SCENARIOS[name]
    sdir = scenario_dir(root, name)
    (sdir / "repo" / "ops").mkdir(parents=True)
    for script in ("backup", "restore"):
        shutil.copy(REPO / "ops" / f"{script}{suffix}", sdir / "repo" / "ops")
    (sdir / "artifact.sql.gz").write_bytes(_DUMP)
    (sdir / "volume").mkdir()
    (sdir / "volume" / "config.yaml").write_text("live", encoding="utf-8")
    then = time.time() - age * DAY
    for folder in (sdir / "repo" / "data" / "backups", sdir / "mirror"):
        folder.mkdir(parents=True)
        for stamp in (STAMP, OTHER):
            dump, state = _pair(stamp)
            (folder / dump).write_bytes(_DUMP)
            (folder / state).write_bytes(_state(b"restored"))
            if damage and stamp == STAMP:
                whole = _state(os.urandom(4096))
                (folder / state).write_bytes(whole[:-200] if damage == "cut" else b"not an archive")
            for file in (dump, state):
                os.utime(folder / file, (then, then))
    return sdir


_PS1_STUB = r'''
$global:Sandbox = $ScenarioDir
function global:docker {
    $a = @($args | ForEach-Object { "$_" })
    $line = $a -join " "
    Add-Content -LiteralPath "$global:Sandbox/calls.log" -Value "docker $line"
    $global:LASTEXITCODE = 0
    if ($a[0] -eq "inspect") { return "daemon:test" }
    if ($a[0] -eq "cp" -and $a[1] -like "*:/tmp/pl_*") {
        Copy-Item -LiteralPath "$global:Sandbox/artifact.sql.gz" -Destination $a[2]
        return
    }
    if ($a[0] -ne "run") { return }
    $folder = @($a | Where-Object { $_ -like "*:/pl_backup:ro" })[0] -replace ':/pl_backup:ro$', ''
    if ($line -notmatch '/pl_backup/(\S+)') { throw "unexpected docker run: $line" }
    $file = Join-Path $folder $Matches[1]
    if ($line -like "*-delete*") { Remove-Item "$global:Sandbox/volume/*" -Force }
    try {
        $in = [System.IO.Compression.GZipStream]::new([System.IO.File]::OpenRead($file),
            [System.IO.Compression.CompressionMode]::Decompress)
        $out = [System.IO.MemoryStream]::new()
        try { $in.CopyTo($out) } finally { $in.Dispose() }
        if ($out.Length % 512 -ne 0) { throw "cut short" }
    } catch { $global:LASTEXITCODE = 2; return }
    if ($line -like "*-delete*") { Set-Content -LiteralPath "$global:Sandbox/volume/config.yaml" -Value "restored" -NoNewline }
}
'''

_SH_STUB = r'''
export SCENARIO_DIR
docker() {
    echo "docker $*" >> "$SCENARIO_DIR/calls.log"
    case "$1" in
        inspect) echo "daemon:test" ;;
        exec) case "$*" in *"cat >"*) cat > /dev/null ;; esac ;;
        cp) case "$2" in *:/tmp/pl_*) cp "$SCENARIO_DIR/artifact.sql.gz" "$3" ;; esac ;;
        run)
            local folder="" file="" a
            for a in "$@"; do
                case "$a" in *:/pl_backup:ro) folder="${a%:/pl_backup:ro}" ;; esac
            done
            file="$(printf '%s\n' "$*" | sed -n 's#.*/pl_backup/\([^ ]*\).*#\1#p')"
            [ -n "$folder" ] && [ -n "$file" ] || { echo "unexpected docker run: $*" >&2; return 1; }
            case "$*" in *-delete*) rm -f "$SCENARIO_DIR/volume/"* ;; esac
            gzip -t "$folder/$file" || return 2
            case "$*" in *-delete*) printf restored > "$SCENARIO_DIR/volume/config.yaml" ;; esac ;;
    esac
    return 0
}
export -f docker
'''


def _scenarios(root: Path, suffix: str) -> list[Scenario]:
    scenarios = []
    for name in SCENARIOS:
        sdir = _stage(root, name, suffix)
        script = (sdir / "repo" / "ops" / f"restore{suffix}").as_posix()
        dump, state = ((sdir / "repo" / "data" / "backups" / f).as_posix() for f in _pair(STAMP))
        mirror = (sdir / "mirror").as_posix()
        if suffix == ".ps1":
            setup = f"{_PS1_STUB}\n$env:PSEUDOLIFE_BACKUP_MIRROR = '{mirror}'\n$env:PSEUDOLIFE_BACKUP_MIRROR_KEEP = $null"
            invoke = f'& "{script}" -Apply -NoStart -BackupFile "{dump}"'
            option = f' -StateArchive "{state}"'
        else:
            setup = f"{_SH_STUB}\nexport PSEUDOLIFE_BACKUP_MIRROR='{mirror}'"
            invoke = f'bash "{script}" --apply --no-start --backup-file "{dump}"'
            option = f' --state-archive "{state}"'
        if not name.endswith("_database_only"):
            invoke += option
        scenarios.append(Scenario(name, setup, invoke))
    return scenarios


@pytest.fixture(scope="module")
def ps1_batch(tmp_path_factory):
    if PWSH is None:
        pytest.skip("PowerShell not on PATH")
    root = tmp_path_factory.mktemp("restore_keeps_ps1")
    return run_ps1_batch(root, _scenarios(root, ".ps1"), env=hermetic_env())


@pytest.fixture(scope="module")
def sh_batch(tmp_path_factory):
    if BASH is None:
        pytest.skip("bash not available")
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
        for file in _pair(STAMP) + _pair(OTHER):
            assert (folder / file).exists(), f"{folder.name}/{file} is gone" + res.detail()


@pytest.mark.parametrize("name", ["old", "fresh"])
def test_a_restore_puts_the_state_back(restore, name):
    res = restore[name]
    assert res.returncode == 0, res.detail()
    assert _volume(res) == "restored", res.detail()


@pytest.mark.parametrize("name", ["old_database_only", "fresh_database_only"])
def test_a_database_restore_leaves_the_state_alone(restore, name):
    res = restore[name]
    assert res.returncode == 0, res.detail()
    assert _volume(res) == "live", res.detail()
    assert not any(c.startswith("docker run") for c in res.lines("calls.log")), res.detail()


@pytest.mark.parametrize("name", ["old", "fresh", "old_database_only", "fresh_database_only"])
def test_the_safety_backup_is_still_complete(restore, name):
    """Its dump, state and manifest, in both folders, and the daemon's record."""
    res = restore[name]
    for folder in _folders(res):
        new = [p.name for p in folder.iterdir() if STAMP not in p.name and OTHER not in p.name]
        assert sorted(n.split("-")[0] for n in new) == [
            "pseudolife_manifest", "pseudolife_memory", "pseudolife_state"], res.detail()
    assert any(line.endswith(":/data/last-backup.json") for line in res.lines("calls.log")), res.detail()
    assert "Retained last" not in res.stdout, res.detail()


@pytest.mark.parametrize("name", ["cut_short", "not_an_archive"])
def test_an_unreadable_state_archive_stops_before_anything_changes(restore, name):
    res = restore[name]
    assert res.returncode != 0, res.detail()
    assert _volume(res) == "live", res.detail()
    said = res.stdout + res.stderr
    assert "cannot read the state archive" in said and "Nothing was changed" in said, res.detail()
    calls = res.lines("calls.log")
    assert not any("DROP DATABASE" in c or c.startswith("docker stop") for c in calls), res.detail()
