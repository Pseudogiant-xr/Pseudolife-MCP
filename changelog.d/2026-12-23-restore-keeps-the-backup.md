### Fixed (2026-12-23 — restoring an older backup no longer deletes it)

- `ops/restore.sh --apply` and `ops/restore.ps1 -Apply` take a safety backup
  first, and that backup removed everything in `data/backups` older than 7
  days, the dump and state archive being restored included. With an old state
  archive the restore then stopped half-way, with the database replaced and
  the state folder empty. The safety backup now removes nothing, in the backup
  folder or on the mirror. `pseudolife-mcp restore` was not affected.
- Both scripts now read the state archive to its end before they change
  anything, so a missing or damaged one stops the restore while the bank and
  its state are still in place. A rehearsal uses the same check; before, it
  could pass a damaged archive.
- A file name with spaces or other special characters, such as
  `pseudolife_state-copy 2.tgz`, now works. Before, a restore with such a
  state archive emptied the state folder and then stopped, and `restore.ps1`
  called a file with `[` and `]` in its name missing.
- `ops/backup.sh --no-rotate` and `ops/backup.ps1 -NoRotate` take a backup
  without removing older ones.
