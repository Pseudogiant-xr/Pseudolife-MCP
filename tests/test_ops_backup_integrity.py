"""``ops/backup.ps1|.sh``: dump integrity (issue #172), mirror retention and
the row-count gate.

All three concerns drive the same two scripts through the same stubbed
``docker``, so they share one batch per shell rather than one each.

**Dump integrity.** Both scripts used to run, inside the container::

    sh -c "pg_dump ... | gzip -9 > /tmp/x.sql.gz"

The container's POSIX ``sh`` has no ``pipefail``, so the status ``docker
exec`` returns is *gzip's*, not pg_dump's. A pg_dump that dies partway
(OOM, a killed session, a read error) still leaves a well-formed, non-empty
gzip of a truncated SQL stream — which sails past the only other guard, a
zero-length check (gzip of empty input is ~20 bytes). ``update.ps1`` then
proceeds believing it has a backup, and age-based rotation eventually
deletes the last good one.

Two independent guards are pinned here:

1. the pipeline is gone — pg_dump's own exit status is what ``docker exec``
   returns (``pg_dump -Z9`` writes the gzip itself, no second process);
2. the artifact that lands on the HOST is checked for PostgreSQL's own
   end-of-dump marker, which proves the dump ran to completion *and* that
   the copy out of the container is intact.

**Mirror retention.** The off-disk mirror (``PSEUDOLIFE_BACKUP_MIRROR``)
previously rotated by AGE only (the primary's ``KeepDays`` window) — with one
backup per deploy that means 10+ files on the mirror and no way to say "keep
exactly N". The ``-MirrorKeep`` / ``--mirror-keep`` /
``PSEUDOLIFE_BACKUP_MIRROR_KEEP`` knob keeps the newest N mirror files by NAME
(the stamp in the filename is chronological; mtimes are untrustworthy on
cloud-synced folders, which is the whole point of the mirror). Unset/0 keeps
the existing age-based behavior.

Harness style follows test_ops_prune_rollbacks.py: the real script runs with
``docker`` stubbed (PS function / exported bash function), so no daemon or
Postgres is needed — ``docker cp`` materializes a prepared artifact instead.
Every scenario of a shell runs in ONE interpreter (``tests/ops_harness.py``),
each with its own artifact and its own out/mirror directories. The stub is
STRICT: an unexpected docker verb is an error, not a silent success, and the
scripts here only ever issue ``exec … sh``, ``cp`` and ``exec … rm``.

``PSEUDOLIFE_BACKUP_MIRROR_KEEP`` is the one knob here that lives in the
PROCESS environment, so a shared interpreter could leak it between
scenarios: every scenario therefore sets or clears it explicitly rather than
relying on the batch's starting environment (which ``hermetic_env`` scrubs —
the knob is a real user setting and a maintainer's machine must not change
what these tests exercise).

**Row-count gate.** Rotation used to promote any dump that carried the
end-of-dump marker, however empty. A logical wipe (a TRUNCATE on the wrong
database, say) followed by ``MirrorKeep`` backups would therefore rotate
every good copy off the mirror — with ``PSEUDOLIFE_BACKUP_MIRROR_KEEP=2``,
two runs (2026-09-23 fresh-eyes review). Each dump now gets a manifest of
its per-table row counts, read from the dump itself. When ``entries``,
``facts`` or ``lessons`` fell by more than the threshold against the newest
manifest that was not itself held, the run keeps the new dump but holds
local rotation and mirror pruning: it deletes nothing. The hold is sticky
until a run passes ``-AcceptRowDrop``, because the next backup of a wiped
bank would otherwise compare against the wipe and resume rotating. The
manifest is also pushed into the daemon, where ``/health`` reports its age.
"""

from __future__ import annotations

import gzip
import json
import os
import re
import shlex
import sys
import sys
import time
from dataclasses import dataclass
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
BACKUP_PS1 = REPO / "ops" / "backup.ps1"
BACKUP_SH = REPO / "ops" / "backup.sh"
# Carries the same cutover-dump pipeline shape; covered by the no-pipeline
# check only — it has no end-of-dump marker check (the migration's exact
# table-count verification is its completion guard).
MIGRATE_PG18_PS1 = REPO / "ops" / "migrate-pg18.ps1"

# The last line PostgreSQL writes into a plain-format dump.
MARKER = "PostgreSQL database dump complete"

COMPLETE_DUMP = (
    "--\n-- PostgreSQL database dump\n--\n"
    "CREATE TABLE entries (id bigint);\n"
    "COPY entries (id) FROM stdin;\n1\n2\n\\.\n"
    f"--\n-- {MARKER}\n--\n"
)
# What a pg_dump killed mid-COPY leaves behind: valid gzip, non-empty,
# plausible-looking SQL, no end-of-dump marker.
TRUNCATED_DUMP = (
    "--\n-- PostgreSQL database dump\n--\n"
    "CREATE TABLE entries (id bigint);\n"
    "COPY entries (id) FROM stdin;\n1\n"
)

# Killed mid-COPY right after rows that QUOTE the marker — a bank that
# remembers its own backup work holds exactly such rows. The marker is in
# the last 4096 bytes, and the single-column row IS the marker line, but
# both are data, not the end of the dump.
QUOTED_MARKER_DUMP = (
    "--\n-- PostgreSQL database dump\n--\n"
    "CREATE TABLE entries (id bigint, text text);\n"
    "COPY entries (id, text) FROM stdin;\n"
    f"1\tbackup.ps1 checks for '-- {MARKER}'\n"
    "\\.\n\n"
    "CREATE TABLE notes (text text);\n"
    "COPY notes (text) FROM stdin;\n"
    f"-- {MARKER}\n"
)

# One entry per distinct dump state: (dump SQL, does the dump command fail).
# ``truncated`` backs two tests, which read the same run rather than
# repeating it.
INTEGRITY_SCENARIOS: dict[str, tuple[str, bool]] = {
    "failing_dump": (COMPLETE_DUMP, True),
    "truncated": (TRUNCATED_DUMP, False),
    "quoted_marker": (QUOTED_MARKER_DUMP, False),
    "damaged_byte": (COMPLETE_DUMP, False),
    "complete": (COMPLETE_DUMP, False),
}

OLD_MIRROR_FILES = [
    "pseudolife_memory-20260701-000000.sql.gz",
    "pseudolife_memory-20260705-090000.sql.gz",
    "pseudolife_memory-20260712-225543.sql.gz",
]

# One entry per mirror test: (-MirrorKeep value, PSEUDOLIFE_BACKUP_MIRROR_KEEP
# value). These scenarios always dump successfully — retention is what they
# are about.
MIRROR_SCENARIOS: dict[str, tuple[int | None, int | None]] = {
    "mirror_keep_2": (2, None),
    "env_keep_2": (None, 2),
    "default_age_based": (None, None),
    "mirror_keep_1": (1, None),
}

# One entry per own-files test: (-KeepDays, -MirrorKeep). Each out-dir and
# mirror starts with a dump and a state tar from 30 days ago and one from an
# hour ago; a name ending in ``_tagged`` also stages a mirror dump whose name
# sorts above every stamp.
OWN_FILES_SCENARIOS: dict[str, tuple[float | str, float | str | None]] = {
    "own_keep_0": (0, None),
    "own_keep_negative": (-7, None),
    "own_keep_negative_fraction": (-0.4, None),
    "own_keep_signed": ("+7", None),
    "own_keep_1": (1, None),
    "own_keep_half": (0.5, None),
    "own_keep_huge": (3000000000, None),
    "own_mirror_keep_08": (7, "08"),
    "own_mirror_keep_huge": (7, "9" * 20),
    # An empty text, and a variable nobody set.
    "own_refused_keep_empty": ("", None),
    "own_refused_keep_unset": ("$null", None),  # in PowerShell; bash has no such value
    "own_refused_mirror_empty": (7, ""),
    "own_refused_mirror_unset": (7, "$null"),
    "own_refused_mirror_fraction": (7, 1.5),
    "own_mirror_keep_1_tagged": (7, 1),
    # The mirror is the backup folder itself.
    "own_same_folder_tagged": (7, 1),
}


# One entry per way the mirror step can fail (#2513): (fault, -MirrorKeep).
# A fault is "<what happens>:<the kind it happens to>", no kind for all three.
# Each scenario runs the script twice, the second time without the fault.
MIRROR_FAULTS: dict[str, tuple[str, int]] = {
    "fault_copy_short": ("copy-short:memory", 2),
    "fault_copy_error": ("copy-error:", 2),
    "fault_copy_leaves_nothing": ("copy-nothing:memory", 2),
    "fault_copy_state": ("copy-error:state", 2),
    "fault_copy_manifest": ("copy-short:manifest", 2),
    "fault_copy_by_age": ("copy-short:memory", 0),
    "fault_copy_tagged": ("copy-short:memory", 1),
    "fault_rename_dump": ("rename-error:memory", 2),
    # These two end well. The rename is done, but the answer is an error (a
    # reply that got lost); or another program holds the new file for a moment.
    "fault_rename_reply_lost": ("rename-reply-lost:", 2),
    "fault_rename_once": ("rename-once:state", 2),
}
# The same staging, one ordinary run each.
MIRROR_CASES: dict[str, int] = {"mirror_parts": 2, "mirror_same_folder": 1,
                                "mirror_no_state": 1, "mirror_held": 1,
                                "mirror_later_dump": 0, "mirror_extra_state": 2,
                                "mirror_brackets": 1, "mirror_in_flight": 1,
                                "mirror_gone": 1, "mirror_state_cut": 1,
                                "mirror_state_stuck": 1, "mirror_calendar": 2,
                                "mirror_piece_wedged": 1, "mirror_last_state": 0,
                                "mirror_state_unnamed": 1, "mirror_cancelled": 1,
                                "mirror_unwritable": 1}
# How the state archive gets lost: tar fails, or the copy out of the container
# breaks off and leaves a piece, which in the last case cannot be removed.
NO_STATE = {"mirror_no_state": "tar", "mirror_state_cut": "copy", "mirror_state_stuck": "copy-stuck"}
STATE_FAULT = {**NO_STATE, "mirror_last_state": "tar", "mirror_piece_wedged": "stuck",
               "mirror_state_unnamed": "rename", "mirror_cancelled": "cancel"}
OLD_PARTS = ["pseudolife_memory-20260814-120000.sql.gz.part",
             "pseudolife_state-20260814-120000.tgz.part",
             "pseudolife_manifest-20260814-120000.json.part"]
# Written to a moment ago: another run's, whatever day its name says. A machine
# may count years differently, or its run began before midnight.
LIVE_PARTS = ["pseudolife_state-20260814-130000.tgz.part",
              "pseudolife_memory-14480714-120000.sql.gz.part",
              "pseudolife_memory-25691224-120000.sql.gz.part"]
# Not ours by name.
FOREIGN_PARTS = ["backup.part", "pseudolife_memory-copy.sql.gz.part",
                 "pseudolife_memory-pg18cut-20260814-120000.sql.gz.part",
                 "pseudolife_state-20260814-120000.tgz.part.bak"]


