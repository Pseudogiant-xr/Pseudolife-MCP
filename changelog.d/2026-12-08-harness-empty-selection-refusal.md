### Fixed (2026-12-08 — the batch harness refuses an empty selection instead of reporting a failure) [#2205]

- **`python ops/integrate.py harness` reports a selection that ran no case
  as not run, on every Python version.** Python 3.12 and newer make
  `python -m unittest` exit 5 when it ran nothing, and the far half
  (`ops/rust-harness-remote.ps1`) reported that as an ordinary failure
  (`pytest exit 5`). It now refuses it with "no executed cases", as it
  already did on 3.11, but only when unittest's own footer says
  `NO TESTS RAN` (Python 3.12.0's `NO TESTS RAN (skipped=N)` is refused as
  a selection that skipped every case). Any other exit 5 stays a failure, including a
  `setUpClass` or `setUpModule` error, which Python 3.12 also reports with
  exit 5 and `Ran 0 tests` followed by `FAILED`. pytest's own exit 5
  (nothing collected) is refused as not run too. The far half's harness
  environment is still pinned to Python 3.11, so today this mainly changes
  what its tests see.
- **The far half reads unittest's footer, not any matching line.** It takes
  the last `Ran N tests` line that follows unittest's separator on stderr,
  plus the status line after it. A footer found only on stdout (a runner
  built on `sys.stdout`, or a nested run's output) is refused with that
  cause rather than counted. A member's own output can no longer stand in
  for the result: before, a printed `Ran 3 tests` line could make an empty run
  pass. A `FAILED` footer with exit 0 (`unittest.main(exit=False)`) is now a
  failure, and skips listed beside expected failures count as skips.
- **`open` sends the operator to bisect only on a demonstrated failure.** A
  harness result whose summary shows only skips is named a selection or
  prerequisite problem, and a clean exit with no pass count is refused as
  incomplete evidence to rerun, not as a culprit to drop.
