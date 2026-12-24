### Fixed (2026-12-24 — every memory tool takes the session handle) [#2437]

- The session start tells an agent to pass `episode="<handle>"` to the memory
  tools, but `memory_search`, `memory_lesson_search`, `memory_agents` and most
  others refused it, and `memory_search` suggested `episodes`, a filter that
  hides results. Every tool now takes the handle. The event a search, recall
  or lesson search logs and the note a correction writes belong to the episode
  it names. A set member or a world fact is stamped with that episode's
  session, unless the client sends a session header, which still outranks it,
  as for `memory_fact_set`. The other tools ignore the handle, with the
  exception below. A misspelled handle such as `episode_id` is still refused,
  and the refusal now names `episode`.
- **Leave the handle out of `memory_forget` and
  `memory_consolidation_candidates`:** there `episode` selects the notes to
  act on, as before.
- After a compaction inside a sub-task the session start handed out the
  sub-task's id, which no tool could match to a session. It now always hands
  out the session's.
