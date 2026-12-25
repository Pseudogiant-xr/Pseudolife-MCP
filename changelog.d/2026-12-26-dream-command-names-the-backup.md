### Fixed (2026-12-26 — `/dream` says that a merge or a deletion cannot be undone)

- The `/dream` command told the agent that the graph snapshot undoes a merge or
  a junk deletion. Nothing reads a snapshot back; only a backup does it. The
  command now says so before anything is applied or accepted, has the agent ask
  the user about a backup first, and says where one is made.
- It also names the merges that the deep dream makes by itself, and a judge that
  keeps failing as a reason for attention.
- A command file belongs to the plugin copy that Codex approves as a whole, so
  Codex stops PseudoLife's hooks at the update until they are approved again.
  This release changes the hook scripts too: it is one approval for both. A
  release-mode `pseudolife-mcp update` gives it for users who said yes to Codex
  hook trust; everybody else approves the hooks in Codex under `/hooks`, or
  reruns the installer with `--codex-hook-trust yes` (`-CodexHookTrust yes`).
