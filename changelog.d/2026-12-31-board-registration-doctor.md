### Fixed (2026-12-31 — Board registration timeouts point to the connection check) [#2665]
- When the daemon takes too long to answer a board registration request, the client now suggests `pseudolife-mcp doctor`. The previous suggestion, `pseudolife-mcp status`, was an unknown command.
