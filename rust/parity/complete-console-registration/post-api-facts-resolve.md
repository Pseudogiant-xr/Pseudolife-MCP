| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| POST | /api/facts/resolve | 4 | deferred | served | `routes/writes.rs`. `w2e_writes.py` compared HTTP status, response bodies and persisted state with the Python daemon in #1077 (October 2026) without a difference; that comparison cannot be run again. Rust test today: `dream/forget_source_tests.rs::a_console_accept_keeps_a_dreamed_contender_through_a_forget` (an accept through the route). The refusals and a reject have none (#2547) |
