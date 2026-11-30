### Removed (2026-11-29 — the stress loop's live-oracle selections)
- A manual stress dispatch refuses `row:` and `scenario:` selections, which ran live comparisons against the frozen oracle, and names the pytest and `cargo:` forms to use instead; the `frozen_head` dispatch input, the oracle binding step and the last files of `evals/rust_port/` (its binder) are gone.
