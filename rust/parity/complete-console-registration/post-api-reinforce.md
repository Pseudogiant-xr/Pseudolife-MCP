| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| POST | /api/reinforce | 4 | deferred | served | `routes/writes.rs`. `w2e_writes.py` compared HTTP status, response bodies and persisted state with the Python daemon in #1077 (October 2026) and again in the scheduled run of 13 November 2026 (run 43414735492), both times without a difference; that comparison cannot be run again. Rust test today: `routes/writes.rs::console_numeric_conversions_keep_python_coercion_and_exception_classes` (how the ID is read). No Rust test calls the route |
