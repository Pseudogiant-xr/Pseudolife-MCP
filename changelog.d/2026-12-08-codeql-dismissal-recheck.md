### Changed (2026-12-08 — a dismissal as "used in tests" no longer hides production code)

- **`python ops/integrate.py merge` re-checks every alert dismissed as
  "used in tests" before it merges a batch.** Code scanning ties a
  dismissal to the alert's file and a hash of its line's text, not to the
  `#[cfg(test)]` around it, so a change that moved a dismissed test line
  into production code of the same file stayed dismissed. `merge` now
  finds each copy of such a line in its file at the batch head (the same
  hashed text code scanning matches on), whoever dismissed it, and refuses,
  naming the alert, when one is not test code or cannot be judged. It
  applies the same check to the alerts it is about to dismiss, before the
  first one, and changes no alert when it refuses. It also refuses until
  code scanning has analysed the batch head and master's analyses have
  caught up with the batch's base, since a pull request's analysis reports
  only results its diff touches.
