"""CLI-MIGRATE-FLAT: offline migration, including its physical backup pair.

The candidate directory must also contain the matching pseudolife-daemon.
Only UUID directory names, verified backup timestamps and physical archive
encoding are normalized; entry rows and migration plan hashes remain exact.
"""

import atexit
import base64
import json
import hashlib
import os
from pathlib import Path
import re
import shutil

from .. import normalize
from ..core import Case
from . import _bank, backup

DB = _bank.name("pl_cf_migrate_flat")
CREATED = False
MARKER = "flat_band_migration_v1"


@atexit.register
def cleanup():
    if CREATED:
        _bank.drop(DB)


def setup(config, rows=True):
    def prepare(arm):
        global CREATED
        _bank.create(DB)
        CREATED = True
        with _bank.connect(DB) as conn:
            if rows:
                conn.execute("INSERT INTO episodes (id,title,started_at) VALUES ('ep','session',42)")
                for index, band in enumerate(("working", "micro", "instant", "fast", "medium", "slow", "archival", "forever", "orphan")):
                    conn.execute("INSERT INTO entries (band,text,embedding,ts,episode_id,superseded_at) "
                                 "VALUES (%s,'same text',%s::vector,%s,'ep',%s)",
                                 (band, "[" + ",".join(["0.1"] * 1024) + "]", index, 42 if index == 0 else None))
            conn.commit()
        bank = arm.home / "bank"
        bank.mkdir()
        original = bank / "config.yaml"
        original.write_bytes(config if isinstance(config, bytes) else config.encode())
        os.utime(original, (backup.FIXED, backup.FIXED))
        arm.state["before"] = _bank.dump(DB)
    return prepare


def after(arm, obs):
    assert obs["exit"] == 0, "migration must succeed, not match a shared refusal"
    current = _bank.dump(DB)
    before = arm.state["before"]
    original_entries = [json.loads(row) for row in before["tables"]["entries"]]
    entries = [json.loads(row) for row in current["tables"]["entries"]]
    assert len(entries) == len(original_entries)
    assert all(entry["band"] == "flat" for entry in entries)
    assert [{k: v for k, v in row.items() if k != "band"} for row in entries] == [
        {k: v for k, v in row.items() if k != "band"} for row in original_entries]
    for table in before["tables"]:
        if table not in ("entries", "meta"):
            assert current["tables"][table] == before["tables"][table], table
    assert current["sequences"] == before["sequences"]
    old_meta = {row["key"]: row["value"] for text in before["tables"]["meta"] if (row := json.loads(text))}
    new_meta = {row["key"]: row["value"] for text in current["tables"]["meta"] if (row := json.loads(text))}
    for key, value in old_meta.items():
        if key not in (MARKER, "writer_lease_epoch"):
            assert new_meta[key] == value, key
    if MARKER not in old_meta and MARKER in new_meta:
        assert new_meta["writer_lease_epoch"] == old_meta.get("writer_lease_epoch", 0) + 1
    else:
        assert new_meta.get("writer_lease_epoch") == old_meta.get("writer_lease_epoch")
    for index, text in enumerate(current["tables"]["meta"]):
        row = json.loads(text)
        if row["key"] != MARKER:
            continue
        for field in ("dump", "state"):
            path = Path(row["value"]["backup"][field])
            if path.is_absolute():
                # Windows may report a long path for a home created through an 8.3 alias.
                relative = path.resolve().relative_to((arm.home / "bank" / "backups").resolve())
                assert path.is_file(), "committed recovery path must name its backup"
                row["value"]["backup"][field] = "{HOME}/bank/backups/" + relative.as_posix()
        current["tables"]["meta"][index] = json.dumps(row, sort_keys=True)
    obs["db"] = current


def refused(arm, obs):
    writer = arm.state.get("writer")
    if writer is not None:
        writer.close()
    assert obs["exit"] == 1
    assert _bank.dump(DB) == arm.state["before"]
    obs["db"] = arm.state["before"]


def held_writer(arm):
    setup("memory: {miras: {preset: continuum}}\n")(arm)
    writer = _bank.connect(DB, autocommit=True)
    writer.execute("SELECT pg_advisory_lock(hashtextextended('pseudolife-bank-writer',0))")
    arm.state["writer"] = writer


