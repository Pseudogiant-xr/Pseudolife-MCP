### Changed (2026-12-23 — `update` on a client machine finds your bank by itself) [#2510]

- `pseudolife-mcp update` and `pseudolife-mcp update --clients-only` no longer need `--daemon-url` on a machine without its own bank: when every client there names the same address, the update uses it. If the clients name different addresses, or one names none, the error says which client names what.
