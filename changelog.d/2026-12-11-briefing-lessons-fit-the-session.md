### Fixed (2026-12-11 — session-start lessons fit the session's project, not the alphabet) [#1515]
- The "Lessons from past work" block at session start no longer shows the
  same three lessons in every session. It used to take the alphabetically
  first current lessons by task name, so a large bank showed lessons from
  unrelated projects everywhere. The briefing now ranks every current lesson
  and shows the best three for the session.
- The plugin's session-start hooks (`session-start.sh`, `lifecycle.ps1`) and
  `pseudolife-mcp briefing` (plain and `--hook-json`) send the session's
  project by name only. In a repository that is the origin remote's
  repository name when the origin is a remote URL (a scheme URL other than
  `file://`, or `host:path`), else the main checkout's folder name (a
  worktree gives its main checkout's); outside one it is the folder's own
  name. They never send a path or a name taken from a local origin path,
  and send nothing from the home folder or a filesystem root, nor for a
  repository rooted at either, whatever its origin (dotfiles at home are the
  user's own). The daemon reads the name and does not log it. Schema v62
  also stores it on the session's registration (see the entry for lessons
  that follow their project).
- With a project name, the daemon embeds it once per session start, outside
  the write lock and within one second; when the embedder is still busy with
  other work at that deadline, the embedding is skipped instead of queued.
  Then it shows only lessons whose
  similarity to it reaches the new `memory.lessons.briefing_min_score`
  (default `0.45`), best fit first, then most recently confirmed. A lesson
  below the floor is left out rather than shown, so a session may see fewer
  than three lessons, or none.
- Without a project name (an older client, or a folder with no project), or
  when the embedding fails or times out, the briefing shows the most recently
  confirmed lessons. The rest of the briefing is unaffected either way.
- Avoid-class lessons still come first among those shown and win ties, but
  no longer displace a better-fitting or newer lesson: the old selection put
  every avoid-class lesson of its pool ahead of every other before the cut.
- The 120-lesson pool is now cut after ranking, not before, and staleness is
  checked only for the lessons shown.
- Old and new clients and daemons work in either pairing. An older daemon
  ignores the extra `project` parameter, and a newer daemon with an older
  client ranks by recency.
- The plugin's `hooks.json` is unchanged, so Codex before 0.164.0 does not
  ask for hook approval again; Codex 0.164.0 and later ask once in `/hooks`
  after any change to the plugin's files (#1875).
- Install and update need no new step. The new hook scripts reach clients
  with the next client update, and the config key has a default.
