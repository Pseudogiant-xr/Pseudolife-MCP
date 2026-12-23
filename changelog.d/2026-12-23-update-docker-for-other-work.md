### Fixed (2026-12-23 — `update` runs on a client machine that uses Docker for other work) [#2510]

- `pseudolife-mcp update` no longer stops with "docker is installed but did not answer: start Docker and retry" on a machine where Docker runs but the bank does not. To update that machine's clients, run `pseudolife-mcp update --clients-only --daemon-url <url>` with your bank's address. If 0.31.0 reaches the bank through a tunnel on 127.0.0.1, this first update still stops there: run the installer once with `--client-only --daemon-url <url>` instead.
