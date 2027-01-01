### Fixed (2027-01-01 — The installer's menu, help and written files say what happens)

- `--instructions append` (`-Instructions append`) leaves Claude Code's
  `CLAUDE.md` alone while the Claude Code plugin is switched on for all
  projects. Asking for Codex's written instructions used to put the same 9 KB
  there as well. Where the plugin is off or installed for one project only, its
  files are gone, your `settings.json` switches Claude Code's hooks off, or
  `CLAUDE_CODE_PLUGIN_CACHE_DIR` is set, the option writes the file as before.
- The comment that opens the standing instructions in your file no longer names
  files of Pseudolife's source code.
- The menu of agents always lists Google Antigravity, and says so when it was
  never opened on this computer.
- `--help` no longer names internal documents, and says that `--no-token` is
  refused. The hook menu says that it is about Codex. The check before the
  install no longer ends by pointing back to the Quickstart.
- A pairing code that is refused, or a missing token file, now names
  `invite --replace` for a computer that was paired before.
- The README's costs say how much of the memory each mode uses, and its
  results no longer lead with a number that was retired.
