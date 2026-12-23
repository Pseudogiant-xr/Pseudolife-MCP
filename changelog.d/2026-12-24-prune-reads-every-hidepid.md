### Fixed (2026-12-24 — the clean-up tool keeps cargo targets when Linux hides other users' processes in any way) [#2238]

- On a host whose `/proc` is mounted with `hidepid=ptraceable`, `ops/prune_worktrees.py` took the list of its own user's processes for the whole list, and could remove a cargo target that another user's process was using. Every `hidepid` value but `0` and `off` now keeps every target that is judged by its owners (`--target-root`), and so does a mount list that cannot be read; folders under a cache root are judged as before; the note says that `hidepid` may be the reason.
