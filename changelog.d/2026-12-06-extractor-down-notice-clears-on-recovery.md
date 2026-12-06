### Fixed (2026-12-06 — the extractor-down notice clears when the primary answers again)

- The "dream primary extractor down" notice used to stay up until a dream
  ran on the primary, so a primary that came back between dreams kept
  being reported down at session start, in the briefing and in
  `memory_dream(action="status")`. A healthy answer from the primary's
  health check now closes the stall: always while the fallback is serving,
  and for a stall that stops dreams only when no pass is due, the stall
  names the primary's URL, and its cause is one the check disproves (one
  the primary's own probe recorded, or the extract call not reaching the
  endpoint: a refused connection, a host that does not resolve, or a
  timeout or unreachable endpoint while connecting). A timeout or reset
  after connecting (a whole-request timeout counts as one), what the
  endpoint answered (a model it does not serve, an error, a reply that is
  not one, a refused key) and any stall the overdue rule opened, until a
  later pass records its own cause, wait for the next dream. A close by the check shows only that the primary answers
  its health check, not that an extraction works. The dream result's
  `extractor_error` gains `connected: true` for a transport failure after
  connecting.
- The check is the one `memory_dream(action="status")` already makes
  beside a fallback; without a fallback the sweep makes one check per tick
  (3 s per request, up to two requests) while such a stall is open and no
  pass is due. Session start never checks. A failed check neither opens
  nor closes a stall, an answer to a check that began before the latest
  failure is ignored, no check closes a stall while a dream pass runs (so
  while one runs the status can show `primary_healthy: true` beside the
  open stall), and a memory stored or reinstated after the status began
  reading whether a pass is due counts as a pass due. An incident that closes while its first notice is
  on the way still gets its recovery notice. The check sends
  no API key, so a primary that needs one even for `/health` is closed only
  by its next dream.
- The closed record (`last_stall`) gains `recovered_by`: `"dream"` or
  `"probe"`. A probe close leaves `last_success_at` at the last dream, and
  its board notice, owed only for an announced incident and sent once,
  says the primary "answers its health check again ...; no dream has run
  on it yet". A dream's close keeps "Dream extraction recovered at ...".
