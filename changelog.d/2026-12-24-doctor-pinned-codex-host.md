### Fixed (2026-12-24 — doctor names the step that repairs Codex's hooks on a host pinned to a release) [#2314]

- `pseudolife-mcp update` pins Codex's PseudoLife marketplace to a release.
  When Codex's copy of the hooks was then missing or different,
  `pseudolife-mcp doctor` still sent the user to Codex's plugin manager, which
  only fetches the same release again. Doctor now names the clients' update
  with the daemon's release. For a copy that is missing, or that differs
  although the marketplace is at the daemon's release already, it also names
  the reinstall with Codex closed. A copy that is that release while the daemon
  serves other hooks, as one built from a checkout does, is said to need no
  repair. A marketplace on the default branch, a branch you chose or a fork
  keeps the advice it had.
