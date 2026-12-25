| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| GET | /api/world | 3 | deferred | served | `read/console.rs`. `w2d_console.py` (`console-reads`, `console-reads-demote`) compared status, body and the full bank after each call with the Python daemon in #990 (October 2026) without a difference; that comparison cannot be run again. It covered the cap, stale demotion. Rust tests today: `read/console.rs::limited_caps_and_reports_the_total` and `::route_coercions_follow_python` (the cap and how it is read). No Rust test calls the route |
