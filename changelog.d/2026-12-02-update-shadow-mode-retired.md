### Removed (2026-12-02 — update's shadow mode is retired with the Python daemon)
- `pseudolife-mcp update --shadow` is gone. Shadow mode ran a read-only Rust
  daemon beside a Python daemon so the two could be compared, and no host runs
  the Python daemon any more. Every form of the flag (the start
  `--engine rust --shadow --checkout <repo>`, the removal
  `--engine python --shadow --checkout <repo>`, a bare `--shadow`, and
  `-Shadow` / `--shadow` through `ops/update.ps1` and `ops/update.sh`) is now
  refused before anything runs, says nothing was changed, and names the plain
  `pseudolife-mcp update`.
- A companion container an earlier version left running is not removed for
  you: the refusal names the one `docker rm` command for it, and
  `docs/dev/run-rust-beside-python.md` covers the rest (switching off the
  companion's read-only bank login and removing its model cache volume).
- The release Compose bundle still carries `docker-compose.rust-shadow.yml`,
  because clients released before this change refuse a bundle without it.
