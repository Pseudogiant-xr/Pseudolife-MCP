| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| POST | /api/curation/dismiss-duplicate | 4 | ported | served | `routes/graph.rs`. `w2e_graph_actions.py` compared HTTP status, body and durable state, including list and object stores, which return `bad_store`, with the Python daemon in #1074 (October 2026) without a difference; that comparison cannot be run again. No Rust test calls the route |
