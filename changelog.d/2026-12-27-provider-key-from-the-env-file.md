### Fixed (2026-12-27 — A provider key changed in the env file is the one the daemon gets)

- **`pseudolife-mcp update` and the installer take a model provider's API key
  from the stack's env file** when the file sets it, also if the shell they run
  in exports another one. Before, the shell's silently won, so a key changed in
  `ops/.env` did not arrive. An exported address (`PSEUDOLIFE_DREAM_BASE_URL`,
  `PSEUDOLIFE_DREAM_FALLBACK_BASE_URL`) stays together with the key exported
  beside it: if the file's key is used, that address is not, and `update` and
  the installer say so when the file names no address. The rollback commands
  that `update` prints do the same. A setting that is only in the shell keeps
  working. **What you may notice:** if your shell hid such a line until now, the
  next update or installer run that recreates the daemon's container gives it
  the file's settings.
- The Console and the guide now say that a daemon run by a stack manager is
  redeployed there, not only that its key is changed there.
