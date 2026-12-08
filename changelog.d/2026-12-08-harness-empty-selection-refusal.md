### Fixed (2026-12-08 — the batch harness refuses an empty selection instead of reporting a failure) [#2205]

- **`python ops/integrate.py harness` reports a selection that ran no case
  as not run, on every Python version.** Python 3.12 and newer make
  `python -m unittest` exit 5 when it ran nothing, and the far half
  (`ops/rust-harness-remote.ps1`) reported that as an ordinary failure
  (`pytest exit 5`). It now refuses it with "no executed cases", as it
  already did on 3.11. A `setUpClass` or `setUpModule` error, which Python
  3.12 also reports with exit 5 and `Ran 0 tests`, stays a failure because
  its summary says `FAILED`. pytest's own exit 5 (nothing collected) is
  refused the same way. The far half's harness environment is still
  pinned to Python 3.11, so today this mainly changes what its tests see.
- **The far half reads unittest's own summary line,** the last `Ran N tests`
  line, so a line a member printed earlier can no longer stand in for an
  empty run.
- **`open` names a harness result that passed no case** (every case
  skipped) as a selection or prerequisite problem, not as a culprit to
  bisect.
