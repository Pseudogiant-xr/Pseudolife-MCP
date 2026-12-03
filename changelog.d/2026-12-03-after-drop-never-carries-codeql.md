### Changed (2026-12-03 — a batch rebuilt after a drop waits for its own CodeQL result)

- **`python ops/integrate.py merge` no longer carries CodeQL's checks**
  from a closed batch to the batch rebuilt from it with `build
  --after-drop`. The analysis reads the whole tree, and the rebuilt head
  lacks the dropped members' code, so the closed head's result says nothing
  about it. The `Analyze (<language>)` jobs and the `CodeQL` result code
  scanning posts must now pass on the new head. One not reported there yet is
  waited for, and the refusal says so; an `Analyze` job still missing once
  every run on the new head has finished refuses the fast path, since the
  CodeQL workflow did not run there. Every other job that succeeded on the
  closed head is still carried as before.
