### Changed (2026-12-07 — CodeQL alerts in test code no longer hold up a batch)

- **CodeQL no longer analyses files that are only test code.** The
  analyses skip the files `.github/codeql/test-only-paths.json` lists:
  Rust `*_tests.rs` and `tests.rs` modules declared under `#[cfg(test)]`,
  each crate's `tests/` folder, and Python `test_*.py` and `conftest.py`.
  A guard (`tests/test_codeql_test_code.py`) keeps every one of those
  globs matching only files that are compiled or run solely as tests, and
  the CodeQL config ignoring exactly those globs. A branch analysis showed
  both languages honour the setting: the alerts in those files disappeared
  while those in production files stayed.
- **`python ops/integrate.py merge` dismisses alerts in test code itself.**
  When code scanning's `CodeQL` result alone stands between a batch and its
  merge, and every open alert on the batch's merge ref sits in test code at
  the batch head (a test-only file, or a Rust line inside an item an outer
  `#[cfg(test)]` or `#[cfg(all(test, ...))]` attribute compiles only for
  tests), `merge` dismisses each as "used in tests" with a comment naming
  its rule and file. It lists them in one comment on the batch, waits for
  the result to turn green and merges. One alert anywhere else, and it
  dismisses none and refuses, naming that alert.
