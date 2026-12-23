### Fixed (2026-12-24 — asking the daemon for help no longer starts a daemon)
- `pseudolife-daemon --help` prints what the daemon's commands do. Until now
  the daemon ignored every argument it did not know, so `--help`, a mistyped
  command, or a client command such as `pseudolife-daemon board-audit --help`
  started a daemon on the configured bank. An unknown argument is now refused
  with exit code 2, and the message lists the commands and names the client
  (`pseudolife-mcp`) for the rest. Starting the daemon with no argument, or
  with `serve`, works as before.
- `pseudolife-mcp shim --help` and `channel --help` print the client's
  overview instead of a usage error.
- **Asking for help no longer removes a service.** `pseudolife-mcp
  extractor-shim uninstall-autostart claude --dry-run -h` took the `-h` for
  the value of the word before it and removed the registered extractor
  service, because only `--help` counted as a request for help. Now either
  flag, wherever it stands, prints the help and changes nothing. This holds
  for `install-autostart` and `uninstall-autostart`, and for the Claude and
  the Codex service.
