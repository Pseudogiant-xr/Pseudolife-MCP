### Fixed (2026-12-28 — `update` works on a computer that uses Docker for other things)

- `pseudolife-mcp update` no longer stops with "docker is installed but did not answer: start Docker and retry" on a computer where Docker runs but the bank is on another machine. It updates that computer's apps, as it does where Docker is not installed. A Docker that really does not answer is still not taken for such a computer.
- An older client that stops with this message gets this release in one run, once the bank has it: `pseudolife-mcp update --daemon-url https://memory.example.com`, with the bank's address. If the bank is reached through a tunnel, at `127.0.0.1` or `localhost`, set the environment variable `PSEUDOLIFE_DOCKER` to `none` for that run instead.
- On such a computer, an app whose login the bank refuses is no longer told to start Docker.
- When `update` moves a retired Python daemon to the Rust one by itself and the move is refused before the backup, it again tries to remove the image it had just downloaded for it.