# The flat config the frozen ``migrate_flat_cli.flat_config(..., 9)`` wrote for
# each original these cases seed, dumped with ``yaml.safe_dump(...,
# sort_keys=False)``; computed once from the frozen package when the Python
# oracle was retired. The custom case uses the explicit 0.34 layout below.
_FLAT_TARGETS = {
    "": "memory:\n  miras:\n    preset: flat\n",
    "model: 1e5\nother: 0o17\n": "model: 1e5\nother: 0o17\nmemory:\n  miras:\n    preset: flat\n",
}


CUSTOM = "memory: {miras: {preset: custom, bands: [{name: hot, max_entries: 3000}, {name: deep, max_entries: 4000}]}}\n"
OLD_CUSTOM_TARGET = """memory:
  miras:
    preset: custom
    bands:
    - name: flat
      max_entries: 7000
      retention_policy: balanced
      update_interval: 1000000000
      promotion_access_count: 1000000000
      promotion_surprise: 1.1
"""


def pending(replaced, prefix="", *, custom=False):
    def prepare(arm):
        original = prefix + "memory: {miras: {preset: continuum}}\n"
        target = _FLAT_TARGETS[prefix]
        if custom:
            original, target = CUSTOM, OLD_CUSTOM_TARGET
        setup(target if replaced else original)(arm)
        marker = {"version": 1, "complete": False, "entries": 9, "capacity": 7000 if custom else 5250,
                  "original_sha256": hashlib.sha256(original.encode()).hexdigest(),
                  "target_sha256": hashlib.sha256(target.encode()).hexdigest(),
                  "backup": {"dump": "bank.sql.gz", "state": "state.tgz"}}
        with _bank.connect(DB) as conn:
            conn.execute("UPDATE entries SET band='flat'")
            conn.execute("INSERT INTO meta(key,value) VALUES (%s,%s::jsonb)", (MARKER, json.dumps(marker)))
            conn.execute("INSERT INTO meta(key,value) VALUES ('writer_lease_epoch','1'::jsonb)")
            conn.commit()
        arm.state["before"] = _bank.dump(DB)
    return prepare


def upgraded_pending(arm):
    # The retry replaced the config and then lost the marker commit.
    pending(True, custom=True)(arm)
    (arm.home / "bank" / "config.yaml").write_bytes(
        OLD_CUSTOM_TARGET.replace("max_entries: 7000", "max_entries: 10000").encode())


def check_limit(arm, obs):
    after(arm, obs)
    target = (arm.home / "bank" / "config.yaml").read_bytes()
    assert b"max_entries: 10000" in target
    assert b"entries=9; capacity=10000" in base64.b64decode(obs["stdout"])
    record = next(row["value"] for raw in obs["db"]["tables"]["meta"]
                  if (row := json.loads(raw))["key"] == MARKER)
    assert record["complete"] and record["capacity"] == 10000
    assert record["target_sha256"] == hashlib.sha256(target).hexdigest()


def check_small_flat(arm, obs):
    after(arm, obs)
    assert obs["db"] == arm.state["before"]
    assert b"unchanged; entries=0; capacity=3000" in base64.b64decode(obs["stdout"])


def override_config(arm):
    setup("memory: {miras: {preset: continuum}}\n")(arm)
    (arm.home / "bank" / "other.yaml").write_text("memory: {miras: {preset: continuum}}\n")


def finalization_lock_held(arm):
    pending(True)(arm)
    writer = _bank.connect(DB)
    writer.execute("LOCK TABLE entries IN ROW EXCLUSIVE MODE")
    arm.state["writer"] = writer


def entry_lock_held(arm):
    setup("memory: {miras: {preset: continuum}}\n")(arm)
    writer = _bank.connect(DB)
    writer.execute("LOCK TABLE entries IN ROW EXCLUSIVE MODE")
    arm.state["writer"] = writer


def lock_refused(arm, obs):
    refused(arm, obs)
    assert b"entry lock unavailable; stop all bank writers" in base64.b64decode(obs["stderr"])


def initial_lock_refused(arm, obs):
    lock_refused(arm, obs)
    assert not (arm.home / "bank" / "backups").exists()


def edited_pending(arm):
    pending(True)(arm)
    (arm.home / "bank" / "config.yaml").write_text("unrelated: edited\nmemory: {miras: {preset: flat}}\n")
    with _bank.connect(DB) as conn:
        conn.execute("INSERT INTO entries(band,text,embedding,ts) VALUES ('flat','written after migration',%s::vector,99)",
                     ("[" + ",".join(["0.1"] * 1024) + "]",))
        conn.commit()
    arm.state["before"] = _bank.dump(DB)


