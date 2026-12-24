### Fixed (2026-12-24 — conductor-watch tells a Codex session how to name its owner) [#2473]

- Started in a Codex session, `pseudolife-mcp conductor-watch` named only a
  Claude Code variable that Codex does not have. It now says that `--owner` is
  needed there and where the session reads its own address. A shell that
  carries the ids of both hosts gets the same answer; before, it took the
  Claude Code session as the owner without a word. A bare `--stop` there
  still stops the watcher of that session's own state file, and otherwise asks
  whose watcher to stop.
- The notices a watcher sends when it stops name the restart command with
  `--owner` and the owner's address filled in, so it works in every session.
