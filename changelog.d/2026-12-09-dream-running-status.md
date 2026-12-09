### Fixed (2026-12-09 — a running dream is visible, with its progress, in the status and the Console) [#2240]

- The dream status (`memory_dream(action="status")`, `GET /api/dream/status`
  and the `dream` block of `GET /api/overview`) now reports `running`: the
  dream in flight, what started it (`sweep`, `session_end`, `rest` for the
  Console or a REST client, `mcp` for an agent), when, its phase and its
  progress (memories pulled, extracted and done, claims written), or `null`
  when none runs. `last_run` says how the last dream since the daemon
  started ended (`finished`, `held`, `failed` or `abandoned`). The single
  flight keeps the record, so it is cleared however a run ends, a panic or
  a shutdown-dropped sweep pass included.
- A `run` refused because another dream holds the single flight keeps
  `skipped: "dream_in_progress"` and adds `running` and a `detail` sentence
  naming who started the running dream, where it has got to, and that its
  result shows as `last_run` when it finishes.
- The Console's Observatory says "Dreaming now" with who started the dream
  and its progress while one runs, disables "Run a dream now", re-reads the
  status every 10 seconds until the run ends and then shows how it ended.
  "A dream is due on the next sweep" now shows only when no dream runs, and
  the headline no longer says "consolidating" because a dream is merely due.
  A press that races into a running dream gets a plain warning naming it,
  not "The dream was skipped: dream in progress."
