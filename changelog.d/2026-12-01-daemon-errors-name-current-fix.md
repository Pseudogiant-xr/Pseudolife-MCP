### Fixed (2026-12-01 — daemon errors no longer send you to the retired Python engine)
- The daemon's refusals for an explicit bf16 embedding precision, a non-default
  reranker, a multi-band preset, CMS counters still in `weights.pt` and the
  unsupported PostgreSQL TLS and libpq settings no longer suggest keeping or
  using the Python engine, which is retired. Each names the fix that exists
  today: the setting to change or remove, `pseudolife-mcp migrate-flat` and
  what it needs for a multi-band bank, `pseudolife-mcp update --reinstall` on a
  release install for the counters import, or the certificate, key or
  revocation list to change. An unsupported libpq setting now names where it
  was set: the keyword in `PSEUDOLIFE_MCP_DATABASE_URL`, or the `PG*`
  variable to unset, with a reminder to keep encryption through `sslmode`.
  What the daemon accepts and refuses is unchanged.
