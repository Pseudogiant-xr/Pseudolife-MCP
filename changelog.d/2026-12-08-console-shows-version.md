### Added (2026-12-08 — the Console shows which Pseudolife it is talking to)

- **The Console's sidebar shows the daemon's version and build commit**
  under the health card, read from `/health`, so checking that an update
  took, or naming a version in a bug report, no longer needs a CLI command.
  Only a release build shows as a plain version (`v0.28.1, build
  fc78c490c`). A checkout build reads `checkout build <sha>, based on
  <version>`, because it carries the last release's number; another named
  build source reads `<source> build <sha>, reports <version>`, and a build
  that does not say how it was built reads `reports <version>`. The line is
  hidden while the daemon is unreachable, an older daemon that sends no
  version shows nothing, and the Console rechecks `/health` when its tab
  comes back into view or its window regains focus, so a Console left open
  across an update shows the new build.