def rejected_finalization(arm):
    pending(True)(arm)
    with _bank.connect(DB) as conn:
        conn.execute("CREATE FUNCTION reject_migration_finish() RETURNS trigger LANGUAGE plpgsql AS $$ "
                     "BEGIN RAISE EXCEPTION 'fixture finalization refusal'; END $$")
        conn.execute("CREATE TRIGGER reject_migration_finish BEFORE UPDATE ON meta FOR EACH ROW "
                     "WHEN (OLD.key='flat_band_migration_v1') EXECUTE FUNCTION reject_migration_finish()")
        conn.commit()
    arm.state["before"] = _bank.dump(DB)


def invalid_migrated_bank(complete, *, nonflat=False):
    def prepare(arm):
        pending(True)(arm)
        with _bank.connect(DB) as conn:
            conn.execute("UPDATE meta SET value=jsonb_set(value,'{complete}',%s::jsonb) WHERE key=%s",
                         (json.dumps(complete), MARKER))
            if nonflat:
                conn.execute("UPDATE entries SET band='working' WHERE id=(SELECT min(id) FROM entries)")
            else:
                conn.execute("UPDATE meta SET value=jsonb_set(jsonb_set(value,'{capacity}','12000'::jsonb),'{target_sha256}','\"different\"'::jsonb) WHERE key=%s", (MARKER,))
            conn.commit()
        arm.state["before"] = _bank.dump(DB)
    return prepare


@normalize.rule("flat-migration-files")
def files(obs):
    pattern = re.compile(r"(?:^|/)bank/backups/migrate-flat-([0-9a-f]{32})(?:/|$)")
    identifiers = {match[1] for name in obs["files"] if (match := pattern.search(name))}
    if len(identifiers) > 1:
        raise ValueError("migration unexpectedly created more than one backup directory")
    identifier = next(iter(identifiers), None)
    if identifier:
        for field in ("files", "modes"):
            if field in obs:
                obs[field] = {name.replace(identifier, "<migration-id>"): value for name, value in obs[field].items()}
        for field in ("stdout", "stderr"):
            obs[field] = base64.b64encode(base64.b64decode(obs[field]).replace(identifier.encode(), b"<migration-id>")).decode()
    for row_index, text in enumerate(obs.get("db", {}).get("tables", {}).get("meta", [])):
        row = json.loads(text)
        if row["key"] != MARKER:
            continue
        for field in ("dump", "state"):
            path = row["value"]["backup"][field]
            if identifier:
                path = path.replace(identifier, "<migration-id>")
            row["value"]["backup"][field] = backup._stamp(path.encode(), obs["window"]).decode()
        obs["db"]["tables"]["meta"][row_index] = json.dumps(row, sort_keys=True)
    # CI replays the Linux golden on another host (#2115): the dump's server
    # and pg_dump versions and the one account owning the state archive's
    # members are that host's, not the command's.
    backup.backup_files(obs, host_neutral=True)


