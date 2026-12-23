| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| POST | /api/facts/forget | 4 | deferred | served | `routes/writes.rs`. `w2e_writes.py` compared HTTP status, response bodies and persisted state with the Python daemon in #1077 (October 2026) without a difference; that comparison cannot be run again. No Rust test calls the route (#2547) |
