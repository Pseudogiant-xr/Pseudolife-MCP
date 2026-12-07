### Fixed (2026-12-07 — the Claude extractor shim no longer runs your hooks, plugins and CLAUDE.md in every call)

- Each dream extraction through the Claude extractor shim is one `claude -p`
  call, and each was a full Claude Code session for the user the shim runs
  as: their settings hooks, installed plugins (the Pseudolife plugin's own
  SessionStart, Stop and other hooks, which talked to the daemon from inside
  every call), `CLAUDE.md` files and skills all loaded. Whatever they
  injected became context of the extraction prompt (about 7,000 extra
  prompt tokens per call measured on one machine), a project `CLAUDE.md`
  could change the extractor's reply, and a slow or failing hook slowed or
  failed extraction. A dream makes a hundred or more such calls.
- The shim now passes `--safe-mode`, which loads none of those (settings an
  administrator manages, and the hooks of organisation-managed plugins,
  still apply), and `--no-session-persistence`, so the calls no longer
  leave a session transcript each under `~/.claude/projects`. Sign-in is unchanged:
  subscription login, `ANTHROPIC_API_KEY` and `apiKeyHelper` all still work.
  The native shim and the Python runner (`evals/claude_shim.py`) both do
  this; the Codex shim already isolated its calls.
- A Claude CLI too old to know either flag keeps working: the shim drops
  the flag the CLI refused, logs one line naming what that costs and the
  fix (`claude update`), and offers the flag again every health interval,
  so an updated CLI regains isolation without a restart.
- Install picks this up at once. An update installs the new shim, which a
  running shim uses from its next start (next logon on Windows, next boot or
  `systemctl --user restart pseudolife-sonnet-shim.service` on Linux); the
  update does not restart a running shim.
