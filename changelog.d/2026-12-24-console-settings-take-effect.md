### Fixed (2026-12-24 — A dreamer model picked in the Console is used by the next dream, and the Console says which settings wait for a restart) [#2550]

- **The Dreamer card and the Extractor, Dream and Deep dream settings now take
  effect without a daemon restart.** Before, the Console called them live, but
  the daemon only read them at its next start: a click on another model
  reported success, and the page came back with the old one. The next dream,
  judge run or status read now uses the saved value. One that is already
  running finishes with the settings it started with.
- **Switching dreaming on or off and its check interval need no restart
  either.** Switched on, dreaming starts with the next check, at most one
  interval away. Switched off, a dream that is running finishes and none
  follows.
- **Every other setting is marked "restart required"**, because the daemon
  only reads it at its start (31 settings said "live" before; Retrieval,
  Reranker, Cortex and Recall among them). The Console says so before the
  save, afterwards shows the saved value beside the running one, and names how
  to restart this daemon.
- Setting such a value back to the one the daemon runs with no longer asks for
  a restart.
- The Settings page opens even when `config.yaml` was edited by hand to an
  infinite number; before, one such value under a setting that needs a restart
  made the whole page fail.
