### Fixed (2027-01-01 — A finished update no longer blocks the next one)

- On Linux and macOS, a program that a Docker command left running in the
  background could keep the update lock after `pseudolife-mcp update` had
  ended. Every later update, restore, backup and move, also the daily backup,
  then stopped and said that another one was running ("another pseudolife-mcp
  update, restore, backup or move is running (pid unknown)" from `update`),
  until that program ended. An update that this release or a later one starts
  now frees the lock when it ends; the update that installs this release is
  still started by the older client. The lock stays held, as before, while a
  command that was cut off (by its time limit, an interrupt or a kill) is
  still working, and after a passkey setup that failed or was refused while a
  newer release's updater ran the update, until the programs it left running
  have ended.
