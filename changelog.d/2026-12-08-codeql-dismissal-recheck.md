### Changed (2026-12-08 — a dismissal as "used in tests" no longer hides production code)

- **`python ops/integrate.py merge` re-checks every alert dismissed as
  "used in tests" before it merges a batch.** Code scanning ties a
  dismissal to a hash of the alert's line text, not to the
  `#[cfg(test)]` around it, so a change that moved a dismissed test line
  into production code stayed dismissed. `merge` now finds each line with
  that hashed text at the batch head, in the alert's file and in every
  file the batch adds, renames or changes, whoever dismissed it, and
  refuses, naming the alert, when one is not test code or cannot be
  judged. It applies the same check to the alerts it is about to dismiss,
  before the first one, and changes no alert itself; a refusal after its
  own dismissals names them. It also refuses until code scanning has
  analysed the batch head and master's analyses have caught up with the
  batch's base, since a pull request's analysis reports only results its
  diff touches, and it refuses a listing row, dismissal reason or file it
  does not recognise or cannot read.