def cases():
    # The frozen finder (backup_cli._find_pg_dump) also looked in ~/.pg0's
    # installations first; this row now takes PATH alone (CI puts the pg0
    # bundle's bin directory there).
    found = shutil.which("pg_dump")
    if found is None:
        raise RuntimeError("migrate_flat parity needs PostgreSQL client tools: put pg_dump on PATH")
    pg_dump = Path(found)
    env = {"PSEUDOLIFE_MCP_DATABASE_URL": _bank.url(DB),
           "PATH": str(pg_dump.parent) + os.pathsep + os.environ.get("PATH", "")}
    argv = ["migrate-flat", "--apply", "--data-dir", "{HOME}/bank", "--external-recovery-verified"]
    return [
        Case("help", ["migrate-flat", "--help"]),
        Case("no-apply", ["migrate-flat", "--data-dir", "{HOME}/bank"]),
        Case("missing-data-dir", ["migrate-flat", "--apply"]),
        Case("recovery-unverified", argv[:-1], env=env,
             setup=setup("memory: {miras: {preset: continuum}}\n"), after=refused),
        Case("config-override-mismatch", argv,
             env={**env, "PSEUDOLIFE_MCP_CONFIG": "{HOME}/bank/other.yaml"},
             setup=override_config, after=refused),
        Case("config-override-matches", argv,
             env={**env, "PSEUDOLIFE_MCP_CONFIG": "{HOME}/bank/config.yaml"},
             setup=setup("memory: {miras: {preset: continuum}}\n"), after=after,
             rules=("flat-migration-files",), timeout=120, real_programs=("pg_dump",)),
        Case("writer-held", argv, env=env, setup=held_writer, after=refused),
        Case("entry-lock-held", argv, env=env, setup=entry_lock_held, after=initial_lock_refused),
        *[Case("refuse-" + name, argv, env=env, setup=setup(config), after=refused)
          for name, config in (
              ("utf8", b"invalid: \xff\n"),
              ("timestamp", "date: 2026-11-02\n"),
              ("binary", "blob: !!binary YQ==\n"),
              ("integer", "large: 9223372036854775808\n"),
              ("alias", "a: &x [1, 2]\nb: *x\n"),
              ("preset", "memory: {miras: {preset: typo}}\n"),
              ("policy", "memory: {miras: {preset: custom, bands: [{name: hot, retention_policy: typo}]}}\n"),
          )],
        *[Case("resume-" + state, argv, env=env, setup=pending(replaced), after=after)
          for state, replaced in (("before-replace", False), ("after-replace", True))],
        Case("resume-yaml11-strings", argv, env=env,
             setup=pending(False, "model: 1e5\nother: 0o17\n"), after=after),
        Case("resume-edited-flat-config", argv, env=env, setup=edited_pending, after=after),
        Case("resume-finalization-refused", argv, env=env, setup=rejected_finalization, after=refused),
        Case("resume-entry-lock-held", argv, env=env, setup=finalization_lock_held, after=lock_refused),
        *[Case(f"{state}-{problem}", argv, env=env,
               setup=invalid_migrated_bank(complete, nonflat=nonflat), after=refused)
          for state, complete in (("pending", False), ("complete", True))
          for problem, nonflat in (("nonflat-entries", True), ("small-flat-layout", False))],
        Case("collapse-value-keys", argv, env=env,
             setup=setup("=: plain\n!!value named: explicit\nmemory: {miras: {preset: continuum}}\n"),
             after=after, rules=("flat-migration-files",), timeout=120, real_programs=("pg_dump",)),
        Case("collapse-nonspecific-tags", argv, env=env,
             setup=setup("updates: {check_releases: ! 'on'}\nmemory: {miras: {preset: continuum}}\n"),
             after=after, rules=("flat-migration-files",), timeout=120, real_programs=("pg_dump",)),
        *[Case("collapse-" + preset, argv, env=env,
               setup=setup("unrelated: yes\nmemory:\n  miras:\n    preset: " + preset + "\n"),
               after=after, rules=("flat-migration-files",), timeout=120,
               real_programs=("pg_dump",), expect_output=True)
          for preset in ("continuum", "titans", "moneta", "yaad", "memora", "flat")],
        Case("custom-below-default", argv, env=env, setup=setup(CUSTOM), after=check_limit,
             rules=("flat-migration-files",), timeout=120, real_programs=("pg_dump",)),
        *[Case("resume-custom-" + state, argv, env=env, setup=pending(replaced, custom=True),
               after=check_limit)
          for state, replaced in (("before-replace", False), ("after-replace", True))],
        Case("resume-custom-after-upgrade", argv, env=env, setup=upgraded_pending, after=check_limit),
        Case("small-flat-noop", argv, env=env,
             setup=setup("memory: {miras: {preset: custom, bands: [{name: flat, max_entries: 3000}]}}\n",
                         rows=False), after=check_small_flat, timeout=60, real_programs=("pg_dump",)),
        Case("custom-capacity", argv, env=env,
             setup=setup("memory:\n  miras:\n    preset: custom\n    bands:\n    - {name: hot, max_entries: 7000, retention_policy: recency_heavy}\n    - {name: deep, max_entries: 9000, retention_policy: surprise_heavy}\n"),
             after=after, rules=("flat-migration-files",), timeout=120,
             real_programs=("pg_dump",), expect_output=True),
        Case("flat-noop", argv, env=env,
             setup=setup("memory: {miras: {preset: flat}}\n", rows=False),
             after=after, timeout=60, real_programs=("pg_dump",), expect_output=True),
    ]
