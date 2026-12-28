| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| GET | /api/graph/entity-provenance | 3 | deferred | served | `read/graph.rs`. `w2e.py` (`console-graph-reads`, `console-graph-dossier`) compared HTTP status, bodies and bank state with the Python daemon in #1075 (October 2026) and again in the scheduled run of 13 November 2026 (run 43414735492), both times without a difference; that comparison cannot be run again. Rust test today: `routes/console_bank_tests.rs::console_reads_take_their_parameters_through_the_route` (the limit and its refusals) |
