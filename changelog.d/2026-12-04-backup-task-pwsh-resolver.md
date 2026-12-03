### Fixed (2026-12-04 — the daily backup task no longer registers a PowerShell that can disappear) [#1659]
- `ops/install-backup-task.ps1` and `ops/install-worktree-retention.ps1`
  register the MSI install of PowerShell 7 (`%ProgramFiles%\PowerShell\7\pwsh.exe`)
  when it exists, as `ops/install-cache-retention.ps1` has since #1650. Before,
  they preferred the per-user Store alias, which leaves with the Store package:
  a host that moved PowerShell to the MSI install kept a task that showed Ready
  while every run failed with 0x80070002, so the daily backup made no backup.
- Both installers now refuse, register nothing and name the fix when the
  PowerShell they would register does not exist.
- A host that already holds the broken task is repaired by running the
  installer again: the backup installer always re-registers, and the
  worktree-retention installer re-registers when the PowerShell path changed.
