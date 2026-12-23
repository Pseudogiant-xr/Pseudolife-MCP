### Fixed (2026-12-24 — asking the daemon for help no longer starts a daemon)
- `pseudolife-daemon --help` prints what the daemon's commands do. Until now
  the daemon ignored every argument it did not know, so `--help`, a mistyped
  command, or a client command such as `pseudolife-daemon board-audit --help`
  started a daemon on the configured bank. An unknown argument is now refused
  with exit code 2, and the message lists the commands and names the client
  (`pseudolife-mcp`) for the rest. Starting the daemon with no argument, or
  with `serve`, works as before.
- `pseudolife-mcp shim --help` and `channel --help` print the client's
  overview instead of a usage error, and `extractor-shim install-autostart`
  and `uninstall-autostart` accept `-h` as well as `--help`.