# ----------------------------------------------------------------------
# Row-count gate fixtures
# ----------------------------------------------------------------------

def _counts(entries: int = 100, facts: int = 100, lessons: int = 100,
            slots: int = 50) -> dict[str, int]:
    """Per-table row counts, keyed the way pg_dump names tables.
    ``dream_run_slots`` stands in for housekeeping tables that shrink
    legitimately between dumps (642 -> 526 across 2026-09-20..23)."""
    return {"public.entries": entries, "public.facts": facts,
            "public.lessons": lessons, "public.dream_run_slots": slots}


def _dump_with(tables: dict[str, int]) -> str:
    """A complete plain-format dump whose COPY blocks hold ``tables``' rows."""
    blocks = "".join(
        f"COPY {table} (id) FROM stdin;\n"
        + "".join(f"{i}\n" for i in range(rows)) + "\\.\n\n"
        for table, rows in tables.items())
    return ("--\n-- PostgreSQL database dump\n--\n\n" + blocks
            + f"--\n-- {MARKER}\n--\n\n")


def _manifest_json(stamp: str, rotation: str, tables: dict[str, int]) -> str:
    return json.dumps({
        "dump": f"pseudolife_memory-{stamp}.sql.gz",
        "created_at": "2026-01-01T00:00:00Z",
        "rotation": rotation,
        "baseline": None,
        "note": "",
        "tables": tables,
    }, indent=2)


def _manifest_name(stamp: str) -> str:
    return f"pseudolife_manifest-{stamp}.json"


# Every staged stamp sorts before any stamp a run can produce today.
AGED_STAMP = "20250101-000000"     # an old local dump + manifest, aged past KeepDays
BASELINE_STAMP = "20260101-000000"  # the last good backup before the scenario
LATER_STAMP = "20260102-000000"     # a later run: held, or accepted
STAGED_STAMPS = {AGED_STAMP, BASELINE_STAMP, LATER_STAMP}
AGED_DUMP = f"pseudolife_memory-{AGED_STAMP}.sql.gz"
BASE = _counts()
WIPED = _counts(entries=3)
NO_LESSONS = {k: v for k, v in BASE.items() if k != "public.lessons"}


@dataclass(frozen=True)
class GateCase:
    dump: dict[str, int]
    # Manifests staged beside the aged dump: (stamp, rotation, tables).
    local: tuple[tuple[str, str, dict[str, int]], ...] = ()
    # None = no mirror; otherwise the manifests staged on the mirror, which
    # also gets OLD_MIRROR_FILES and is pruned to ``mirror_keep`` if allowed.
    mirror: tuple[tuple[str, str, dict[str, int]], ...] | None = None
    mirror_keep: int | None = None
    # Manifests on the mirror whose dump never got there.
    mirror_orphans: tuple[tuple[str, str, dict[str, int]], ...] = ()
    mirror_dumps: bool = True  # False: none of OLD_MIRROR_FILES
    same_folder: bool = False  # the mirror is the out-dir, under another path
    accept: bool = False
    max_drop: int | None = None
    daemon_down: bool = False
    # A backup of a bank that is not the stock one: container, database, login.
    target: tuple[str, str, str] | None = None
    # Manifests staged with raw text (corrupt, empty): (stamp, text).
    raw_local: tuple[tuple[str, str], ...] = ()
    # The mirror exists but listing it fails (offline share, permissions).
    unlistable_mirror: bool = False
    # The aged dump in the out-dir, written before manifests existed:
    # "garbage" (unreadable), "base" (a complete dump holding BASE), "none".
    legacy: str = "garbage"
    # A tagged, non-stamp artifact (e.g. a migration cutover dump) staged
    # beside it with these counts; it must never serve as a baseline.
    tagged_dump: dict[str, int] | None = None


_GOOD = ((BASELINE_STAMP, "ok", BASE),)
TAGGED_DUMP = "pseudolife_memory-pg18cut-20260814-120000.sql.gz"

GATE_SCENARIOS: dict[str, GateCase] = {
    "gate_first_run": GateCase(dump=BASE, legacy="none"),
    # The first run after upgrading: dumps exist, manifests do not. They are
    # history, so the newest complete one is the baseline.
    "gate_legacy_bootstrap": GateCase(dump=BASE, legacy="base"),
    "gate_legacy_wipe": GateCase(dump=WIPED, legacy="base"),
    "gate_unreadable_legacy": GateCase(dump=BASE, legacy="garbage"),
    "gate_truncated_legacy": GateCase(dump=BASE, legacy="truncated"),
    "gate_tagged_legacy_ignored": GateCase(
        dump=BASE, legacy="base",
        tagged_dump=_counts(entries=0, facts=0, lessons=0)),
    "gate_small_drop": GateCase(dump=_counts(entries=90, slots=5), local=_GOOD),
    "gate_wipe_entries": GateCase(dump=WIPED, local=_GOOD, mirror=(),
                                  mirror_keep=1),
    "gate_wipe_another_bank": GateCase(dump=WIPED, local=_GOOD,
                                       target=("pgc", "mydb", "alice")),
    "gate_wipe_facts": GateCase(dump=_counts(facts=0), local=_GOOD),
    "gate_lessons_table_gone": GateCase(dump=NO_LESSONS, local=_GOOD),
    "gate_sticky": GateCase(dump=WIPED,
                            local=_GOOD + ((LATER_STAMP, "held", WIPED),)),
    "gate_accept": GateCase(dump=WIPED, local=_GOOD, accept=True),
    "gate_after_accept": GateCase(
        dump=WIPED, local=_GOOD + ((LATER_STAMP, "accepted", WIPED),)),
    "gate_mirror_baseline": GateCase(dump=WIPED, mirror=_GOOD, mirror_keep=1),
    "gate_mirror_orphan": GateCase(
        dump=_counts(entries=60), mirror=_GOOD, mirror_keep=1,
        mirror_orphans=((LATER_STAMP, "ok", _counts(entries=76)),)),
    "gate_same_folder": GateCase(dump=WIPED, legacy="base", same_folder=True),
    "gate_only_an_orphan": GateCase(
        dump=WIPED, legacy="none", mirror=(), mirror_dumps=False, mirror_keep=1,
        mirror_orphans=((LATER_STAMP, "ok", BASE),)),
    "gate_custom_threshold": GateCase(dump=_counts(entries=90), local=_GOOD,
                                      max_drop=5),
    "gate_daemon_down": GateCase(dump=BASE, daemon_down=True, legacy="none"),
    # A corrupt newest manifest is skipped, not trusted: the wipe is still
    # measured against the last good one.
    "gate_skips_unusable_manifest": GateCase(
        dump=WIPED, local=_GOOD, raw_local=((LATER_STAMP, ""),)),
    # Manifests exist but none is usable (0-byte, not an object with counts,
    # counts missing for the gated tables): fail CLOSED, even for a healthy
    # dump. Trusting "no baseline" here would mark a wipe "ok", and every
    # later run would compare against it.
    "gate_no_usable_baseline": GateCase(
        dump=BASE,
        local=((LATER_STAMP, "ok", {"public.dream_run_slots": 50}),),
        raw_local=((AGED_STAMP, ""), (BASELINE_STAMP, "{}"))),
    # A fresh worktree's empty out-dir, and a mirror that cannot be listed:
    # not "no history", so the gate fails closed and the backup still exits 0.
    "gate_unlistable_mirror": GateCase(dump=BASE, mirror=_GOOD,
                                       unlistable_mirror=True),
}
WIPE_SCENARIOS = ["gate_wipe_entries", "gate_wipe_facts",
                  "gate_lessons_table_gone"]


# ----------------------------------------------------------------------
# Static shape: the pipeline is gone, the marker check is there
# ----------------------------------------------------------------------

@pytest.mark.parametrize("script", [BACKUP_PS1, BACKUP_SH, MIGRATE_PG18_PS1],
                         ids=["ps1", "sh", "migrate-pg18"])
def test_dump_is_not_piped_into_gzip(script):
    """A ``pg_dump ... | gzip`` pipeline inside ``sh -c`` reports gzip's exit
    status, so pg_dump's failure is invisible to the caller."""
    text = script.read_text(encoding="utf-8")
    pipeline = re.search(r"pg_dump[^\n\"']*\|\s*gzip", text)
    assert pipeline is None, (
        f"{script.name} still pipes pg_dump into gzip inside the container "
        f"(sh has no pipefail, so the reported status is gzip's): "
        f"{pipeline.group(0) if pipeline else ''}")


@pytest.mark.parametrize("script", [BACKUP_PS1, BACKUP_SH], ids=["ps1", "sh"])
def test_artifact_is_checked_for_the_end_of_dump_marker(script):
    text = script.read_text(encoding="utf-8")
    assert MARKER in text, (
        f"{script.name} never verifies the dump reached PostgreSQL's "
        f"end-of-dump marker — a truncated dump passes the size check")


# ----------------------------------------------------------------------
# Scenario staging, shared by both concerns
# ----------------------------------------------------------------------

def _stage(root: Path, name: str, sql: str,
           *, mirror: bool = False) -> tuple[Path, Path, Path | None]:
    """Prepare one scenario's sandbox: the artifact ``docker cp`` will
    materialize, the out dir, and (for mirror scenarios) a mirror dir
    pre-seeded with older backups."""
    sdir = scenario_dir(root, name)
    artifact = sdir / "artifact.sql.gz"
    packed = bytearray(gzip.compress(sql.encode("utf-8")))
    if name == "damaged_byte":
        packed[-6] ^= 1  # its checksum, so that every line still unpacks
    artifact.write_bytes(packed)
    mirror_dir: Path | None = None
    if mirror:
        mirror_dir = sdir / "mirror"
        mirror_dir.mkdir(exist_ok=True)
        # Real, complete dumps: with no manifest anywhere, the row-count
        # gate reads the newest of them as its baseline.
        old_dump = gzip.compress(_dump_with(BASE).encode("utf-8"))
        for filename in OLD_MIRROR_FILES:
            (mirror_dir / filename).write_bytes(old_dump)
    return artifact, sdir / "out", mirror_dir


def _stage_gate(root: Path, name: str, case: GateCase) -> tuple[Path, Path, Path | None]:
    """Stage a gate scenario on top of ``_stage``: an aged local dump (so a
    rotation that runs is observable), the scenario's manifests, and the
    mirror's manifests beside its OLD_MIRROR_FILES."""
    artifact, out_dir, mirror = _stage(root, name, _dump_with(case.dump),
                                       mirror=case.mirror is not None)
    out_dir.mkdir(exist_ok=True)
    if case.legacy != "none":
        aged = out_dir / AGED_DUMP
        if case.legacy == "base":
            aged.write_bytes(gzip.compress(_dump_with(BASE).encode("utf-8")))
        elif case.legacy == "truncated":   # every table's rows, no end marker
            aged.write_bytes(gzip.compress(
                _dump_with(BASE).replace(f"-- {MARKER}", "").encode("utf-8")))
        else:
            aged.write_text("old", encoding="utf-8")
        old = time.time() - 30 * 86400
        os.utime(aged, (old, old))
    if case.tagged_dump is not None:
        (out_dir / TAGGED_DUMP).write_bytes(
            gzip.compress(_dump_with(case.tagged_dump).encode("utf-8")))
    for stamp, rotation, tables in case.local:
        (out_dir / _manifest_name(stamp)).write_text(
            _manifest_json(stamp, rotation, tables), encoding="utf-8")
    for stamp, text in case.raw_local:
        (out_dir / _manifest_name(stamp)).write_text(text, encoding="utf-8")
    if mirror is not None and not case.mirror_dumps:
        for file in mirror.iterdir():
            file.unlink()
    for stamp, rotation, tables in (case.mirror or ()) + case.mirror_orphans:
        (mirror / _manifest_name(stamp)).write_text(
            _manifest_json(stamp, rotation, tables), encoding="utf-8")
    for stamp, _, tables in case.mirror or ():
        (mirror / f"pseudolife_memory-{stamp}.sql.gz").write_bytes(
            gzip.compress(_dump_with(tables).encode("utf-8")))
    return artifact, out_dir, mirror


