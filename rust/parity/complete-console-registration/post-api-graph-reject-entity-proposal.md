| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| POST | /api/graph/reject-entity-proposal | 4 | ported | served | `routes/graph.rs`. `w2e_graph_actions.py` compared HTTP status, body and durable state, including boolean, array, object and Unicode-digit IDs and rejection retirement before binding errors (`console-graph-malformed`), with the Python daemon in #1074 (October 2026) and again in the scheduled run of 13 November 2026 (run 43414735492), both times without a difference; that comparison cannot be run again. No Rust test calls the route |
