| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| POST | /api/graph/assign-scope | 4 | ported | served | `routes/graph.rs`. `w2e_graph_actions.py` compared HTTP status, body and durable state, including the adaptation error of an object source, with the Python daemon in #1074 (October 2026) without a difference; that comparison cannot be run again. No Rust test calls the route (#2547). List and null sources remain declared in `daemon/divergences/write-path-w2-e/console-post-api-graph-assign-scope-with.md` |
