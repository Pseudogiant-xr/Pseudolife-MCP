### Fixed (2026-12-24 — `ops/backup.ps1 -KeepDays` takes a fraction of a day)

- `ops/backup.ps1 -KeepDays` takes a fraction of a day, as
  `pseudolife-mcp backup --keep-days` does, and refuses an empty value.
  `-MirrorKeep` refuses an empty value or a fraction.
  A number of days further back than dates go keeps every backup.
- `ops/backup.sh --keep-days` refuses an empty value, or one that `find`
  cannot read, before it writes anything.
