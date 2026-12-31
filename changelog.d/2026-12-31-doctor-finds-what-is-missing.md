### Fixed (2026-12-31 — `doctor` says when the dreamer or the hooks are missing)

- `pseudolife-mcp doctor` reported `"ok": true` on a machine whose extractor
  did not answer, and said nothing about a connected agent without
  Pseudolife's hooks. It now asks the daemon whether a dream could reach an
  extractor. If none can be reached, if Codex has none of the hooks that you
  allowed, or if the folder of the installed Codex hooks or of Claude Code's
  plugin is gone, `ok` is `false`, the exit code is 1, and `recovery` gives
  the fix.
- A machine set up without an extractor or without hooks stays `"ok": true`.
  Where an agent has no hooks and no choice is recorded, the report also stays
  ok and names both ways on. Claude Code's hooks have their own line,
  `claude_code_hooks`. The installer's `--codex-hooks skip` is now recorded as
  a choice.
