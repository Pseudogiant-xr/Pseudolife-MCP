### Fixed (2026-12-10 — a dream run refused because one is already running answers at once and leaves the running dream's extractor record alone) [#2242]

- A `run` refused with `skipped: "dream_in_progress"` (the Console's "Run a
  dream now", `memory_dream(action="run")`, `POST /api/dream/run`, a sweep or
  a session-end dream) now answers at once. Before, it first built its own
  extractor, which with `extractor_mode` `auto` and a fallback probes the
  primary's `/health` (up to two tries, two seconds apart), and recorded that
  choice as the dream status's `last_dream_extractor`, so the status could
  name the refused call's extractor and time instead of the running dream's.
  The single flight is now taken before the extractor is built.
- The refused reply no longer carries `extractor`: the refused call chooses
  none, so the reply is exactly `skipped`, `pulled`, `claims`, `running` and
  `detail`. A run that does dream still ends its reply with `extractor`.
- While a dream's extractor is being built, the dream status already shows
  it as running, in phase `pull` ("pulling the backlog"), for the seconds a
  primary probe can take. Settings no extractor can be built from
  (`extractor_mode` `fallback` with no fallback endpoint) are still answered
  with their `error` before the flight is taken, so such a run never shows
  as running and never refuses another, and `last_run` stays as it was.
