### Fixed (2026-12-11 — the PowerShell session-start hook no longer sends the home folder's name when home is reached through a link)
- The PowerShell session-start hook (`lifecycle.ps1`) sends no project name
  from the home folder, but it compared home by its spelling. When home, or a
  folder above it, was a junction or a symbolic link, a session started at
  home by its other spelling (the link, or the folder it points to) sent the
  home folder's name, which is usually the user's name. The same happened for
  a dotfiles repository at home entered that way. The hook now follows every
  junction and symbolic link along both paths before comparing them, as
  `session-start.sh` (`pwd -P`) and the native client (`canonicalize`)
  already did, and takes each Windows folder name as it is on disk (the long
  form of an 8.3 short name), so a differently spelled home still matches.
- The plugin's `hooks.json` is unchanged, so Codex does not ask for hook
  approval again. Install and update need no new step: the script reaches
  clients with the next client update.
