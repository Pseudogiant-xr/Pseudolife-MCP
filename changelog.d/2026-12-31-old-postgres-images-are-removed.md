### Fixed (2026-12-31 — updates no longer leave one PostgreSQL image per release behind)

- Every update to a newer release left PostgreSQL's previous image on the
  disk for good. `pseudolife-mcp update` now keeps the last two, or as many
  as `--keep-rollbacks` says, as it does for the daemon, and removes older
  ones that no container uses. Rollback tags made by 0.35.0 and earlier do
  not name their project and stay; the disk-retention guide shows how to
  list and remove them (#2228).
- An update that pulls PostgreSQL's image and then has to leave PostgreSQL
  on the old one removes the unused image again.
