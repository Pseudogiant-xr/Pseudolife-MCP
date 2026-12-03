### Fixed (2026-12-04 — `migrate-flat --docker` shows docker's output as it comes) [#2116]

- `pseudolife-mcp migrate-flat --docker` now shows what docker prints during
  the run (an image pull, for example) as it arrives, instead of holding it
  until the migration ends. Before, a first run that had to pull the daemon
  image printed nothing for minutes and could look hung. The migration's own
  refusal is still printed once, with the Docker notes after it, and the
  recovery warning still appears only once. The opening line now says that
  the migration itself prints nothing more until it finishes, and that on a
  large bank its backup alone can take a long time.
