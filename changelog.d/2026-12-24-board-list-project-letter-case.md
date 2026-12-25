### Fixed (2026-12-24 — the board list shows peers who write the project's name differently) [#1724]

- `memory_agents(action="list", project=...)` showed only the peers that wrote
  the project's name in exactly the same letter case, and did not count the
  others as left out. A session that held a shared machine could stay
  invisible that way. The name is now compared without regard to letter
  case, and each peer's project is shown as that peer wrote it. Peers of a
  really different project stay out, as before.
