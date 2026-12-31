### Fixed (2026-12-31 — `doctor` says when the dreamer or the hooks are missing)

- `pseudolife-mcp doctor` reported `"ok": true` on a machine whose extractor
  did not answer, and said nothing about a connected agent without
  Pseudolife's hooks. It now asks the daemon whether a dream could reach an
  extractor. `ok` is `false`, the exit code is 1 and `recovery` gives the fix
  if none can be reached, if Codex has neither the plugin nor the folder of
  the hooks that you allowed or installed, or if the folder of Claude Code's
  plugin is gone.
- A machine set up without an extractor or without hooks stays `"ok": true`.
  Where an agent has no hooks and no choice is recorded, the report also stays
  ok and names both ways on. Claude Code's hooks have their own line,
  `claude_code_hooks`. The installer's `--codex-hooks skip` is now recorded as
  a choice.
- Where the extractor's host name does not resolve, `doctor`, the stall notice
  and `/health` now say first to start its container. A stopped extractor
  container looked like a wrong address, and the only advice was to change it.