def _kinds(stamp: str) -> set[str]:
    return {f"pseudolife_memory-{stamp}.sql.gz", f"pseudolife_state-{stamp}.tgz"}


def _stage_own_files(root: Path, name: str) -> tuple[Path, Path, Path]:
    """Stage an own-files scenario: earlier backups in both folders."""
    artifact, out_dir, _ = _stage(root, name, _dump_with(BASE))
    mirror = out_dir.parent / "mirror"
    dump = gzip.compress(_dump_with(BASE).encode("utf-8"))
    for directory in (out_dir, mirror):
        directory.mkdir(exist_ok=True)
        for stamp, age in ((AGED_STAMP, 30 * 86400), (LATER_STAMP, 3600)):
            for filename in _kinds(stamp):
                (directory / filename).write_bytes(dump)
                then = time.time() - age
                os.utime(directory / filename, (then, then))
    if "same_folder" in name:
        mirror = out_dir
    if name.endswith("_tagged"):
        (mirror / TAGGED_DUMP).write_bytes(dump)
    return artifact, out_dir, mirror


def _set(stamp: str) -> set[str]:
    return _kinds(stamp) | {f"pseudolife_manifest-{stamp}.json"}


_TODAY = time.strftime("%Y%m%d") + "-000000"
CUT_STATE = "pseudolife_state-20260301-000000.tgz"
OLD_STATES = {f"pseudolife_state-{stamp}.tgz" for stamp in (AGED_STAMP, LATER_STAMP)}
IN_FLIGHT = {f"pseudolife_memory-{_TODAY}.sql.gz.part", f"pseudolife_state-{_TODAY}.tgz",
             f"pseudolife_manifest-{_TODAY}.json"}


def _stage_mirror(root: Path, name: str) -> tuple[Path, Path, Path]:
    """Two whole earlier sets in both folders, 30 days and one hour old."""
    wiped = name == "mirror_held"
    artifact, out_dir, _ = _stage(root, name, _dump_with(WIPED if wiped else BASE))
    mirror = (out_dir if name == "mirror_same_folder"
              else out_dir.parent / ("mirror [1] x" if name == "mirror_brackets" else "mirror"))
    dump = gzip.compress(_dump_with(BASE).encode("utf-8"))
    for directory in (out_dir, mirror):
        directory.mkdir(exist_ok=True)
        for stamp, age in ((AGED_STAMP, 30 * 86400), (LATER_STAMP, 3600)):
            for filename in _set(stamp):
                file = directory / filename
                file.write_bytes(_manifest_json(stamp, "ok", BASE).encode("utf-8")
                                 if filename.endswith(".json") else dump)
                os.utime(file, (time.time() - age,) * 2)
    if name.endswith("_tagged"):
        (mirror / TAGGED_DUMP).write_bytes(dump)
    if name == "mirror_later_dump":  # copied last, so by its time the youngest
        os.utime(mirror / f"pseudolife_memory-{AGED_STAMP}.sql.gz", (time.time() - 86400,) * 2)
        if os.name != "nt":  # and an old file whose name starts like it
            odd = mirror / f"pseudolife_memory-{LATER_STAMP}.sql.gz\ncopy.sql.gz"
            odd.write_bytes(dump)
            os.utime(odd, (time.time() - 30 * 86400,) * 2)
    if name == "mirror_in_flight":  # another run, waiting to rename its dump
        for filename in IN_FLIGHT:
            (mirror / filename).write_bytes(dump)
    if name == "mirror_extra_state":  # an earlier run got no further than this
        (mirror / "pseudolife_state-29990101-000000.tgz").write_bytes(dump)
    if name in NO_STATE:
        for stamp, age in ((AGED_STAMP, 30 * 86400), (LATER_STAMP, 3600)):
            piece = out_dir / f"pseudolife_state-{stamp}.tgz.part"
            piece.write_bytes(b"xx")
            os.utime(piece, (time.time() - age,) * 2)
    if name == "mirror_unwritable":
        mirror.chmod(0o555)
    if name in MIRROR_FAULTS:  # what a killed run left; cleared before the copy
        (mirror / OLD_PARTS[0]).write_bytes(b"x")
        os.utime(mirror / OLD_PARTS[0], (time.time() - 30 * 86400,) * 2)
    if name == "mirror_parts":
        for filename in [*OLD_PARTS, *FOREIGN_PARTS, *LIVE_PARTS]:
            (mirror / filename).write_bytes(b"x")
            age = 0 if filename in LIVE_PARTS else 30 * 86400
            os.utime(mirror / filename, (time.time() - age,) * 2)
    if name == "mirror_piece_wedged":  # a folder that is not empty: no delete takes it
        wedged = out_dir / f"pseudolife_state-{AGED_STAMP}.tgz.part"
        wedged.mkdir()
        (wedged / "x").write_bytes(b"x")
        refused = out_dir / "pseudolife_state-20250102-000000.tgz.part"
        refused.write_bytes(b"x")
        for old in (wedged, refused):
            os.utime(old, (time.time() - 30 * 86400,) * 2)
    if name == "mirror_last_state":  # everything is past -KeepDays
        for directory in (out_dir, mirror):
            (directory / CUT_STATE).write_bytes(dump[:-12])
            for file in directory.glob("pseudolife_*"):
                age = 30 if AGED_STAMP in file.name else 10
                os.utime(file, (time.time() - age * 86400,) * 2)
    return artifact, out_dir, mirror


def _ps1_setup(artifact: Path, *, env_keep: int | None, fail_dump: bool,
               daemon_data: Path, daemon_down: bool = False,
               fail_list_dir: Path | None = None,
               mirror: Path | None = None, no_state: str = "") -> str:
    env_line = (f"$env:PSEUDOLIFE_BACKUP_MIRROR_KEEP = '{env_keep}'"
                if env_keep is not None else
                "Remove-Item Env:\\PSEUDOLIFE_BACKUP_MIRROR_KEEP "
                "-ErrorAction SilentlyContinue")
    # The dump stub fails the way a killed pg_dump does: non-zero status from
    # the `docker exec sh -c "pg_dump ..."` call itself. The state-volume tar
    # goes through the same `exec ... sh` verb and must stay successful.
    dump_rc = 1 if fail_dump else 0
    # `docker cp` runs both ways: the dump and state tar come OUT of a
    # container (materialized from the prepared artifact), while the backup
    # record goes INTO the daemon (landed in daemon_data for inspection).
    daemon_rc = 1 if daemon_down else 0
    # Every scenario (re)sets the unlistable dir and the mirror, since the
    # proxies below are global and outlive the scenario in the shared batch.
    fail_list = str(fail_list_dir) if fail_list_dir else ""
    return f'''
{env_line}
$global:Artifact = "{artifact.as_posix()}"
$global:DaemonData = "{daemon_data.as_posix()}"
$global:FailListDir = '{fail_list}'
$global:Mirror = '{mirror or ""}'
$global:Fault = ''
$global:Calls = "{(daemon_data.parent / "calls.log").as_posix()}"
$global:StatePart = "none"
$global:Stuck = ${str("stuck" in no_state).lower()}
function global:Remove-Item {{
    [CmdletBinding()]
    param([Parameter(Position = 0)][string[]]$Path, [string[]]$LiteralPath,
          [Parameter(ValueFromPipeline)]$InputObject, [switch]$Force, [switch]$Recurse)
    process {{
        $target = if ($InputObject) {{ "$InputObject" }} else {{ "$Path$LiteralPath" }}
        if ($global:Stuck -and $target -like "*pseudolife_state-*" -and (Test-Path -LiteralPath $target) -and
            (Microsoft.PowerShell.Management\\Get-Item -LiteralPath $target).Length -eq 1) {{
            Write-Error "Access to the path '$target' is denied."
        }} elseif ($InputObject) {{
            $InputObject | Microsoft.PowerShell.Management\\Remove-Item -Force:$Force -Recurse:$Recurse
        }} else {{
            Microsoft.PowerShell.Management\\Remove-Item @PSBoundParameters
        }}
    }}
}}
# The fault that applies to this file on its way to, or on, the mirror.
function global:Get-Fault($operation, $file) {{
    $what, $kind = $global:Fault -split ':'
    if ($what -like "$operation-*" -and $file -like "*pseudolife_$kind*") {{ $what }}
}}
function global:Move-Item {{
    [CmdletBinding()]
    param([Parameter(Position = 0)][string]$Path, [string]$LiteralPath,
          [Parameter(Position = 1)][string]$Destination, [switch]$Force)
    if ("{no_state}" -eq "rename" -and $Destination -like "*pseudolife_state-*") {{ throw "Access to the path is denied." }}
    $fault = if ($global:Mirror -and $Destination.StartsWith($global:Mirror)) {{ Get-Fault rename "$Path$LiteralPath" }}
    if ($fault -eq "rename-once") {{ $global:Fault = '' }}
    if ($fault -notin "rename-error", "rename-once") {{ Microsoft.PowerShell.Management\\Move-Item @PSBoundParameters }}
    if ($fault) {{ throw "The specified network name is no longer available." }}
}}
function global:Copy-Item {{
    [CmdletBinding()]
    param([Parameter(Position = 0)][string]$Path, [string]$LiteralPath,
          [Parameter(Position = 1)][string]$Destination, [switch]$Force)
    $fault = if ($global:Mirror -and $Destination.StartsWith($global:Mirror)) {{ Get-Fault copy "$Path$LiteralPath" }}
    if ($fault) {{
        $to = if (Test-Path -LiteralPath $Destination -PathType Container) {{ Join-Path $Destination (Split-Path "$Path$LiteralPath" -Leaf) }} else {{ $Destination }}
        if ($fault -ne "copy-nothing") {{ [IO.File]::WriteAllText($to, "x") }}
        if ($fault -ne "copy-short") {{ throw "There is not enough space on the disk." }}
        return
    }}
    Microsoft.PowerShell.Management\\Copy-Item @PSBoundParameters
}}
function global:Get-ChildItem {{
    [CmdletBinding()]
    param([Parameter(Position = 0)][string[]]$Path, [string[]]$LiteralPath,
          [string]$Filter, [switch]$File)
    $target = if ($LiteralPath) {{ $LiteralPath }} else {{ $Path }}
    if ($global:FailListDir -and ($target -contains $global:FailListDir)) {{
        throw "simulated: cannot list $target"
    }}
    Microsoft.PowerShell.Management\\Get-ChildItem @PSBoundParameters
}}
function global:docker {{
    $global:LASTEXITCODE = 0
    $a = @($args | ForEach-Object {{ "$_" }})
    Add-Content -LiteralPath $global:Calls -Value "docker $($a -join ' ')"
    if ($a[0] -eq "exec" -and $a[2] -eq "sh") {{
        $global:LASTEXITCODE = if (($a -join " ") -match "pg_dump") {{ {dump_rc} }} else {{ {int(no_state == "tar")} }}
        return
    }}
    if ($a[0] -eq "cp" -and $a[2] -like "pseudolife-mcp-daemon:*") {{
        if ({daemon_rc}) {{ $global:LASTEXITCODE = {daemon_rc}; return }}
        New-Item -ItemType Directory -Force -Path $global:DaemonData | Out-Null
        Copy-Item -LiteralPath $a[1] -Force `
            -Destination (Join-Path $global:DaemonData ($a[2] -replace '^.*/', ''))
        return
    }}
    if ($a[0] -eq "cp" -and $a[1] -like "*pl_state-*") {{ $global:StatePart = $a[2] }}
    if ($a[0] -eq "exec" -and "$($a[2..4])" -like "rm -f /tmp/pl_state-*" -and (Test-Path -LiteralPath $global:StatePart)) {{
        Add-Content -LiteralPath $global:Calls -Value "removed in the container before the rename"
    }}
    if ("{no_state}" -like "copy*" -and $a[1] -like "*pl_state-*") {{
        [IO.File]::WriteAllText($a[2], "x"); $global:LASTEXITCODE = 1; return
    }}
    if ($a[0] -eq "cp") {{
        Copy-Item -LiteralPath $global:Artifact -Destination $a[2] -Force
        return
    }}
    if ($a[0] -eq "exec" -and $a[2] -eq "rm") {{ return }}
    throw "unexpected docker call: $($a -join ' ')"
}}
'''


