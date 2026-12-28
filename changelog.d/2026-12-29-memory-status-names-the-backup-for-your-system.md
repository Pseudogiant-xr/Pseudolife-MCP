### Fixed (2026-12-29 — `/memory-status` names the backup script for your system)

- **`/memory-status` now suggests the right backup on Linux, macOS and
  Windows.** Before, it named only the Windows scripts and their
  `-AcceptRowDrop`. Without a checkout it suggests `pseudolife-mcp backup` and
  says that this one leaves no record in `/health`, so a missing `last_backup`
  does not mean there that backups have stopped.
- Two files of the plugin changed for this. Codex ties its approval to the whole
  plugin copy, so its PseudoLife hooks stop at the update until they are
  approved again, once for everything in this release.
