### Fixed (2026-12-31 — Stop the watcher for the named owner) [#2619]
- `conductor-watch --stop --owner ID` now checks the owner in the watcher record on the session's file and the file named by the owner's lock. An explicit `--state` still selects the watcher by file.
