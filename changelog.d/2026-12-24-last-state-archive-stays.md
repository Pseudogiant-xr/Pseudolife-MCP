### Fixed (2026-12-24 — the last state archive no longer ages out)

- While `ops/backup.sh` or `ops/backup.ps1` could make no state archive, for
  example because the daemon was stopped, the older ones aged out until none
  was left. Such a run now removes none, in the backup folder and on the
  mirror, so the last one stays until a run makes a new one. On a full disk
  that needs you to free some space; the warning now names that too.
- An old file in the backup folder that cannot be removed no longer stops the
  run before the mirror and the `/health` record. It gets a warning.
- The row-count check of `ops/backup.sh` leaves the new dump out also when the
  mirror is the backup folder under another path.
