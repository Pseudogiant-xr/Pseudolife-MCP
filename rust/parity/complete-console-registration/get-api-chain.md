| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| GET | /api/chain | 3 | deferred | served | `read/console.rs`. `w2d_console.py` (`console-reads`, `console-reads-demote`) compared status, body and the full bank after each call with the Python daemon in #990 (October 2026) without a difference; that comparison cannot be run again. It covered the limit at 1, 0 and negative (PostgreSQL's refusal once a node exists). Rust test today: `read/console.rs::route_coercions_follow_python` (how a query number is read). No Rust test calls the route |
