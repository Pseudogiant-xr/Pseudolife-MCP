# Runbook — Docker-tier PostgreSQL 16 → 18 migration

Applies to Docker-tier installs created before 2026-08-14 (image
`pseudolife-pg:16`). New installs already run PostgreSQL 18 and need nothing
from this page.

## Why this is a manual step

A PostgreSQL *major* upgrade cannot reuse the old data volume — the
on-disk format changed, so the cutover is a dump/restore, not a container
swap. Two additional traps make an ad-hoc migration risky:

- The PG 18 image moved its data layout: `PGDATA` is now
  `/var/lib/postgresql/18/docker` and the image declares
  `VOLUME /var/lib/postgresql`. Mounting the old
  `/var/lib/postgresql/data` path brings a container up *looking* healthy
  while the real cluster lands on an anonymous volume, silently orphaned on
  the next recreate.
- A restore that fails halfway must not leave the daemon writing into a
  partial bank.

`ops/migrate-pg18.ps1` (pwsh 7+, runs on Windows / macOS / Linux) performs
the full cutover and compares the row counts. Do not hand-roll it. Its last
step, starting the daemon, fails today: see
[The daemon does not start](#the-daemon-does-not-start).

## What the script does

1. **Preflight** — the compose tree must already say `pseudolife-pg:18`
   (run from the merged tree), the live server must be 16, and the new
   volume must not exist yet.
2. **Backup** — `ops/backup.ps1` as always: full dump + state archive.
3. **Quiesce** — stops the daemon, takes the final cutover dump, records
   exact table counts (entries, facts, world_facts, lessons, entities,
   edges, episodes, outcome_signals).
4. **Swap** — stops PG 16 (its volume is frozen and **retained** as the
   rollback), creates the new volume (default
   `pseudolife-mcp-bank-pg18`), points `ops/.env`'s
   `PSEUDOLIFE_BANK_VOLUME` at it, builds and starts `pseudolife-pg:18`.
5. **Restore** — replays the cutover dump under `ON_ERROR_STOP`.
6. **Verify** — table counts must match the quiesced counts **exactly**;
   `schema_version` and the pgvector version are printed. Then the script tries
   to start the daemon and waits for its `/health`.

## Run it

```powershell
# from the repo root, after pulling the PG18 tree (2026-08-14 or later)
pwsh ops/migrate-pg18.ps1
# custom volume name:
pwsh ops/migrate-pg18.ps1 -NewVolume my-bank-pg18
```

Confirm afterwards:

```bash
curl -s http://127.0.0.1:8765/health   # status ok, db ok
docker exec pseudolife-mcp-postgres psql -U pseudolife -d pseudolife_memory -t -c "SHOW server_version"
```

## The daemon does not start

The script ends with `ABORT: daemon did not report healthy — check its logs; the
bank itself verified clean.` It asks Compose for the daemon image that
`ops/docker-compose.yml` names, and nobody publishes that image any more. The
bank is then on PostgreSQL 18, with its row counts compared. The daemon you had
is only stopped; start it again:

```bash
docker start pseudolife-mcp-daemon
```

Check `/health` as above, then update to the current release with
`pseudolife-mcp update`
([Updating](../guide/configuration.md#updating-pseudolife-mcp-update); a host that
is still on the Python daemon follows
[An older install](../guide/older-installs.md#a-docker-host-on-the-retired-python-daemon)). An install from 0.15.0 or earlier has no such command, and no
way for it is tested yet
([#2667](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/2667)).

## Rollback

At any point after the swap step:

1. Stop the stack.
2. Restore the previous `PSEUDOLIFE_BANK_VOLUME` in `ops/.env`.
3. Check out the pre-PG18 compose/Dockerfile.
4. Run `docker compose -f ops/docker-compose.yml up -d`.
5. Run `pseudolife-mcp installer keep-volumes on`. It moves the protection from
   `docker volume prune -a` back to the PG 16 volume; until then only the PG 18
   one has it.

The PG 16 volume is never modified or deleted by the migration.

## Known launch gotchas

Three bugs were found and fixed after this runbook was written (two during
the live cutover on 2026-08-14, `00cea780`; a third on 2026-08-25,
`a58c3c42`, where the cutover dump was guarded by gzip's exit status rather
than pg_dump's — the same `pipefail` defect as `ops/backup.ps1`'s). Run the
script only from a tree at or past `a58c3c42`.