def _sh_setup(artifact: Path, *, env_keep: int | None, fail_dump: bool,
              daemon_data: Path, daemon_down: bool = False,
              fail_list_dir: Path | None = None,
              mirror: Path | None = None, no_state: str = "") -> str:
    env_line = (f"export PSEUDOLIFE_BACKUP_MIRROR_KEEP={env_keep}"
                if env_keep is not None
                else "unset PSEUDOLIFE_BACKUP_MIRROR_KEEP || true")
    unlistable = ""
    if fail_list_dir:
        unlistable = f'''
export FAIL_LIST_DIR="{fail_list_dir.as_posix()}"
ls() {{
    for a in "$@"; do
        if [ "$a" = "$FAIL_LIST_DIR" ]; then
            echo "ls: cannot open directory '$a'" >&2; return 2
        fi
    done
    command ls "$@"
}}
export -f ls
'''
    if mirror:
        unlistable += f'''
export MIRROR="{mirror.as_posix()}"
# Prints the fault that applies to file $2 for operation $1 on the mirror.
fault_for() {{
    local kind="${{FAULT:-}}"; kind="${{kind#*:}}"
    case "${{FAULT:-}}" in "$1"-*) case "$2" in *pseudolife_$kind*) echo "${{FAULT%%:*}}" ;; esac ;; esac
}}
cp() {{
    local fault="" to="$2"
    case "$2" in "$MIRROR"/*) fault="$(fault_for copy "$1")" ;; esac
    [ -n "$fault" ] || {{ command cp "$@"; return; }}
    if [ -d "$to" ]; then to="$to/$(basename "$1")"; fi
    [ "$fault" = copy-nothing ] || printf x > "$to"
    [ "$fault" = copy-short ] || {{ echo "cp: No space left on device" >&2; return 1; }}
}}
mv() {{
    local fault="" to="${{*: -1}}"
    case "{no_state}$to" in rename*pseudolife_state-*) echo "mv: Permission denied" >&2; return 1 ;; esac
    case "$to" in "$MIRROR"/*) fault="$(fault_for rename "$to")" ;; esac
    if [ "$fault" = rename-once ]; then mkdir "${{MIRROR%/*}}/renamed-once" 2>/dev/null || fault=""; fi
    case "$fault" in rename-error | rename-once) ;; *) command mv "$@" || return ;; esac
    [ -z "$fault" ] || {{ echo "mv: Input/output error" >&2; return 1; }}
}}
rm() {{
    case "{no_state}${{*: -1}}" in copy-stuck*pseudolife_state-*)
        [ "$(wc -c < "${{*: -1}}")" -ne 1 ] || {{ echo "rm: Permission denied" >&2; return 1; }} ;;
    esac
    command rm "$@"
}}
export -f fault_for cp mv rm
'''
    return f'''
{env_line}{unlistable}
export ART="{artifact.as_posix()}"
export DAEMON_DATA="{daemon_data.as_posix()}"
export CALLS="{(daemon_data.parent / "calls.log").as_posix()}"
docker() {{
    echo "docker $*" >> "$CALLS"
    if [ "$1" = "exec" ] && [ "$3" = "sh" ]; then
        case "$*" in *pg_dump*) return {1 if fail_dump else 0} ;; esac
        return {int(no_state == "tar")}
    elif [ "$1" = "cp" ]; then
        case "$3" in
            pseudolife-mcp-daemon:*)
                [ {1 if daemon_down else 0} -eq 0 ] || return 1
                mkdir -p "$DAEMON_DATA" && cp "$2" "$DAEMON_DATA/${{3##*/}}" ;;
            *) case "$2" in *pl_state-*) echo "$3" > "$CALLS.part" ;; esac
               case "{no_state}$2" in cancel*pl_state-*) printf x > "$3"; kill -TERM $$; return 1 ;; esac
               case "{no_state}$2" in copy*pl_state-*) printf x > "$3"; return 1 ;; esac
               cp "$ART" "$3" ;;
        esac
    elif [ "$1" = "exec" ] && [ "$3" = "rm" ]; then
        case "$5" in /tmp/pl_state-*) [ ! -e "$(cat "$CALLS.part" 2>/dev/null)" ] || echo "removed in the container before the rename" >> "$CALLS" ;; esac
    else echo "unexpected docker call: $*" >&2; return 1; fi
}}
export -f docker
'''


def _ps1_value(value: object) -> str:
    return "''" if value == "" else str(value)


def _ps1_scenarios(root: Path) -> list[Scenario]:
    scenarios = []
    for name, (sql, fail_dump) in INTEGRITY_SCENARIOS.items():
        artifact, out_dir, _ = _stage(root, name, sql)
        setup = _ps1_setup(artifact, env_keep=None, fail_dump=fail_dump,
                           daemon_data=out_dir.parent / "daemon_data")
        invoke = f'& "{BACKUP_PS1}" -OutDir "{out_dir.as_posix()}"'
        scenarios.append(Scenario(name, setup, invoke))
    for name, (mirror_keep, env_keep) in MIRROR_SCENARIOS.items():
        artifact, out_dir, mirror = _stage(root, name, _dump_with(BASE),
                                           mirror=True)
        setup = _ps1_setup(artifact, env_keep=env_keep, fail_dump=False,
                           daemon_data=out_dir.parent / "daemon_data")
        args = f'-OutDir "{out_dir}" -MirrorDir "{mirror}"'
        if mirror_keep is not None:
            args += f" -MirrorKeep {mirror_keep}"
        scenarios.append(Scenario(name, setup, f'& "{BACKUP_PS1}" {args}'))
    for name, (keep_days, mirror_keep) in OWN_FILES_SCENARIOS.items():
        artifact, out_dir, mirror = _stage_own_files(root, name)
        setup = _ps1_setup(artifact, env_keep=None, fail_dump=False,
                           daemon_data=out_dir.parent / "daemon_data")
        args = f'-OutDir "{out_dir}" -MirrorDir "{mirror}" -KeepDays {_ps1_value(keep_days)}'
        if mirror_keep is not None:
            args += f" -MirrorKeep {_ps1_value(mirror_keep)}"
        scenarios.append(Scenario(name, setup, f'& "{BACKUP_PS1}" {args}'))
    for name, (fault, keep) in {**MIRROR_FAULTS, **{n: ("", k) for n, k in MIRROR_CASES.items()}}.items():
        artifact, out_dir, mirror = _stage_mirror(root, name)
        setup = _ps1_setup(artifact, env_keep=None, fail_dump=False, mirror=mirror,
                           daemon_data=out_dir.parent / "daemon_data", no_state=STATE_FAULT.get(name, ""))
        folder = "Nodrive:/mirror" if name == "mirror_gone" else mirror
        run = f'& "{BACKUP_PS1}" -OutDir "{out_dir}" -MirrorDir "{folder}" -MirrorKeep {keep}'
        if name == "mirror_calendar":  # another machine's dump of today, while this user's calendar is 543 years ahead
            run = ("& { $was = [cultureinfo]::CurrentCulture; $c = [cultureinfo]::new('th-TH'); "
                   "$c.DateTimeFormat.Calendar = [Globalization.ThaiBuddhistCalendar]::new(); [cultureinfo]::CurrentCulture = $c; "
                   f"try {{ [IO.File]::WriteAllText(\"{(mirror / 'pseudolife_memory-').as_posix()}$([DateTime]::Now.ToString('yyyyMMdd', [cultureinfo]::InvariantCulture))-000000.sql.gz.part\", 'x'); "
                   f"{run} }} finally {{ [cultureinfo]::CurrentCulture = $was }} }}")
        if fault:
            run = (f"& {{ $global:Fault = '{fault}'; {run}; (Microsoft.PowerShell.Management\\Get-ChildItem -LiteralPath '{mirror}').Name | "
                   f"Set-Content '{out_dir.parent / 'first.txt'}'; $global:Fault = ''; Start-Sleep 1.1; {run} }}")
        scenarios.append(Scenario(name, setup, run))
    for name, case in GATE_SCENARIOS.items():
        artifact, out_dir, mirror = _stage_gate(root, name, case)
        setup = _ps1_setup(artifact, env_keep=None, fail_dump=False,
                           daemon_data=out_dir.parent / "daemon_data",
                           daemon_down=case.daemon_down,
                           fail_list_dir=mirror if case.unlistable_mirror else None)
        args = f'-OutDir "{out_dir}"'
        if mirror is not None:
            args += f' -MirrorDir "{mirror}"'
        if case.same_folder:
            args += f' -MirrorDir "{out_dir.as_posix()}/../{out_dir.name}"'
        if case.mirror_keep is not None:
            args += f" -MirrorKeep {case.mirror_keep}"
        if case.accept:
            args += " -AcceptRowDrop"
        if case.max_drop is not None:
            args += f" -MaxRowDropPercent {case.max_drop}"
        if case.target is not None:
            args += " -Container '{}' -Db '{}' -User '{}'".format(*case.target)
        scenarios.append(Scenario(name, setup, f'& "{BACKUP_PS1}" {args}'))
    return scenarios


