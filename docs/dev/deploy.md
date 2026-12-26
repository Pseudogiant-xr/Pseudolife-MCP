# Deploying to the maintainer's bank

Read this before a deploy. Releases follow the `release-procedure` skill.

- `pseudolife-mcp update` is the only way to deploy: it takes a backup, tags
  a rollback image, recreates the daemon with `--no-deps` (after the managed
  PostgreSQL container, when the release changed its definition), checks
  health and then moves the clients. Never `docker compose down -v`.
- **Release mode** targets `--tag` or the newest release (on a client-only
  host, the daemon's). It moves clients with a daemon update unless
  `--daemon-only`; `--clients-only` moves them alone, with `--tag <daemon
  version>` for an older daemon.
- **Checkout mode** (`ops/update.ps1`, `ops/update.sh`) deploys merged but
  unreleased master. A daemon built from a checkout reports the last
  release's version, so release mode's "nothing to do" proves nothing there.
- **A change under `plugin/` or to the shim needs the client step**, because
  a daemon deploy never touches clients. Checkout mode moves them only with
  `-All` / `--all` and refuses `--clients-only`; `pseudolife-mcp update
  --clients-only` installs the newest release's clients, so it does not carry
  an unreleased change. New sessions start on the new client; running ones
  keep theirs.
- **Verify live afterwards**, not only `/health`: exercise the changed path
  through the daemon (an MCP call, a psql check of new DDL).
