### Fixed (2026-12-24 — Operator commands on a client no longer ask you to migrate an old bank you do not use) [#2141]

- On a computer whose apps use a bank on another host, a folder left by a
  retired lite bank made `pseudolife-mcp lease conductor`, `lease break`,
  `maintainer`, `invite`, `board-audit` and `telemetry report` tell the user
  to move that old bank. They now name the address in use and say to run the
  command on that daemon's host. The two `lease` commands also use a daemon
  container on this computer when one runs, as they do without the folder. A
  computer whose own bank is the lite one gets the refusal it had, and so does
  a folder named by `PSEUDOLIFE_MCP_DATA_DIR`.
- When `lease`, `maintainer` or `board-audit` runs in a container on this
  computer although its apps use another address, one line now says which bank
  the command works on.
