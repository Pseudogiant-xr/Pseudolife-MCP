### Changed (2026-12-08 — the batch harness reader knows the CodeQL dep-info check)

- **The batch builder's harness-coverage reader classifies
  `ops/codeql_depinfo.py`.** It is accepted in the Rust and candidate build
  jobs (and their stress copies) from a repository-root step, only as a
  rerun of `cargo check` or `cargo build`; anywhere else, or as any other
  command, the reader still refuses. The controller reads its own copy of
  the reader, never the batch head's, so this lands before the workflow
  steps that run the check.
