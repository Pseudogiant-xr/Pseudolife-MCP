### Fixed (2026-12-24 — Operator commands on a client no longer ask you to migrate an old bank you do not use) [#2141]

- On a computer whose apps use a bank on another host, a folder left by a
  retired lite bank made `pseudolife-mcp lease conductor`, `lease break`,
  `maintainer`, `invite`, `board-audit` and `telemetry report` tell the user
  to move that old bank. They now name the address in use and say to run the
  command on that daemon's host. The move is named only for the case that the
  address is this computer's own and it has no daemon container. The two
  `lease` commands also use a daemon container that runs here, as they do
  without the folder. A computer whose apps use a loopback address gets the
  refusal it had, and so does a folder named by `PSEUDOLIFE_MCP_DATA_DIR`.
- When one of these commands runs in a container although the apps on this
  computer use another address, one line on stderr now says which bank it
  works on.
