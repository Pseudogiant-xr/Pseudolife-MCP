### Fixed (2026-12-23 — `update` runs on a client machine that uses Docker for other work) [#2510]

- `pseudolife-mcp update` no longer stops with "docker is installed but did not answer: start Docker and retry" on a machine where Docker runs but the bank does not. It updates that machine's clients.
