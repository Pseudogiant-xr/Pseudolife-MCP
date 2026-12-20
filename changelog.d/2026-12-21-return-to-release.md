### Added (2026-12-21 — Return a Rust checkout daemon to release updates) [#2110]
- Run `pseudolife-mcp update --return-to-release --tag <version>` to replace a checkout build with the published Docker image, even when their versions match. The switch backs up the bank and state and keeps the checkout image for rollback. Plain updates stay on the checkout until you choose to switch.
