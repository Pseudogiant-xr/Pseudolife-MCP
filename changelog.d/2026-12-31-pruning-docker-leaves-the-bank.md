### Added (2026-12-31 — Pruning Docker no longer deletes the bank)

- After `docker compose down`, `docker volume prune -a` deleted the memory
  bank, because no container used its volumes any more. The installer and
  `pseudolife-mcp update` now start a small container,
  `pseudolife-mcp-keep-volumes`, that keeps both volumes in use. The guide
  lists what still deletes the bank.
- `pseudolife-mcp installer keep-volumes off` removes the container, and
  updates leave it off; `on` starts it again. The volumes stay either way.
