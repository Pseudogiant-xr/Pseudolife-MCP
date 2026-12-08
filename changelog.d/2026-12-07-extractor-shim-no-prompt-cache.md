### Changed (2026-12-07 — Claude extractor calls stop paying for prompt-cache writes they never read)

- Each `claude -p` call the Claude extractor shim makes wrote nearly its whole
  prompt to the prompt cache. On a Claude subscription the CLI caches for one
  hour, at twice the price of plain input. Every extraction prompt ends in its
  own batch of notes and known facts, so those cache entries were almost never
  read back.
- The shim now runs each Claude call with `DISABLE_PROMPT_CACHING=1`, on both
  spawn paths and for the health probe; the Python runner
  (`evals/claude_shim.py`) does the same. Five real-shaped claims calls on
  claude-opus-5-5 compared three settings:
  - default caching: $0.243;
  - a five-minute cache: $0.166;
  - caching off: $0.165.

  Replies were equally usable in all three. These are the CLI's own
  API-price figures; how a subscription's usage limits weigh cache writes was
  not measured.
- Sign-in is unchanged (subscription login, `ANTHROPIC_API_KEY`,
  `apiKeyHelper`). A Claude CLI that does not know the variable ignores it and
  caches as before. The Codex shim is unaffected.
- Install picks this up at once. An update installs the new shim, which a
  running shim uses from its next start (next logon on Windows, next boot or
  `systemctl --user restart pseudolife-sonnet-shim.service` on Linux); the
  update does not restart a running shim.