def _sh_value(value: object) -> str:
    return "" if value == "$null" else str(value)


def _sh_scenarios(root: Path) -> list[Scenario]:
    scenarios = []
    for name, (sql, fail_dump) in INTEGRITY_SCENARIOS.items():
        artifact, out_dir, _ = _stage(root, name, sql)
        setup = _sh_setup(artifact, env_keep=None, fail_dump=fail_dump,
                          daemon_data=out_dir.parent / "daemon_data")
        invoke = f'bash "{BACKUP_SH.as_posix()}" --out-dir "{out_dir.as_posix()}"'
        scenarios.append(Scenario(name, setup, invoke))
    for name, (mirror_keep, env_keep) in MIRROR_SCENARIOS.items():
        artifact, out_dir, mirror = _stage(root, name, _dump_with(BASE),
                                           mirror=True)
        setup = _sh_setup(artifact, env_keep=env_keep, fail_dump=False,
                          daemon_data=out_dir.parent / "daemon_data")
        args = (f'--out-dir "{out_dir.as_posix()}" '
                f'--mirror-dir "{mirror.as_posix()}"')
        if mirror_keep is not None:
            args += f" --mirror-keep {mirror_keep}"
        invoke = f'bash "{BACKUP_SH.as_posix()}" {args}'
        scenarios.append(Scenario(name, setup, invoke))
    for name, (keep_days, mirror_keep) in OWN_FILES_SCENARIOS.items():
        artifact, out_dir, mirror = _stage_own_files(root, name)
        setup = _sh_setup(artifact, env_keep=None, fail_dump=False,
                          daemon_data=out_dir.parent / "daemon_data")
        args = (f'--out-dir "{out_dir.as_posix()}" '
                f'--mirror-dir "{mirror.as_posix()}" --keep-days "{_sh_value(keep_days)}"')
        if mirror_keep is not None:
            args += f' --mirror-keep "{_sh_value(mirror_keep)}"'
        scenarios.append(Scenario(
            name, setup, f'bash "{BACKUP_SH.as_posix()}" {args}'))
    for name, (fault, keep) in {**MIRROR_FAULTS, **{n: ("", k) for n, k in MIRROR_CASES.items()}}.items():
        artifact, out_dir, mirror = _stage_mirror(root, name)
        setup = _sh_setup(artifact, env_keep=None, fail_dump=False, mirror=mirror,
                          daemon_data=out_dir.parent / "daemon_data", no_state=STATE_FAULT.get(name, ""))
        folder = artifact / "mirror" if name == "mirror_gone" else mirror  # below a file
        # Before 5.1, bash cannot read the script in POSIX mode.
        posix = '$([ "${BASH_VERSINFO[0]}" -lt 5 ] || echo POSIXLY_CORRECT=1)' if name == "mirror_unwritable" else ""
        run = (f'env {posix} bash "{BACKUP_SH.as_posix()}" --out-dir "{out_dir.as_posix()}" '
               f'--mirror-dir "{folder.as_posix()}" --mirror-keep {keep}')
        if fault:
            run = (f"export FAULT='{fault}'; {run}; ls -1 '{mirror.as_posix()}' > '{(out_dir.parent / 'first.txt').as_posix()}'; "
                   f"export FAULT=; sleep 1.1; {run}")
        scenarios.append(Scenario(name, setup, run))
    for name, case in GATE_SCENARIOS.items():
        artifact, out_dir, mirror = _stage_gate(root, name, case)
        setup = _sh_setup(artifact, env_keep=None, fail_dump=False,
                          daemon_data=out_dir.parent / "daemon_data",
                          daemon_down=case.daemon_down,
                          fail_list_dir=mirror if case.unlistable_mirror else None)
        args = f'--out-dir "{out_dir.as_posix()}"'
        if mirror is not None:
            args += f' --mirror-dir "{mirror.as_posix()}"'
        if case.same_folder:
            args += f' --mirror-dir "{out_dir.as_posix()}/../{out_dir.name}"'
        if case.mirror_keep is not None:
            args += f" --mirror-keep {case.mirror_keep}"
        if case.accept:
            args += " --accept-row-drop"
        if case.max_drop is not None:
            args += f" --max-row-drop-percent {case.max_drop}"
        if case.target is not None:
            args += " --container '{}' --db '{}' --user '{}'".format(*case.target)
        scenarios.append(Scenario(
            name, setup, f'bash "{BACKUP_SH.as_posix()}" {args}'))
    return scenarios


@pytest.fixture(scope="module")
def ps1_batch(tmp_path_factory):
    if PWSH is None:
        pytest.skip("PowerShell not on PATH")
    root = tmp_path_factory.mktemp("backup_ps1")
    return run_ps1_batch(root, _ps1_scenarios(root), env=hermetic_env())


@pytest.fixture(scope="module")
def sh_batch(tmp_path_factory):
    if BASH is None:
        pytest.skip("bash not available")
    root = tmp_path_factory.mktemp("backup_sh")
    return run_sh_batch(root, _sh_scenarios(root), env=hermetic_env())


@pytest.fixture(params=["ps1", "sh"])
def run_backup(request):
    """Look up one dump state's run for the script variant under test.
    Call as ``run_backup("truncated")``; returns (result, out_dir)."""
    batch = request.getfixturevalue(f"{request.param}_batch")

    def get(name: str):
        res = batch[name]
        return res, res.dir / "out"

    return get


@pytest.fixture(params=["ps1", "sh"])
def backup(request):
    """Look up one mirror scenario's run for the script variant under test.
    Call as ``backup("mirror_keep_2")``; returns (result, out_dir, mirror)."""
    batch = request.getfixturevalue(f"{request.param}_batch")

    def get(name: str):
        res = batch[name]
        staged = [*res.dir.glob("mirror*"), res.dir / "out"]  # none: the mirror is the folder
        return res, res.dir / "out", staged[0]

    return get


# ----------------------------------------------------------------------
# Execution: a truncated dump must fail the backup
# ----------------------------------------------------------------------

def test_a_failing_dump_fails_the_backup(run_backup):
    """The other half of #172, and the half a text search cannot pin: when
    the dump command itself reports failure, the script must stop there —
    not copy out whatever the container happened to leave behind.

    Without this, deleting the ``$LASTEXITCODE`` / ``if !`` check would leave
    every other test in this file green, because they all pair a successful
    stub with a good artifact.
    """
    res, out_dir = run_backup("failing_dump")
    out = res.stdout + res.stderr
    assert res.returncode != 0, (
        "a failed pg_dump was reported as a successful backup:\n" + out)
    assert "pg_dump failed" in out.lower(), out
    assert list(out_dir.glob("pseudolife_memory-*")) == [], (
        "a failed dump still produced an artifact:\n" + out)


def test_truncated_dump_fails_the_backup(run_backup):
    """The reported defect: valid gzip, non-empty, silently truncated."""
    res, out_dir = run_backup("truncated")
    out = res.stdout + res.stderr
    assert res.returncode != 0, (
        "a truncated dump was accepted as a good backup:\n" + out)
    assert "truncated" in out.lower() or "incomplete" in out.lower(), out


def test_truncated_dump_does_not_masquerade_as_the_newest_backup(run_backup):
    """``restore.ps1`` and the rotation both glob ``*.sql.gz``: a rejected
    artifact must not sit there looking like the newest good backup."""
    res, out_dir = run_backup("truncated")
    assert res.returncode != 0
    left = list(out_dir.glob("pseudolife_memory-*.sql.gz"))
    assert left == [], (
        f"a rejected backup was left where restore would pick it up: {left}")


def test_a_quoted_marker_inside_copy_data_is_not_the_end(run_backup):
    """The marker only counts outside COPY data. A dump killed right after
    rows that quote it — even a single-column row that is exactly the marker
    line — is still truncated. (The pre-gate tail check accepted this.)"""
    res, out_dir = run_backup("quoted_marker")
    assert res.returncode != 0, (
        "a truncated dump passed because a data row quoted the marker:\n"
        + res.stdout + res.stderr)
    assert list(out_dir.glob("pseudolife_memory-*.sql.gz")) == [], res.detail()


def test_a_damaged_dump_fails_the_backup(run_backup):
    """The last line of a damaged file can still unpack."""
    res, out_dir = run_backup("damaged_byte")
    assert res.returncode != 0 and "INCOMPLETE" in res.stdout + res.stderr, res.detail()
    assert list(out_dir.glob("pseudolife_memory-*.sql.gz")) == [], res.detail()


def test_complete_dump_still_succeeds(run_backup):
    """The happy path must keep working."""
    res, out_dir = run_backup("complete")
    out = res.stdout + res.stderr
    assert res.returncode == 0, out
    assert len(list(out_dir.glob("pseudolife_memory-*.sql.gz"))) == 1, out


# ----------------------------------------------------------------------
# Execution: count-based mirror retention
# ----------------------------------------------------------------------

def _mirror_names(mirror: Path) -> list[str]:
    return sorted(p.name for p in mirror.glob("pseudolife_memory-*.sql.gz"))


def test_mirror_keep_retains_newest_n_by_name(backup):
    res, out_dir, mirror = backup("mirror_keep_2")
    assert res.returncode == 0, res.detail()
    names = _mirror_names(mirror)
    # The just-created backup sorts newest; next is the newest pre-seeded
    # file. The two older pre-seeds are gone.
    assert len(names) == 2, str(names) + res.detail()
    assert names[0] == "pseudolife_memory-20260712-225543.sql.gz", names
    assert names[1] not in OLD_MIRROR_FILES, names
    assert [names[1]] == _mirror_names(out_dir), names


def test_mirror_keep_env_var_is_honored(backup):
    res, out_dir, mirror = backup("env_keep_2")
    assert res.returncode == 0, res.detail()
    assert len(_mirror_names(mirror)) == 2, res.detail()


def test_default_stays_age_based(backup):
    # Without the knob, freshly-written pre-seeds are inside the KeepDays
    # window and must all survive (the pre-knob behavior, unchanged).
    res, out_dir, mirror = backup("default_age_based")
    assert res.returncode == 0, res.detail()
    assert len(_mirror_names(mirror)) == len(OLD_MIRROR_FILES) + 1, res.detail()


def test_primary_backups_are_not_count_rotated(backup):
    # MirrorKeep governs the MIRROR only: the primary out-dir keeps its
    # age-based rotation regardless.
    res, out_dir, mirror = backup("mirror_keep_1")
    assert res.returncode == 0, res.detail()
    primaries = list(out_dir.glob("pseudolife_memory-*.sql.gz"))
    assert len(primaries) == 1, res.detail()   # the new dump, untouched
    assert len(_mirror_names(mirror)) == 1, res.detail()  # mirror rotated to 1


# ----------------------------------------------------------------------
# Execution: a run never removes the files it wrote
# ----------------------------------------------------------------------

def _earlier_and_own(directory: Path) -> tuple[set[str], set[str]]:
    """The dumps and state tars left in ``directory``: staged, this run's."""
    names = {p.name for p in directory.iterdir()
             if p.name.startswith(("pseudolife_memory-", "pseudolife_state-"))}
    staged = _kinds(AGED_STAMP) | _kinds(LATER_STAMP) | {TAGGED_DUMP}
    return names & staged, names - staged


