### Changed (2026-12-08 — the compiler now proves CodeQL's test-only files stay out of production builds)

- **CI checks each Rust build's dep-info against the test-only globs.**
  CodeQL skips the files `.github/codeql/test-only-paths.json` matches, and
  `tests/test_codeql_test_code.py` checks the Rust ones by reading source as
  text, which cannot see an edge a procedural macro or macro indirection
  creates. `ops/codeql_depinfo.py` asks the compiler instead: after each CI
  compile (the Rust job's three check configurations on Linux and Windows,
  both release candidates, and the macOS client build) it reruns the same
  cargo command, reads the dep-info of every lib, bin, proc-macro and build
  script not compiled as a test, and fails if any of them read a test-only
  file. It refuses rather than passes on anything it cannot read or place.
  The rerun finds every unit fresh, so the step adds about a second.
