### Changed (2026-12-08 — the compiler now proves CodeQL's test-only files stay out of production builds)

- **CI checks each Rust build's dep-info against the test-only globs.**
  CodeQL skips the files `.github/codeql/test-only-paths.json` matches, and
  `tests/test_codeql_test_code.py` checks the Rust ones by reading source as
  text, which cannot see an edge a procedural macro or macro indirection
  creates. `ops/codeql_depinfo.py` asks the compiler instead: after each CI
  compile (the Rust job's three check configurations on Linux and Windows,
  both release candidates, the macOS client build, and the release
  workflow's native build for every release target) it reruns the same
  cargo command, reads the dep-info of every lib, bin, proc-macro and build
  script not compiled as a test, and fails if any of them read a test-only
  file. It refuses rather than passes on anything it cannot read or place,
  and unless cargo reports every unit of the rerun fresh, so it judges the
  build the step made, not a rebuild; the step adds about a second.
- **`ops/integrate.py merge` dismisses no CodeQL alert on a batch that
  changes the dep-info check** (`ops/codeql_depinfo.py`, or
  `tests/test_codeql_depinfo.py`, which pins the workflow steps that run
  it), as it already did for the globs, their reader and its guard, since a
  weakened check could let production code pass as test code.
