# Run the Rust daemon beside Python (retired)

Shadow mode is retired. `pseudolife-mcp update --shadow` used to start a
read-only Rust companion (`pseudolife-rust-shadow`) beside a Python writer,
and `--engine python --shadow` removed it. The Python daemon is retired and
no host runs it any more, so there is nothing to run beside: every form of
`--shadow` (and `-Shadow` / `--shadow` through `ops/update.ps1` and
`ops/update.sh`) is now refused with nothing changed. Run
`pseudolife-mcp update` without it.

Nothing on a host needs shadow mode's files any more. The release bundle still
ships `ops/docker-compose.rust-shadow.yml` only because clients released
before the retirement refuse a Compose bundle without it.

## Clean up a companion an earlier version left

Shadow mode ran only in checkout mode, beside a Python daemon. A host that
started a companion and later moved its writer to Rust without removing the
companion first may still carry these pieces. Each step is safe to skip when
its check finds nothing.

1. **The companion container.** It is a read-only daemon holding no data.

   ```sh
   docker ps -a --filter label=com.docker.compose.service=pseudolife-rust-shadow
   docker rm -f $(docker ps -aq --filter label=com.docker.compose.service=pseudolife-rust-shadow)
   ```

   The command line is the same in PowerShell.

2. **Its login role in the bank.** The companion read the bank as the
   SELECT-only role `pseudolife_shadow`, whose password is the
   `PSEUDOLIFE_SHADOW_DB_PASSWORD` line in the checkout's `ops/.env`. Switch
   its login off; this keeps the role and its grants, so it changes nothing
   else:

   ```sh
   docker exec pseudolife-mcp-postgres psql -U pseudolife -d pseudolife_memory -c "ALTER ROLE pseudolife_shadow NOLOGIN"
   ```

   These are the bundled PostgreSQL's names (`ops/docker-compose.yml`).
   `role "pseudolife_shadow" does not exist` means there is nothing to do. Then delete the `PSEUDOLIFE_SHADOW_DB_PASSWORD`
   line, and any `PSEUDOLIFE_SHADOW_PORT` line, from `ops/.env`.

3. **Its model cache volume** (`pseudolife-mcp_pseudolife_shadow_models`).
   The Rust mirror rehearsal
   (`ops/docker-compose.rust-mirror.yml`) mounts this volume by default, so
   first list what uses it, and remove it only when nothing does:

   ```sh
   docker ps -a --filter volume=pseudolife-mcp_pseudolife_shadow_models
   docker volume rm pseudolife-mcp_pseudolife_shadow_models
   ```

   Docker refuses to remove a volume any container still mounts.

Leave the `pseudolife-daemon-rust:checkout` image alone: the companion shared
it with the Rust daemon that checkout mode builds. Never use
`docker compose down -v`, which deletes the bank's volumes.

`pseudolife-mcp doctor` does not look for a companion: it checks the daemon
at the configured address, and the companion listened on its own loopback
port (8766 by default).
