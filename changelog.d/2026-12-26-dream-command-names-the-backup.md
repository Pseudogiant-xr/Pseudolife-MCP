### Fixed (2026-12-26 — `/dream` says that a merge or a deletion cannot be undone)

- The `/dream` command told the agent that the graph snapshot undoes a merge or
  a junk deletion. Nothing reads a snapshot back; only a backup does it. The
  command now says so before the agent accepts any, and asks it to offer the
  user a `pseudolife-mcp backup` before it accepts many.
- It also names the merges that the deep dream makes by itself, and a judge that
  keeps failing as a reason for attention.
- A command file belongs to the plugin copy that Codex approves as a whole.
  This release changes the hook scripts too, so there is one approval for both;
  the installer and `pseudolife-mcp update` give it by themselves for users who
  said yes to Codex hook trust.
