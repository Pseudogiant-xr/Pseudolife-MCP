| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| POST | /api/graph/rejudge | 4 | ported | served | `routes/graph.rs`. `w2e_graph_actions.py` compared HTTP status, body and durable state with the Python daemon in #1074 (October 2026) and again in the scheduled run of 13 November 2026 (run 43414735492), both times without a difference; that comparison cannot be run again. Rust tests today: `routes/graph.rs::rejudge_forgets_a_verdict_even_from_a_malformed_memo` and `::exhausted_rejudge_budget_never_enumerates_curation`. No Rust test calls the route |
