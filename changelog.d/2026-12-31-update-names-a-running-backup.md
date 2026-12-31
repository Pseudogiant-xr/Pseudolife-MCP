### Fixed (2026-12-31 — An update that meets a backup no longer blames another update)
- `pseudolife-mcp update` refused with "another pseudolife-mcp update is running" also when a backup held the lock, such as the daily one. It now says "another pseudolife-mcp update, restore, backup or move is running". (#944)
- The daily backup job no longer pauses for six hours when a container of the bank is not there as the backup starts, for example while the installer or a stack manager puts a new one in its place. It looks again after an hour. (#944)
- On a computer where `update` finds no bank, it no longer says that the computer does not run one: another Docker on it may. (#944)
