### Fixed (2026-12-31 — Stop the watcher for the named owner) [#2619]
- Without `--state`, `conductor-watch --stop --owner ID` now checks the recorded owner on both the session's file and the file named by the owner's lock. With `--state`, a watcher running on the specified file still takes precedence. If none is running there, the client can still stop a watcher found through the owner's lock.
