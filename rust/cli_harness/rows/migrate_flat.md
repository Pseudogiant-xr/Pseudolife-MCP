# Offline flat migration

The `migrate_flat` CLI harness row compares every table and sequence, config
bytes, migration hashes, stdout and the backup pair. Its named
`flat-migration-files` rule replaces the single generated UUID directory name
and verified backup timestamps, then uses the existing `backup-files` rule to
compare decompressed SQL and tar members. This does not normalize entry data,
capacity or migration-plan hashes.
`tests/test_migrate_flat.py` covers the new migration and startup fences;
these tests postdate the pinned Python oracle inventories.
The capture validates that absolute recovery paths name files in this arm's
`bank/backups` directory, then records that exact relative suffix under
`{HOME}/bank/backups`; no host path is saved in the golden metadata.
Record Linux goldens from a neutral test account: backup archives retain
owner and group metadata inside compressed payloads. Run the tracked-tree
identifier guard after recording; it inspects nested archives as well as text.

The Linux cli parity shard replays the committed Linux golden whenever it
runs, except on a batch pull request whose diff does not reach this row
(`rust/ci/parity_scope.py` `LINUX_ONLY_ROWS` and `rows_reached`: the row,
the backup rule it imports, its command's shim code, the whole binary, the
daemon crate, or anything that reaches every suite). A master push skips the
shard its batch passed and the nightly skips a push that passed, so a commit
whose batch did not reach the row has no replay of its own. It runs on the shard's
pg0 PostgreSQL with that bundle's `pg_dump`, so `flat-migration-files`
also replaces the dump header's server and `pg_dump` version strings and,
when every member of the state archive has one owner, that owner's ids and
names; the golden does not pin those host facts (`test_backup.py` checks
that archives the backup command writes, with the backup code this command
calls, belong to the account that ran it). The backup
file names keep the recording host's local time, which is UTC on the Linux
dev boxes and hosted runners. The Windows golden is not replayed in CI.
When the Python oracle was retired, the row stopped importing the frozen
package: `pg_dump` is the one on `PATH`, and the resume cases seed the two
flat configs the frozen `flat_config` produced for their originals
(`_FLAT_TARGETS`). The physical restore proof of the Python command
(`daemon/harness/test_flat_migration_restore.py`) left with the oracle.

This command does not retire any preset or change normal startup. Only an
explicitly migrated bank with unfinished config or a mismatched loaded flat
layout is fenced before hydration. Automatic install/update integration and retirement follow
in a separate change.
