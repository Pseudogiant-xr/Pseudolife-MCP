### Fixed (2027-01-02 — `/memory-status` no longer calls a daemon down that runs on another computer) [#2750]

- On a computer that uses a bank elsewhere, `/memory-status` asked
  `127.0.0.1:8765` and reported that the daemon is down. It now goes by the
  memory tools and `pseudolife-mcp doctor`, and asks where the bank runs
  before it says "down" or names a command that starts the daemon.
- It asks `/health` at the address in `PSEUDOLIFE_MCP_DAEMON_URL`. Where that is
  not set, the report names the default address and says that the result
  counts only for a bank on this computer.
- Where there is no recent backup, it suggests what the client on the bank's
  computer has: the daily backup from 0.36.0 on, no longer a cron entry for a
  script of the checkout.
- The plugin changes with this, as it does with every release: Codex 0.164 and
  later ask once for the approval of Pseudolife's hooks again, unless
  `pseudolife-mcp update` carries it over.
