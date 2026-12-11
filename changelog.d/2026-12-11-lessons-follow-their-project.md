### Fixed (2026-12-11 — session-start lessons follow the project they were learned in) [#2269]
- The "Lessons from past work" block at session start now shows a lesson in
  the project it was learned in even when its text never names the project.
  Until now the briefing chose lessons only by how closely their text matched
  the session's project name, so a lesson such as "Pin the interpreter before
  recording goldens." could miss the 0.45 floor and never be shown in its own
  project.
- Schema v62 adds `client_sessions.project`. When an authorized session-start
  hook registers a session, the daemon stores the project name the hook sent
  (#1515), case-folded so that `Widget-Tool` and `widget-tool` are one
  project. It keeps the first name a session sent. The name is never a path,
  is never logged, is not shown in the Console, and is not exported.
  Clients that send no project store none, and a session registered before
  v62 stores the name the next time its hook registers it.
- A lesson whose `episode:` provenance reaches a session registered with the
  current session's project is shown in that project whatever its score.
  Every other lesson, including one from another project, is shown only if
  it reaches `memory.lessons.briefing_min_score` as before. Being one of the
  project's own lessons decides whether a lesson is shown, not how it ranks:
  lessons still rank by how well they fit the project name, so a project's
  own lesson below the floor can still lose its place to a better-fitting
  lesson. A lesson learned in a sub-episode whose session ended with nothing
  stored loses the link and falls back to its score.
- Known limits, where the link falls back to the score rather than showing
  a lesson in a project it did not come from:
  - The link works today for Claude Code sessions. Codex and Desktop
    sessions are linked only when the agent passes its episode handle to
    `memory_outcome`; otherwise the outcome lands on the shim's own session,
    which has no project (#2288). Their lessons rank exactly as before.
  - A lesson a dream learned from a batch of outcomes counts as a project's
    only when every outcome in the batch came from that project, so when
    sessions in several projects feed one dream, the link mostly helps
    lessons learned from a single outcome. An outcome recorded with no
    episode counts as from an unknown project, and so does every batch
    lesson learned before this release: those keep the score rule.
  - Two repositories with the same name count as one project.
- Without a project name the briefing shows the most recently confirmed
  lessons, as before. If the project name is known but cannot be embedded,
  the project's own lessons come first, newest first.
- The daemon migrates the bank to v62 on start (one nullable column and a
  partial index). An older daemon refuses a v62 bank, as with every schema
  bump. Install and update need no new step, and the plugin's hook scripts
  and `hooks.json` are unchanged.
