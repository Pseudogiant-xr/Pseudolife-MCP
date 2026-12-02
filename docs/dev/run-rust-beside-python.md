# Run the Rust daemon beside Python (retired)

Shadow mode is retired. `pseudolife-mcp update --shadow` used to start a
read-only Rust companion (`pseudolife-rust-shadow`) beside a Python writer,
and `--engine python --shadow` removed it. The Python daemon is retired and
no host runs it any more, so there is nothing to run beside and nothing
replaces the mode: every form of `--shadow` is refused with nothing changed.
To update the daemon itself, run `pseudolife-mcp update` with neither
`--shadow` nor `--engine`; dropping only `--shadow` from an old start command
would deploy the writer instead.

The release bundle still ships `ops/docker-compose.rust-shadow.yml` only
because clients released before the retirement refuse a Compose bundle
without it; nothing uses it.

## Clean up what a companion left behind

Shadow mode ran only in checkout mode. Its removal stopped the companion but
kept its bank login, its password and its model cache for reuse, so any host
that ever ran a companion may carry these pieces, and the container itself is
still there if the writer moved to Rust before the companion was removed.
Each step is safe to skip when its check finds nothing. The commands are the
same in PowerShell and POSIX shells, and assume the default Compose project,
`pseudolife-mcp`.

1. **The companion container.** It is a read-only daemon holding no data.
   List it, then remove the ID the list printed:

   ```sh
   docker ps -a --filter label=com.docker.compose.project=pseudolife-mcp --filter label=com.docker.compose.service=pseudolife-rust-shadow
   docker rm -f <container ID>
   ```

2. **Its login role in the bank.** The companion read the bank as the
   SELECT-only role `pseudolife_shadow`, whose password is the
   `PSEUDOLIFE_SHADOW_DB_PASSWORD` line in the checkout's `ops/.env`. Switch
   its login off; this keeps the role and its grants, so nothing else
   changes:

   ```sh
   docker exec pseudolife-mcp-postgres psql -U pseudolife -d pseudolife_memory -c "ALTER ROLE pseudolife_shadow NOLOGIN"
   ```

   These are the bundled PostgreSQL's names (`ops/docker-compose.yml`).
   `role "pseudolife_shadow" does not exist` means there is nothing to do.
   Then delete the `PSEUDOLIFE_SHADOW_DB_PASSWORD` line, and any
   `PSEUDOLIFE_SHADOW_PORT` line, from `ops/.env`.

3. **Its model cache volume** (`pseudolife-mcp_pseudolife_shadow_models`;
   `docker volume ls --filter name=pseudolife_shadow_models` lists it under
   any project name). **Keep it if you run the Rust mirror rehearsal**
   (`rust/daemon/harness/mirror/`): it is that mirror's default model cache,
   the mirror cannot download models, and nothing provisions the volume any
   more. Its containers are often removed between runs, so an empty list
   below does not prove the mirror is done with it. Otherwise list what still
   mounts it, and remove it only when nothing does:

   ```sh
   docker ps -a --filter volume=pseudolife-mcp_pseudolife_shadow_models
   docker volume rm pseudolife-mcp_pseudolife_shadow_models
   ```

   Docker refuses to remove a volume any container still mounts.

Leave the `pseudolife-daemon-rust:checkout` image alone: the companion shared
it with the Rust daemon that checkout mode builds. Do not use
`docker compose down -v`.

`pseudolife-mcp doctor` does not look for a companion: it checks the daemon
at the configured address, and the companion listened on its own loopback
port (8766 by default).
