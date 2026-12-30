### Fixed (2026-12-31 — Restoring state keeps a copy even when the daemon is down) [#2514]
- When you restore a state archive, both checkout scripts save the stopped
  daemon's current state in `data/backups` and print its path. If they cannot
  save it, they stop before replacing the database or the state.
  Daily rotation leaves this copy alone. Remove it manually when you no
  longer need it.
