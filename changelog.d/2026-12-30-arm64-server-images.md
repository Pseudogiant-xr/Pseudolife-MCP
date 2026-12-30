### Added (2026-12-30 — Native ARM64 server images) [#1872]
- The daemon and PostgreSQL images share one release tag per image across Linux amd64 and arm64. Docker can select a native image on ARM Linux and Apple silicon. Release discovery waits for both architectures of both images.
