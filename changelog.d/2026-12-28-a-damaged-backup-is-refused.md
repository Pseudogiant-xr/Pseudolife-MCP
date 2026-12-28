### Fixed (2026-12-28 — A cut-off or damaged backup is refused before the bank is replaced)

- **`ops/restore.sh` and `ops\restore.ps1` read the whole dump before they
  change anything**, in a rehearsal and in a real restore. A dump that is cut
  off, has a damaged byte or lacks its last line is refused: the bank and the
  daemon stay as they are, and the message names the file and what to do.
  Before, a real restore from such a file could end with "Restore complete"
  although rows were missing. `pseudolife-mcp restore` always checked the dump
  first and is unchanged. The check unpacks the dump one extra time.
- If the replay fails later, also because the dump stops unpacking, the restore
  fails too, and it prints the command that brings back the bank as it was when
  that restore started.
- `ops/backup.sh` no longer keeps a new dump that has a damaged byte but still
  shows its last line, and `ops\migrate-pg18.ps1` no longer replays a damaged
  copy of its dump.
