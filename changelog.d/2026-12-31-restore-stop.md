### Fixed (2026-12-31 — A failed daemon stop leaves the bank alone) [#2737]
- If Docker cannot stop the daemon, both checkout restore scripts now tell
  you how to retry. The PowerShell script used to go on to disconnect
  sessions and replace the bank while the daemon could still be writing.