@pytest.mark.parametrize("name", [n for n in OWN_FILES_SCENARIOS
                                  if not any(w in n for w in ("negative", "refused", "same_folder", "half", "keep_huge"))])
def test_a_run_never_removes_the_files_it_wrote(backup, name):
    """``-KeepDays 0``, and a mirror count filled by dumps whose names sort
    above every stamp, used to remove this run's files too, after printing
    them as written and with exit 0."""
    res, out_dir, mirror = backup(name)
    assert res.returncode == 0, res.detail()
    assert "mirror failed" not in res.stdout + res.stderr, res.detail()
    for directory in (out_dir, mirror):
        _, own = _earlier_and_own(directory)
        assert len(own) == 2, f"{directory.name}: {own}" + res.detail()
        manifests = list(directory.glob("pseudolife_manifest-*.json"))
        assert len(manifests) == 1, f"{directory.name}: {manifests}" + res.detail()


def test_rotation_still_removes_what_is_older_than_keep_days(backup):
    """The near miss: with one day, the 30-day-old files go and the
    hour-old ones stay, in both folders."""
    res, out_dir, mirror = backup("own_keep_1")
    for directory in (out_dir, mirror):
        earlier, _ = _earlier_and_own(directory)
        assert earlier == _kinds(LATER_STAMP), directory.name + res.detail()


@pytest.mark.parametrize("name", ["own_keep_negative", "own_keep_negative_fraction"])
def test_a_negative_keep_days_is_refused_before_anything_changes(backup, name):
    """-7, typed for 7, removed every earlier backup in both folders. So does
    -0.4, which PowerShell rounds to 0."""
    res, out_dir, mirror = backup(name)
    assert res.returncode != 0 and "0 or more, got -" in res.stderr.replace("'", ""), res.detail()
    for directory in (out_dir, mirror):
        names = {p.name for p in directory.iterdir()}
        assert names == _kinds(AGED_STAMP) | _kinds(LATER_STAMP), directory.name + res.detail()


@pytest.mark.parametrize("name", [n for n in OWN_FILES_SCENARIOS if "refused" in n])
def test_a_value_that_is_no_number_for_the_option_is_refused(backup, name):
    """Before anything is written, and the message names the option."""
    res, out_dir, mirror = backup(name)
    option = "MirrorKeep mirror-keep" if "mirror" in name else "KeepDays keep-days"
    said = " ".join(res.stderr.split())
    assert res.returncode != 0 and "must be" in said and any(o in said for o in option.split()), res.detail()
    for directory in (out_dir, mirror):
        names = {p.name for p in directory.iterdir()}
        assert names == _kinds(AGED_STAMP) | _kinds(LATER_STAMP), directory.name + res.detail()


def test_keep_days_takes_a_fraction(backup):
    """Half a day spares the hour-old files. macOS's find takes whole days only."""
    res, out_dir, mirror = backup("own_keep_half")
    refused = "whole number" in res.stderr
    assert res.returncode == 0 or (refused and sys.platform == "darwin"), res.detail()
    for directory in (out_dir, mirror):
        earlier, _ = _earlier_and_own(directory)
        assert earlier == _kinds(LATER_STAMP) | (_kinds(AGED_STAMP) if refused else set()), directory.name + res.detail()


def test_a_huge_number_removes_nothing(backup):
    """More days than there have been, or more files than a mirror holds
    (backup.ps1 refuses that one, backup.sh takes it)."""
    res, out_dir, mirror = backup("own_keep_huge")
    assert res.returncode == 0, res.detail()
    for directory in (out_dir, mirror):
        earlier, own = _earlier_and_own(directory)
        assert earlier == _kinds(AGED_STAMP) | _kinds(LATER_STAMP) and len(own) == 2, directory.name + res.detail()
    res, _, mirror = backup("own_mirror_keep_huge")
    earlier, _ = _earlier_and_own(mirror)
    assert earlier == _kinds(AGED_STAMP) | _kinds(LATER_STAMP), res.detail()


def test_a_number_with_a_plus_sign_still_works(backup):
    res, out_dir, mirror = backup("own_keep_signed")
    for directory in (out_dir, mirror):
        earlier, _ = _earlier_and_own(directory)
        assert earlier == _kinds(LATER_STAMP), directory.name + res.detail()


def test_a_tagged_mirror_dump_does_not_displace_the_new_copy(backup):
    """The count still holds for the rest: the newest name stays, the
    dated earlier ones go, and this run's copy stays beside it."""
    res, _, mirror = backup("own_mirror_keep_1_tagged")
    earlier, _ = _earlier_and_own(mirror)
    assert earlier == {TAGGED_DUMP}, res.detail()


def test_a_mirror_that_is_the_backup_folder_never_costs_the_backup(backup):
    """The copy onto itself fails, and must not be taken for a broken piece."""
    res, out_dir, _ = backup("own_same_folder_tagged")
    assert res.returncode == 0, res.detail()
    _, own = _earlier_and_own(out_dir)
    assert len(own) == 2 and len(list(out_dir.glob("pseudolife_manifest-*.json"))) == 1, res.detail()


# ----------------------------------------------------------------------
# Execution: a failed copy to the mirror costs nothing there (#2513)
# ----------------------------------------------------------------------

EARLIER = _set(AGED_STAMP) | _set(LATER_STAMP)
ENDS_WELL = ["fault_rename_reply_lost", "fault_rename_once"]


def _first_run(res) -> set[str]:
    """What the failing run left on the mirror, beside the earlier files."""
    names = set(res.lines("first.txt"))
    assert EARLIER <= names, f"lost: {EARLIER - names}" + res.detail()
    return names - EARLIER - {TAGGED_DUMP}


def _assert_whole_sets(mirror: Path, res) -> None:
    """Every dump of a run stands there whole, with its state archive and
    manifest, and nothing half-written stays."""
    names = {p.name for p in mirror.iterdir()}
    assert not [n for n in names if n.endswith(".part")], str(names) + res.detail()
    for file in mirror.glob("pseudolife_memory-*.sql.gz"):
        assert MARKER.encode() in gzip.decompress(file.read_bytes()), file.name + res.detail()
        stamp = file.name.removeprefix("pseudolife_memory-").removesuffix(".sql.gz")
        assert file.name == TAGGED_DUMP or _set(stamp) <= names, f"{file.name} in {names}" + res.detail()


@pytest.mark.parametrize("name", [n for n in MIRROR_FAULTS if n not in ENDS_WELL])
def test_a_run_that_fails_on_the_mirror_costs_nothing_there(backup, name):
    res, out_dir, _ = backup(name)
    left = _first_run(res)
    if name == "fault_rename_dump":  # a set that lacks its dump is no backup
        assert sorted(n.split("-")[0] for n in left) == ["pseudolife_manifest", "pseudolife_state"], res.detail()
    else:
        assert left == set(), res.detail()
    said = res.stdout + res.stderr
    # Why it failed, and what is there now, with its size.
    why = {"copy-short": ["is not complete"], "rename-error": ["Input/output error", "network name"]}
    why = why.get(MIRROR_FAULTS[name][0].split(":")[0], ["No space left", "not enough space"])
    assert "mirror failed" in said and any(w in said for w in why), res.detail()
    size = len(gzip.compress(_dump_with(BASE).encode("utf-8")))
    assert re.search(rf"pseudolife_memory-{LATER_STAMP}\.sql\.gz\s+\({size}\s+bytes\)", said), res.detail()
    # The backup folder is not affected: both runs' own sets are there.
    own = {p.name for p in out_dir.glob("pseudolife_memory-*.sql.gz")} - EARLIER
    assert len(own) == 2, res.detail()


@pytest.mark.parametrize("name", list(MIRROR_FAULTS))
def test_the_next_run_after_a_failure_succeeds(backup, name):
    res, out_dir, mirror = backup(name)
    assert res.returncode == 0, res.detail()
    _assert_whole_sets(mirror, res)
    newest = max(p.name for p in out_dir.glob("pseudolife_memory-2*.sql.gz"))
    assert (mirror / newest).exists(), res.detail()
    keep = MIRROR_FAULTS[name][1]
    dumps = list(mirror.glob("pseudolife_memory-*.sql.gz"))
    # By age the hour-old set stays; tagged dumps fill the number, so one more.
    assert len(dumps) == (keep or 2) + name.endswith("_tagged"), res.detail()


@pytest.mark.parametrize("name", ENDS_WELL)
def test_a_rename_that_ends_well_counts_as_done(backup, name):
    res, _, _ = backup(name)
    names = set(res.lines("first.txt"))
    own = names - EARLIER
    assert len(own) == 3 and not any(n.endswith(".part") for n in own), res.detail()
    assert _set(AGED_STAMP).isdisjoint(names), "not rotated" + res.detail()
    assert "mirror failed" not in res.stdout + res.stderr, res.detail()


def test_only_old_leftovers_of_these_scripts_are_cleared(backup):
    """By their exact names and the file's own time: a file that is not ours,
    or that somebody wrote to this week, stays."""
    res, _, mirror = backup("mirror_parts")
    parts = {p.name for p in mirror.iterdir() if ".part" in p.name}
    assert parts == {*FOREIGN_PARTS, *LIVE_PARTS}, res.detail()


@pytest.mark.parametrize("name", ["mirror_state_cut", "mirror_state_stuck"])
def test_a_piece_of_a_state_archive_goes_at_once_or_ages_out(backup, name):
    """It would only fill the disk. One that cannot be removed keeps its .part
    ending and goes later, as a rejected dump does."""
    res, out_dir, _ = backup(name)
    pieces = {p.name for p in out_dir.glob("pseudolife_state-*.part")}
    assert f"pseudolife_state-{LATER_STAMP}.tgz.part" in pieces, res.detail()
    assert f"pseudolife_state-{AGED_STAMP}.tgz.part" not in pieces, res.detail()
    assert len(pieces) == (2 if name == "mirror_state_stuck" else 1), res.detail()


def test_a_whole_archive_that_gets_no_name_is_no_piece(backup):
    """The copy is good, only the rename was refused: it is kept."""
    res, out_dir, mirror = backup("mirror_state_unnamed")
    assert res.returncode == 0 and "STATE VOLUME NOT BACKED UP" in res.stdout + res.stderr, res.detail()
    whole, = out_dir.glob("pseudolife_state-*.tgz.part")
    assert whole.read_bytes() == (res.dir / "artifact.sql.gz").read_bytes(), res.detail()
    assert len({p.name for p in mirror.iterdir()} - EARLIER) == 2, res.detail()


def test_an_old_file_that_cannot_be_removed_only_warns(backup):
    """The mirror step and the record in the daemon still follow."""
    res, out_dir, mirror = backup("mirror_piece_wedged")
    said = " ".join((res.stdout + res.stderr).split())
    assert res.returncode == 0 and "could not remove older backups from" in said, res.detail()
    assert len({p.name for p in mirror.iterdir()}) == 3, res.detail()
    assert (out_dir.parent / "daemon_data" / "last-backup.json").exists(), res.detail()


