### Fixed (2026-12-19 — Fewer redundant T3 board notices) [#2441]

- When T3 confirms a thread is running, the board gives that turn up to ten minutes from the original due time to acknowledge mail before queuing another turn. A stale running status can delay a notice by up to nine extra minutes. Update both the daemon and client and start a new session.
