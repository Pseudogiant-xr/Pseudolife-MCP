### Fixed (2026-12-23 — Google Antigravity can be set up before its first server is added) [#2538]

- An empty `~/.gemini/config/mcp_config.json`, as Antigravity leaves it until its first server is added, counts as no settings. The installer writes its entry there instead of stopping with "client configuration is not valid JSON", and `pseudolife-mcp update` no longer ends with an error when no other app is set up on that machine.
- When the installer leaves a custom Antigravity entry as it is, its message now names steps that work: nothing to do if Antigravity reaches your bank, otherwise remove the entry and run the installer again.
