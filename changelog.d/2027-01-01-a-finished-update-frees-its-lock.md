### Fixed (2027-01-01 — A finished update no longer blocks the next one)

- On Linux and macOS, a program that a Docker command left running in the
  background could keep the update lock after `pseudolife-mcp update` had
  ended. Every later update, restore, backup and move, also the daily backup,
  then stopped with "another pseudolife-mcp update, restore, backup or move is
  running (pid unknown)" until that program ended. An update now frees the lock
  when it ends. The lock stays held, as before, while a command that was cut off
  (by its time limit, an interrupt or a kill) is still working.
