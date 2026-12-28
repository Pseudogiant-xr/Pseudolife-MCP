### Fixed (2026-12-28 — the Windows installer works for an account name with a letter like "é") [#2719]

- **On Windows, `ops\install.ps1` now finishes when your user folder's name has
  a letter outside plain ASCII, such as `José`.** Before, it warned
  that the native client could not be installed, although it was, and set up no
  app; a rerun ended the same way. If that happened to you, run the new
  release's installer once.
- While it runs, the installer switches its window to UTF-8. It puts the
  former code page back at the end, also after an error or Ctrl-C.
