### Fixed (2026-12-30 — The session hooks work beside a proxy setting)

- On a computer whose environment, or Windows itself, names a proxy, the
  hooks asked for the memory daemon at `127.0.0.1` or `localhost` through that
  proxy, which cannot reach it. Sessions then started without their memory
  briefing, and the prompt and session-end hooks did nothing. The hooks now ask
  a daemon on this computer directly. A daemon at any other address uses the
  proxy as before.
- Codex asks you to approve the Pseudolife hooks again after this update,
  because their files changed. Until then Codex does not run them.