def test_a_run_without_a_state_archive_removes_none(backup):
    """So the last whole one stays, whatever its age, without having to tell
    which one that is: an old one may be cut, unreadable just now, or carry a
    date from another calendar."""
    res, out_dir, mirror = backup("mirror_last_state")
    assert res.returncode == 0 and "STATE VOLUME NOT BACKED UP" in res.stdout + res.stderr, res.detail()
    for directory in (out_dir, mirror):
        states = {p.name for p in directory.glob("pseudolife_state-*")}
        assert states == OLD_STATES | {CUT_STATE}, directory.name + res.detail()
        assert len(list(directory.glob("pseudolife_memory-*.sql.gz"))) == 1, directory.name + res.detail()


def test_the_container_file_goes_before_the_archive_gets_its_name(backup):
    """A run cancelled in between would leave it in the container."""
    res, _, _ = backup("mirror_in_flight")
    assert "removed in the container before the rename" in res.lines("calls.log"), res.detail()


@pytest.mark.parametrize("name", list(NO_STATE))
def test_the_state_archive_does_not_stay_in_the_container(backup, name):
    """Removed there whatever became of it here: every failing run would leave
    another one in the container's /tmp."""
    res, _, _ = backup(name)
    calls = res.lines("calls.log")
    assert any(re.search(r"^docker exec pseudolife-mcp-daemon rm -f /tmp/pl_state-", c) for c in calls), str(calls) + res.detail()


def test_a_run_with_its_own_state_archive_still_rotates_the_old_ones(backup):
    """The near miss: by age in both folders, and by number on the mirror."""
    res, out_dir, mirror = backup("own_keep_1")
    for directory in (out_dir, mirror):
        states = {p.name for p in directory.glob("pseudolife_state-*")}
        assert len(states) == 2 and states & OLD_STATES == {f"pseudolife_state-{LATER_STAMP}.tgz"}, directory.name + res.detail()
    res, _, mirror = backup("mirror_brackets")  # -MirrorKeep 1
    states = {p.name for p in mirror.glob("pseudolife_state-*")}
    assert len(states) == 1 and not states & OLD_STATES, res.detail()


def test_a_cancelled_run_leaves_nothing_in_the_container(request):
    """backup.sh, stopped while the archive is being copied. backup.ps1 has a
    finally block there."""
    res = request.getfixturevalue("sh_batch")["mirror_cancelled"]
    assert res.returncode != 0, res.detail()
    calls = res.lines("calls.log")
    assert calls[-1].startswith("docker exec pseudolife-mcp-daemon rm -f /tmp/pl_state-") or \
        calls[-2].startswith("docker exec pseudolife-mcp-daemon rm -f /tmp/pl_state-"), str(calls) + res.detail()


def test_a_run_in_another_calendar_spares_a_live_dump(request):
    """Two machines on one mirror, one of which counts years from the Buddha."""
    res = request.getfixturevalue("ps1_batch")["mirror_calendar"]
    assert res.returncode == 0, res.detail()
    names = [p.name for p in (res.dir / "mirror").iterdir()]
    years = {f"pseudolife_memory-{time.localtime().tm_year + d + 543}" for d in (-1, 0)}  # the run may cross New Year
    assert [n for n in names if n[:22] in years], "not in that calendar" + str(names) + res.detail()
    assert [n for n in names if n.endswith("-000000.sql.gz.part")], str(names) + res.detail()


def test_a_mirror_that_is_the_backup_folder_is_skipped(backup):
    """It used to be rotated by the mirror's number (backup.sh)."""
    res, out_dir, _ = backup("mirror_same_folder")
    names = {p.name for p in out_dir.iterdir()}
    assert res.returncode == 0 and _set(LATER_STAMP) <= names, res.detail()
    assert len([n for n in names if n.startswith("pseudolife_memory-")]) == 2, res.detail()
    assert not [n for n in names if n.endswith(".part")], res.detail()
    assert "is the backup folder itself" in res.stdout + res.stderr, res.detail()


@pytest.mark.parametrize("name", ["mirror_gone", "mirror_unwritable"])
def test_a_mirror_that_cannot_be_used_only_warns(backup, name):
    """An unplugged drive, a folder that cannot be made, or one that refuses
    the write (backup.sh in bash's POSIX mode, where that can end the script):
    the backup and its record in the daemon still complete."""
    if name == "mirror_unwritable" and (os.name == "nt" or os.geteuid() == 0):
        pytest.skip("the folder's mode does not stop this user")
    res, out_dir, _ = backup(name)
    said = res.stdout + res.stderr
    assert res.returncode == 0 and "mirror failed" in said, res.detail()
    assert name == "mirror_gone" or "denied" in said, res.detail()
    assert len({p.name for p in out_dir.iterdir()} - EARLIER) == 3, res.detail()
    assert (out_dir.parent / "daemon_data" / "last-backup.json").exists(), res.detail()


def test_the_rotation_leaves_a_set_that_is_still_being_copied(backup):
    """Its dump would arrive to find its state archive and manifest gone."""
    res, _, mirror = backup("mirror_in_flight")
    names = {p.name for p in mirror.iterdir()}
    assert IN_FLIGHT <= names, res.detail()
    assert len(names - IN_FLIGHT) == 3 and not names & EARLIER, res.detail()


def test_a_mirror_folder_with_brackets_in_its_name_works(backup):
    """backup.ps1 used to copy there, but never removed an older backup."""
    res, _, mirror = backup("mirror_brackets")
    _assert_whole_sets(mirror, res)
    names = {p.name for p in mirror.iterdir()}
    assert len(names) == 3 and not names & EARLIER, res.detail()


@pytest.mark.parametrize("name", list(NO_STATE))
def test_without_a_state_archive_the_set_is_dump_and_manifest(backup, name):
    """A piece of an archive is none, also when it cannot be removed: no name
    a restore, the mirror or the rotation would take for a whole one."""
    res, out_dir, mirror = backup(name)
    assert "STATE VOLUME NOT BACKED UP" in res.stdout + res.stderr, res.detail()
    assert {p.name for p in out_dir.glob("pseudolife_state-*.tgz")} == OLD_STATES, res.detail()
    names = {p.name for p in mirror.iterdir()}
    own = names - EARLIER
    assert sorted(n.split("-")[0] for n in own) == ["pseudolife_manifest", "pseudolife_memory"], res.detail()
    # One dump and one manifest stay by number, and every state archive.
    assert names - own == OLD_STATES, res.detail()


@pytest.mark.parametrize("name", ["mirror_later_dump", "mirror_extra_state"])
def test_the_rotation_never_takes_a_state_archive_before_its_dump(backup, name):
    """By age, the dump is the youngest of its set. By number, a state archive
    left by a run that failed counts as one, so the newest set's would go."""
    res, _, mirror = backup(name)
    _assert_whole_sets(mirror, res)
    kept = {p.name for p in mirror.iterdir()}
    assert _set(AGED_STAMP if name == "mirror_later_dump" else LATER_STAMP) <= kept, res.detail()


def test_a_held_dump_reaches_the_mirror_with_its_manifest(backup):
    res, _, mirror = backup("mirror_held")
    _assert_whole_sets(mirror, res)
    own = {p.name for p in mirror.iterdir()} - EARLIER
    manifest = next(mirror / n for n in own if n.endswith(".json"))
    assert len(own) == 3 and '"held"' in manifest.read_text(encoding="utf-8"), res.detail()
    assert EARLIER <= {p.name for p in mirror.iterdir()}, res.detail()


# ----------------------------------------------------------------------
# Execution: the row-count gate
# ----------------------------------------------------------------------

@pytest.fixture(params=["ps1", "sh"])
def gate(request):
    """Look up one gate scenario's run for the script variant under test.
    Call as ``gate("gate_wipe_entries")``; returns
    (result, out_dir, mirror_dir, new_manifest) where ``new_manifest`` is
    the parsed manifest this run wrote (None when it wrote none)."""
    batch = request.getfixturevalue(f"{request.param}_batch")

    def get(name: str):
        res = batch[name]
        out_dir = res.dir / "out"
        return res, out_dir, res.dir / "mirror", _new_manifest(out_dir)

    return get


def _new_manifest(out_dir: Path) -> dict | None:
    """The manifest written by THIS run — every staged one carries a stamp
    from STAGED_STAMPS."""
    fresh = [p for p in out_dir.glob("pseudolife_manifest-*.json")
             if p.name[len("pseudolife_manifest-"):-len(".json")]
             not in STAGED_STAMPS]
    assert len(fresh) <= 1, fresh
    if not fresh:
        return None
    return json.loads(fresh[0].read_text(encoding="utf-8-sig"))


def _dumps(directory: Path) -> list[str]:
    return sorted(p.name for p in directory.glob("pseudolife_memory-*.sql.gz"))


def test_a_manifest_records_the_dump_row_counts(gate):
    """Every promoted dump gets a manifest of its per-table row counts, read
    from the dump's own COPY blocks: what a restore would really yield."""
    res, out_dir, _, manifest = gate("gate_first_run")
    assert res.returncode == 0, res.detail()
    assert manifest is not None, "no manifest beside the new dump" + res.detail()
    new_dumps = [n for n in _dumps(out_dir) if n != AGED_DUMP]
    assert manifest["dump"] == new_dumps[0], manifest
    assert manifest["tables"] == BASE, manifest
    # UTC, second precision, 'Z' suffix: the daemon parses this for /health.
    assert re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ",
                        manifest["created_at"]), manifest
    # A truly empty history (no manifest, no earlier dump) is the one case
    # that rotates without a baseline.
    assert manifest["rotation"] == "ok", manifest
    assert manifest["baseline"] is None, manifest


def test_the_first_run_after_an_upgrade_uses_the_newest_legacy_dump(gate):
    """Dumps written before manifests existed are history. Without them as
    a baseline, the first gated run would call an already-wiped bank "ok",
    and every later run would compare against that."""
    res, out_dir, _, manifest = gate("gate_legacy_bootstrap")
    assert res.returncode == 0, res.detail()
    assert manifest["rotation"] == "ok", manifest
    assert manifest["baseline"] == AGED_DUMP, manifest
    assert AGED_DUMP not in _dumps(out_dir), res.detail()   # healthy: rotates


def test_a_wipe_before_the_first_gated_run_still_holds(gate):
    res, out_dir, _, manifest = gate("gate_legacy_wipe")
    out = res.stdout + res.stderr
    assert res.returncode == 0, res.detail()
    assert manifest["rotation"] == "held", manifest
    assert manifest["baseline"] == AGED_DUMP, manifest
    assert "public.entries 100 -> 3" in manifest["note"], manifest
    assert AGED_DUMP in _dumps(out_dir), res.detail()
    assert AGED_DUMP in out and ("-BackupFile" in out or "--backup-file" in out), out


@pytest.mark.parametrize("name", ["gate_unreadable_legacy", "gate_truncated_legacy"])
def test_unreadable_legacy_dumps_fail_closed(gate, name):
    """Garbage, or a dump that holds every table's rows but never reached
    the end marker: neither is a trustworthy baseline."""
    res, out_dir, _, manifest = gate(name)
    assert res.returncode == 0, res.detail()
    assert manifest["rotation"] == "held", manifest
    assert "no usable baseline" in manifest["note"], manifest
    assert AGED_DUMP in _dumps(out_dir), res.detail()


