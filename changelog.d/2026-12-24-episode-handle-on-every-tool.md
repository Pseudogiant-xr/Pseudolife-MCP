### Fixed (2026-12-24 — every memory tool takes the session handle) [#2437]

- The session start tells an agent to pass `episode="<handle>"` to the memory
  tools, but `memory_search`, `memory_lesson_search`, `memory_agents` and most
  others refused it, and `memory_search` suggested `episodes`, a filter that
  hides results. Every tool now takes the handle. Searches, recalls,
  corrections, set members and world facts are recorded under the session it
  names; the other tools ignore it. A misspelled handle such as `episode_id`
  is still refused, and the refusal now names `episode`.
