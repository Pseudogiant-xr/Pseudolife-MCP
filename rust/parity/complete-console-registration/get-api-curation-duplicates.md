| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| GET | /api/curation/duplicates | 3 | ported | served | `routes/graph.rs`. `w2e_graph_actions.py` compared HTTP status, body and durable state with the Python daemon in #1074 (October 2026) and again in the scheduled run of 13 November 2026 (run 43414735492), both times without a difference; that comparison cannot be run again. Rust test today: `graph_consolidation_tests.rs::slot_duplicates_match_python` (which slots count as duplicates). No Rust test calls the route |
