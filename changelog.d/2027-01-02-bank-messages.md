### Fixed (2027-01-02 — Finding a bank and identifying a busy lock) [#2894]
- When an update finds no bank, its volume message now refers to the Docker
  engine selected for that update. Backup and restore now mention that a
  running move can also hold the update lock.
