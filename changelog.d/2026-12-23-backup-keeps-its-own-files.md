### Fixed (2026-12-23 — a backup never deletes the files it has just written)

- `pseudolife-mcp backup --keep-days 0` on a bank without Docker deleted the
  backup it had just made along with every older one, and still exited 0. It
  now always keeps this run's files. 0 still removes every earlier backup; to
  keep every backup, pass a large number such as `36500`. The default of 7
  days is unchanged.
- `ops/backup.ps1 -KeepDays 0` did the same, in the backup folder and on the
  mirror. It now keeps this run's files.
- A negative number, such as `--keep-days -7` typed for 7, removed every
  backup on a bank without Docker and in both checkout scripts.
  `pseudolife-mcp backup`, `ops/backup.ps1` and `ops/backup.sh` now refuse it
  before they write or delete anything, also for a Docker bank.
- With `-MirrorKeep N` / `--mirror-keep N`, a mirror already holding N dumps
  whose names sort above a date (such as a migration's `pg18cut` dump) lost
  each new copy right after it was reported as mirrored. The new copy now
  stays, the mirror then holds one more than N, and the script names those
  dumps.
