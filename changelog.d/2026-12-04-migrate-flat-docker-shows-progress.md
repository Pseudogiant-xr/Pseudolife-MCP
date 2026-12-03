### Fixed (2026-12-04 — `migrate-flat` says when its backup starts, and `--docker` shows it live) [#2116]

- `pseudolife-mcp migrate-flat --apply` now prints one line on stderr just
  before it starts the backup: "backing up the bank (pg_dump) and its state
  before migrating; on a large bank this can take a long time...". Before,
  nothing was printed between the recovery warning and the final report, so
  a large bank's dump looked like a hang. The line is printed only when the
  backup really starts, never on a refusal or on a bank that needs no change.
- `pseudolife-mcp migrate-flat --docker` now shows what the migration and
  docker print (that line, an image pull) as it arrives, instead of holding
  it until the run ends. The migration's own refusal is still printed once,
  with the Docker notes after it, and the recovery warning still appears only
  once.
