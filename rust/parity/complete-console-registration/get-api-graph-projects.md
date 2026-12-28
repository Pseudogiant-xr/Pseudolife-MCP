| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| GET | /api/graph/projects | 3 | deferred | served | `read/graph.rs`. `w2e.py` (`console-graph-reads`, `console-graph-dossier`) compared HTTP status, bodies and bank state with the Python daemon in #1075 (October 2026) and again in the scheduled run of 13 November 2026 (run 43414735492), both times without a difference; that comparison cannot be run again. No Rust test checks the route's answer (#2459) |
