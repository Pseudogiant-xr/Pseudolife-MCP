### Removed (2026-12-23 — The Rust mirror rehearsal)

- `ops/docker-compose.rust-mirror.yml` and its seeding script are gone. They ran a Rust daemon on a private copy of the bank to compare it with the Python daemon, which no longer exists. If you still have a `pseudolife-mirror` project, `docker compose -p pseudolife-mirror ps` shows it. Its database is only a copy, never your live bank.
