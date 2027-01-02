### Fixed (2027-01-02 — `/memory-status` no longer calls a daemon down that runs on another computer) [#2750]

- On a computer that uses a bank elsewhere, `/memory-status` asked
  `127.0.0.1:8765` and reported that the daemon is down. It now goes by the
  memory tools and `pseudolife-mcp doctor`, asks `/health` at the address in
  `PSEUDOLIFE_MCP_DAEMON_URL`, and says "down" only for a daemon container
  that is stopped on the same computer.
- Where there is no recent backup, it suggests the daily backup of this
  release instead of a cron entry for a script of the checkout, and says which
  steps an older client does not have.
- The plugin changes with this, as it does with every release: Codex 0.164 and
  later ask once for the approval of Pseudolife's hooks again, unless
  `pseudolife-mcp update` carries it over.
