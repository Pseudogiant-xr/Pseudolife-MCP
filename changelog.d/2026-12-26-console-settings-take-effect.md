### Fixed (2026-12-26 — A dreamer model picked in the Console is used by the next dream, and the Console says which settings wait for a restart) [#2550]

- **The Dreamer card and the Extractor, Dream and Deep dream settings now take
  effect without a daemon restart.** Before, the Console called them live, but
  the daemon only read them at its next start: a click on another model
  reported success, and the page came back with the old one. The next dream,
  judge run or status read now uses the saved value. One that is already
  running finishes with the settings it started with.
- **The settings of a provider with a key take effect after a restart, and the
  Console says so before the save.** The daemon reads its keys only when it
  starts. While a key is set for the extractor or its fallback, the group's
  source, addresses, model names, mode, timeout and token budget are marked
  "restart required", and so are the judges' addresses and models while a key
  is set for a judge or the extractor. The Dreamer card's model and effort
  still count from the next dream; only clearing the model waits too while no
  other setting names one, so that dreams keep their extractor until the
  restart. If the new address has another key, or none, change the key first:
  the Console names the one step for this daemon, which recreates a container,
  because one that is only started again keeps the key it was created with.
- **Switching dreaming on or off and its check interval need no restart
  either.** Switched on, dreaming starts with the next check, at most one
  interval away. Switched off, the periodic check starts no further dream or
  judge, and one that is running finishes. As before, a session that closes
  and a dream you start yourself do not ask this setting.
- **The Extractor group says when the environment wins.** While its settings
  source is `env`, a `PSEUDOLIFE_DREAM_*` variable that is set, as the Docker
  installs set most of them, overrides the endpoint settings saved there. The
  Console now says so beside them, in the review and after the save. It also
  warns when a save would leave dreams without an extractor under the source
  `config`, because they then go through new memories without extracting facts:
  no endpoint URL or model filled in, or the last model name cleared.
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
