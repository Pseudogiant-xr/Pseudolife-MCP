### Fixed (2026-12-02 — a multi-band bank on a Docker install can be flattened) [#2099]
- A bank still on a multi-band preset could not be flattened on a Docker
  install: the daemon refuses to start on it and names `pseudolife-mcp
  migrate-flat`, which needs `pseudolife-daemon` and `pg_dump` on the host,
  and a Docker install has neither there. `pseudolife-mcp migrate-flat
  --docker --apply --external-recovery-verified` now runs the same migration
  from the Docker host, once, in a throwaway container from the daemon image
  matching the client, with the stopped daemon container's volumes, network
  and database URL, as the daemon's own account. It refuses while that
  container is running or restarting (naming `docker stop`) or an earlier
  run's migration container still exists, tells a missing container from a
  Docker it cannot reach, keeps the database URL off every command line, and
  prints the `docker cp` that copies the backup pair out of the state volume
  and the `docker start` that brings the daemon back; a run that stops after
  the backup names that copy and the `--docker` command to run again.
  `--container NAME` and `--image IMAGE` choose another container or image.
- `migrate-flat` (either route) now refuses before the backup when it could
  not replace `config.yaml` afterwards, such as a state directory an older
  root-run daemon left root-owned, instead of migrating the bank and then
  stopping with the config unchanged. Only a run that would change the bank
  checks, so an already-flat bank is still reported unchanged and an
  interrupted migration still says its bank is migrated. The refusal names
  the real cause (an account without write permission, or the file
  system's own error), and on Docker a permission refusal names the repair
  (starting the daemon container once hands that state back, or the
  `chown` for a data directory outside the image's state directories).
- The daemon's multi-band refusal (and `check-config`'s, which `update`
  relays) now names that route on a Docker install, after
  `pseudolife-mcp update --clients-only` for a client that predates it; the
  native route stays as it was.
- The Rust daemon image now carries `pg_dump` at the bank server's
  PostgreSQL major (18), from the PostgreSQL project's apt repository, which
  apt trusts only for the signing key with the pinned fingerprint; only the
  binary and that repository's `libpq5` are added (about 1.4 MB).
