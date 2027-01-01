### Changed (2026-12-31 — `move` and `backup` name the cause that Docker gives)

- When their first question to Docker fails, `pseudolife-mcp move` (also in its
  `--json` report) and `pseudolife-mcp backup` name the cause that Docker gives,
  such as "permission denied", without the address. When no known cause
  is found, `move` and a `backup` without a named container or database say that
  `docker version` shows the rest.
