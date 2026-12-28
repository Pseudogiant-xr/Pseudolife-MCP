### Fixed (2026-12-28 — `update` works on a computer that uses Docker for other things)

- `pseudolife-mcp update` no longer stops with "docker is installed but did not answer: start Docker and retry" on a computer where Docker runs but the bank is on another machine. It updates that computer's apps, as it does where Docker is not installed. An engine that really does not answer is still refused. Where an older client stops with this message, name the bank once to get this release: `pseudolife-mcp update --daemon-url https://memory.example.com`.
- On such a computer, an app whose login the bank refuses is no longer told to start Docker.
- When a move from the retired Python daemon to the Rust one is refused, the image that `update` had downloaded for it is removed again.
