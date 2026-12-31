### Fixed (2026-12-30 — The session hooks work beside a proxy setting)

- On a computer whose environment, or Windows itself, names a proxy, the
  hooks asked for the memory daemon at `127.0.0.1` or `localhost` through that
  proxy, which cannot reach it. Sessions then started without their memory
  briefing, and the prompt and session-end hooks did nothing. The hooks now ask
  a daemon on this computer directly. A daemon at any other address uses the
  proxy as before.
- The hooks' files changed, so Codex 0.164 and later needs a new approval of
  the plugin's hooks and does not run them until then. If you said yes to
  Codex hook trust, `pseudolife-mcp update` carries your approvals over where
  it can. Otherwise Codex asks you to approve the Pseudolife hooks again.
