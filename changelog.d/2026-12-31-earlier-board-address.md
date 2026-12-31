### Fixed (2026-12-31 — Keep an earlier board address linked after a refused return) [#2499]
- When an earlier session tries to reclaim a T3 Code thread while its successor is still attached, the board remembers which session took over. Once the earlier session disconnects, the board can direct senders to the current address and move unread peer mail there.
