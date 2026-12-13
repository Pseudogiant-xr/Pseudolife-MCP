### Changed (2026-12-13 — a status keeps your park, and one receive ends a parked turn) [#2393]

- A `memory_agents` update with a status and no park fields now keeps a
  live park, `done` included, instead of clearing it, with its set time and
  expiry unchanged, and says so in a `park_kept` line: no status text ends
  a park. A live park ends when you send `park_reason` empty (null over
  HTTP), park again, send a `task` other than the stored one (with or
  without a status), or it expires (12 hours after it was set unless you
  gave `park_expires`, at most 7 days; parking again over a live park keeps
  its expiry). So once what you waited for has come, clear it or park
  again, and when you resume work after a `done` park, clear it or send
  your new task, as its `park_kept` line says: otherwise the board shows
  you `done` until it expires. A new task that clears a park returns the
  same `warning` and `cleared_park` a status used to. The board audit's
  park-clear counts change meaning with this: a status no longer ends a
  park. While a kept park stands, the board decides mail to the session as
  for that park: for a waiting park, mail the park does not ask for can be
  decided `withheld` (the sender's receipt names the park's need), and a
  Codex thread's adapter does not push withheld mail; for a `done` park,
  mail that does not reopen it is decided `not_needed` (`parked_done`).
  `memory_message receive` still returns either.
- The Stop hook's park gate no longer asks a parked session to re-park after
  mail rang it: once a `memory_message receive` with `ack: true` has
  returned and acknowledged that mail, the turn ends with the park as it
  stands, so a parked turn end takes one board call. An `ack` of mail that
  no receive on the session's board address returned does not count (a
  receive by a Claude Code subagent on its parent's address, or by a Codex
  thread's adapter, does). When the mail can no longer be received, park
  again or refine the park to end the turn.
