| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| GET | /api/episodes/summary | 3 | deferred | served | `read/console.rs`. `w2d_console.py` (`console-reads`, `console-reads-demote`) compared status, body and the full bank after each call with the Python daemon in #990 (October 2026) without a difference; that comparison cannot be run again. It covered uncompacted `recent_entries`, an absent id. No Rust test calls the route |
