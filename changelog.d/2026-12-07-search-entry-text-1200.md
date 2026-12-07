### Changed (2026-12-07 — memory_search shows twice as much of each long entry)
- `memory_search` over MCP now returns up to 1,200 characters of each entry's
  text before cutting it and marking it `truncated: true`, instead of 600
  (`memory.mcp.entry_text_chars`). In long entries such as assistant replies
  the answer often sat past the first 600 characters, where an agent that does
  not follow up with `memory_get` never saw it.
- A search whose hits are long now costs more tokens: each long entry is up to
  about 300 tokens instead of about 150. Short entries are unchanged.
- To go back, set `memory.mcp.entry_text_chars: 600` in `config.yaml` or in
  the Console's config editor. A config that already sets
  `entry_text_chars` keeps its value; nothing else changes on update.
