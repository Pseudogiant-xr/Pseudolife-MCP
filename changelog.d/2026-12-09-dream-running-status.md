### Fixed (2026-12-09 — a running dream is visible, with its progress, in the status and the Console) [#2240]

- The dream status (`memory_dream(action="status")`, `GET /api/dream/status`
  and the `dream` block of `GET /api/overview`) now reports `running`: the
  dream in flight, what started it (`sweep`, `session_end`, `rest` for the
  Console or a REST client, `mcp` for an agent), when, its phase and its
  progress (memories pulled, extracted and done, claims handled), or `null`
  when none runs. `last_run` says how the last dream since the daemon
  started ended (`finished`, `held`, `failed` or `abandoned`) and its
  cause in words when it has one (`detail`). The single
  flight keeps the record, so it is cleared however a run ends, a panic or
  a shutdown-dropped sweep pass included.
- A `run` refused because another dream holds the single flight keeps
  `skipped: "dream_in_progress"` and adds `running` and a `detail` sentence
  naming who started the running dream, where it has got to, that its
  result shows as `last_run` when it finishes, and that the refused request
  was not queued.
- The Console's Observatory says "Dreaming now" with who started the dream
  and its progress while one runs and disables "Run a dream now". While the
  page is visible it re-reads the dream status alone, not the whole
  overview, every 10 seconds during a run (every 30 seconds otherwise, so
  it notices one starting), and then shows how the run ended and why.
  "A dream is due on the next sweep" now shows only when no dream runs, and
  the headline no longer says "consolidating" because a dream is merely due
  or "dreaming on the fallback" when no dream runs.
  A press that races into a running dream gets a plain warning naming it,
  not "The dream was skipped: dream in progress."
