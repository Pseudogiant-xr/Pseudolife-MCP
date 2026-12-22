### Fixed (2026-12-23 — a backup never deletes the files it has just written)

- `pseudolife-mcp backup --keep-days 0`, or a negative number, on a bank
  without Docker deleted the backup it had just made along with every older
  one, and still exited 0. It now always keeps this run's files. 0 still
  removes every earlier backup; to keep every backup, pass a large number
  such as `36500`. The default of 7 days is unchanged.
- `ops/backup.ps1 -KeepDays 0` and a negative number in `ops/backup.ps1` or
  `ops/backup.sh` did the same, in the backup folder and on the mirror. Both
  scripts now keep this run's files.
- With `-MirrorKeep N` / `--mirror-keep N`, a mirror already holding N dumps
  whose names sort above a date (such as a migration's `pg18cut` dump) lost
  each new copy right after it was reported as mirrored. The new copy now
  stays, the mirror then holds one more than N, and the script names those
  dumps.
- When a copy to the mirror was cut short (a full disk, a share that dropped
  out), both scripts could still remove the older, complete copies there. They
  now remove nothing from the mirror in that run.
