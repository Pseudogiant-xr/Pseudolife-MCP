| Method | Path | Phase | Status | Rust | Evidence |
|---|---|---:|---|---|---|
| POST | /api/maintainer/repudiate | 4 | deferred | served | `maintainer_ops` signed completion and board transaction. The board harness's `maintainer-*` scenarios compared HTTP responses, passkey and nonce rows, board state and audit chains with the Python daemon, last in the scheduled run of 13 November 2026 (run 43414735492), without a difference; that comparison cannot be run again. #2547 lists the behaviours of these actions that no Rust test covers |
