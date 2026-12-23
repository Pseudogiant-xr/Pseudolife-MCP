| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| POST | /api/delete | 4 | deferred | served | `routes/writes.rs`. `w2e_writes.py` compared HTTP status, response bodies and persisted state with the Python daemon in #1077 (October 2026) and again in the scheduled run of 13 November 2026 (run 43414735492), both times without a difference; that comparison cannot be run again. Rust tests today: `forget_tools.rs::delete_rejects_non_string_filters_before_matching` and `::delete_accepts_string_and_null_filters` (the filters). No Rust test calls the route |
