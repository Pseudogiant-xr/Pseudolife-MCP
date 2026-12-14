### Fixed (2026-12-14 — Keep Codex hook approvals until the first upgrade decision)
- A release update asks once before replacing an approved Codex plugin
  when there is no saved choice. Yes lets updates reapprove eligible hooks
  for each verified release. No leaves approval to you. Without an answer,
  the update keeps the plugin in place and prints the command to finish.