def test_a_tagged_artifact_is_never_a_legacy_baseline(gate):
    """A migration cutover dump sorts above every date stamp; it is not a
    routine backup and must not be read as the last good one."""
    res, _, _, manifest = gate("gate_tagged_legacy_ignored")
    assert res.returncode == 0, res.detail()
    assert manifest["baseline"] == AGED_DUMP, manifest
    assert manifest["rotation"] == "ok", manifest


def test_small_drops_and_housekeeping_shrinkage_pass(gate):
    """A drop under the threshold, and ANY drop in an ungated table
    (dream_run_slots fell 50 -> 5 here), must not hold rotation."""
    res, out_dir, _, manifest = gate("gate_small_drop")
    assert res.returncode == 0, res.detail()
    assert manifest["rotation"] == "ok", manifest
    assert manifest["baseline"] == _manifest_name(BASELINE_STAMP), manifest
    assert AGED_DUMP not in _dumps(out_dir), res.detail()


@pytest.mark.parametrize("name", WIPE_SCENARIOS)
def test_a_wipe_holds_rotation_and_deletes_nothing(gate, name):
    """THE guard. A dump whose entries, facts or lessons collapsed (or whose
    table is gone) is kept, but nothing older is deleted, the run still
    exits 0 (restore.ps1 takes its safety backup through this script), and
    the hold is said out loud."""
    res, out_dir, _, manifest = gate(name)
    out = res.stdout + res.stderr
    assert res.returncode == 0, res.detail()
    assert AGED_DUMP in _dumps(out_dir), (
        "rotation deleted an older backup after the row counts collapsed"
        + res.detail())
    assert len(_dumps(out_dir)) == 2, res.detail()   # aged + the kept new dump
    assert manifest is not None and manifest["rotation"] == "held", manifest
    assert manifest["baseline"] == _manifest_name(BASELINE_STAMP), manifest
    assert "HELD" in out, out
    assert "-AcceptRowDrop" in out or "--accept-row-drop" in out, out
    dropped = {"gate_wipe_entries": "public.entries",
               "gate_wipe_facts": "public.facts",
               "gate_lessons_table_gone": "public.lessons"}[name]
    assert dropped in out and dropped in manifest["note"], (out, manifest)
    # restore.* picks the NEWEST dump by default — after a wipe, the wiped
    # one. The hold must name the last good dump and how to restore it.
    good = f"pseudolife_memory-{BASELINE_STAMP}.sql.gz"
    assert good in out and good in manifest["note"], (out, manifest)
    assert "-BackupFile" in out or "--backup-file" in out, out


@pytest.mark.parametrize(("name", "options"), [
    ("gate_wipe_entries", {}),
    ("gate_wipe_another_bank", {"container": "pgc", "db": "mydb", "user": "alice"}),
])
def test_the_way_back_is_first_a_rehearsal_for_the_same_bank(gate, name, options):
    """The earlier backups in the folder may be of another bank than the one
    just backed up, so the printed command must not replace anything: it is a
    rehearsal, with the options that reach this bank (#2750)."""
    res, out_dir, _, _ = gate(name)
    lines = (res.stdout + res.stderr).rstrip().splitlines()
    told = next(i for i, line in enumerate(lines) if "To go back to the last good backup" in line)
    assert "changes nothing in the bank" in lines[told], res.detail()
    words = shlex.split(lines[told + 1])  # PowerShell quotes these words in the same way
    dump = out_dir / f"pseudolife_memory-{BASELINE_STAMP}.sql.gz"
    script, given = Path(words[1]), dict(zip(words[2::2], words[3::2]))
    assert script.is_file() and script.stem == "restore", words
    if script.suffix == ".ps1":
        expected = {f"-{option.capitalize()}": value for option, value in options.items()}
        assert words[0] == "&" and Path(given.pop("-BackupFile")) == dump, words
    else:
        expected = {f"--{option}": value for option, value in options.items()}
        assert words[0] == "bash" and Path(given.pop("--backup-file")) == dump, words
    assert given == expected and len(words) == 4 + 2 * len(options), words


def test_a_wipe_does_not_prune_the_mirror(gate):
    """MirrorKeep=1 would leave only the wiped dump on the mirror. Held, the
    mirror keeps every older copy — and still receives the new dump."""
    res, _, mirror, manifest = gate("gate_wipe_entries")
    assert res.returncode == 0, res.detail()
    names = _mirror_names(mirror)
    assert set(OLD_MIRROR_FILES) <= set(names), names
    assert len(names) == len(OLD_MIRROR_FILES) + 1, names
    stamp = manifest["dump"].removeprefix("pseudolife_memory-").removesuffix(".sql.gz")
    assert (mirror / _manifest_name(stamp)).exists(), (
        "the manifest must travel with its dump" + res.detail())


def test_a_held_run_is_never_the_baseline(gate):
    """Sticky: the second backup of a wiped bank must compare against the
    last good manifest, not against the wipe — otherwise it passes and
    rotation resumes one run later."""
    res, out_dir, _, manifest = gate("gate_sticky")
    assert res.returncode == 0, res.detail()
    assert manifest["rotation"] == "held", manifest
    assert manifest["baseline"] == _manifest_name(BASELINE_STAMP), manifest
    assert AGED_DUMP in _dumps(out_dir), res.detail()


def test_accept_row_drop_releases_the_hold(gate):
    res, out_dir, _, manifest = gate("gate_accept")
    assert res.returncode == 0, res.detail()
    assert manifest["rotation"] == "accepted", manifest
    assert AGED_DUMP not in _dumps(out_dir), res.detail()


def test_an_accepted_drop_becomes_the_new_baseline(gate):
    res, out_dir, _, manifest = gate("gate_after_accept")
    assert res.returncode == 0, res.detail()
    assert manifest["rotation"] == "ok", manifest
    assert manifest["baseline"] == _manifest_name(LATER_STAMP), manifest
    assert AGED_DUMP not in _dumps(out_dir), res.detail()


def test_the_mirror_manifest_is_a_baseline(gate):
    """A deploy from a fresh worktree has an empty out-dir, but shares the
    mirror: the mirror's manifests must still gate its pruning."""
    res, _, mirror, manifest = gate("gate_mirror_baseline")
    assert res.returncode == 0, res.detail()
    assert manifest["rotation"] == "held", manifest
    assert manifest["baseline"] == _manifest_name(BASELINE_STAMP), manifest
    assert set(OLD_MIRROR_FILES) <= set(_mirror_names(mirror)), res.detail()


def test_a_mirror_manifest_without_its_dump_is_no_baseline(gate):
    """Left by a run that failed on the mirror. Measured against it, a drop
    looks smaller than against the newest dump that is really there."""
    res, _, mirror, manifest = gate("gate_mirror_orphan")
    assert manifest["baseline"] == _manifest_name(BASELINE_STAMP), manifest
    assert manifest["rotation"] == "held", manifest
    assert set(OLD_MIRROR_FILES) <= set(_mirror_names(mirror)), res.detail()


def test_a_dump_is_never_its_own_baseline(gate):
    """Also when the mirror is the backup folder under another path."""
    res, out_dir, _, manifest = gate("gate_same_folder")
    assert manifest["rotation"] == "held" and manifest["baseline"] == AGED_DUMP, manifest
    assert (out_dir / AGED_DUMP).exists(), res.detail()


def test_a_mirror_manifest_without_its_dump_is_still_history(gate):
    """Its dump may be on the way. With nothing else to compare against, the
    gate holds, as for every history it cannot use."""
    res, _, _, manifest = gate("gate_only_an_orphan")
    assert manifest["rotation"] == "held" and manifest["baseline"] is None, manifest


def test_an_unusable_manifest_is_skipped_not_trusted(gate):
    """A 0-byte newest manifest must not become the baseline: it has no
    counts, so nothing would register as a drop."""
    res, out_dir, _, manifest = gate("gate_skips_unusable_manifest")
    assert res.returncode == 0, res.detail()
    assert manifest["rotation"] == "held", manifest
    assert manifest["baseline"] == _manifest_name(BASELINE_STAMP), manifest
    assert AGED_DUMP in _dumps(out_dir), res.detail()


def test_manifests_without_a_usable_baseline_fail_closed(gate):
    """History exists but none of it is usable: hold, even though this
    dump is healthy. Rotating would make this run the next baseline, and a
    wipe in it would then pass as normal."""
    res, out_dir, _, manifest = gate("gate_no_usable_baseline")
    out = res.stdout + res.stderr
    assert res.returncode == 0, res.detail()
    assert manifest["rotation"] == "held", manifest
    assert manifest["baseline"] is None, manifest
    assert "no usable baseline" in manifest["note"], manifest
    assert "HELD" in out, out
    assert AGED_DUMP in _dumps(out_dir), res.detail()


def test_an_unlistable_mirror_fails_closed_without_failing_the_backup(gate):
    """A mirror that exists but cannot be listed may hold the only history
    (a fresh worktree's out-dir is empty). The run must neither abort after
    promoting the dump (it used to, under -ErrorAction Stop) nor treat the
    missing history as a first run."""
    res, out_dir, mirror, manifest = gate("gate_unlistable_mirror")
    out = res.stdout + res.stderr
    assert res.returncode == 0, res.detail()
    assert manifest is not None, "the run aborted before its manifest" + res.detail()
    assert manifest["rotation"] == "held", manifest
    assert "could not list" in manifest["note"], manifest
    assert AGED_DUMP in _dumps(out_dir), res.detail()


def test_the_threshold_is_configurable(gate):
    res, _, _, manifest = gate("gate_custom_threshold")
    assert res.returncode == 0, res.detail()
    assert manifest["rotation"] == "held", manifest


@pytest.mark.parametrize("name", ["gate_first_run", "gate_wipe_entries"])
def test_the_backup_record_reaches_the_daemon(gate, name):
    """/health reads its last_backup from this copy inside the daemon."""
    res, _, _, manifest = gate(name)
    pushed = res.dir / "daemon_data" / "last-backup.json"
    assert pushed.exists(), "no backup record pushed to the daemon" + res.detail()
    assert json.loads(pushed.read_text(encoding="utf-8-sig")) == manifest


def test_an_unreachable_daemon_does_not_fail_the_backup(gate):
    res, out_dir, _, manifest = gate("gate_daemon_down")
    assert res.returncode == 0, res.detail()
    assert manifest is not None, res.detail()
    assert "last-backup" in (res.stdout + res.stderr), res.detail()


def test_a_rejected_dump_writes_no_manifest_and_no_record(run_backup):
    """A manifest is a baseline candidate and the pushed record feeds
    /health: neither may exist for a dump that was never promoted."""
    for name in ("failing_dump", "truncated", "quoted_marker"):
        res, out_dir = run_backup(name)
        assert res.returncode != 0, res.detail()
        assert list(out_dir.glob("pseudolife_manifest-*")) == [], name
        assert not (res.dir / "daemon_data").exists(), name
