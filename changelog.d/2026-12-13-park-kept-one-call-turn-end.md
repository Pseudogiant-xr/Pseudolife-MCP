### Changed (2026-12-13 — a status keeps your park, and one receive ends a parked turn) [#2393]

- A `memory_agents` update with a status and no park fields now keeps a
  standing park (other than `done`) instead of clearing it, with its set
  time and expiry unchanged, and says so in a `park_kept` line. Such a park
  ends when you send `park_reason` empty (null over HTTP), park again, or it
  expires (12 hours unless set, at most 7 days), so once what you waited for
  has come, clear it or park again. A `done` park is kept too while the
  status itself says done (`done`, `completed`, `finished` and the like)
  and the update brings no new task; any other status after a `done` park
  still clears it, with the same `warning` and `cleared_park` as before. The
  board audit's park-clear counts change meaning with this: a status no
  longer ends a waiting park. While such a park stands, the board decides
  mail to the session as for any waiting park, so mail the park does not
  ask for can be decided `withheld` (the sender's receipt names the park's
  need) where it would not be for an unparked session, and a Codex
  thread's adapter does not push withheld mail; `memory_message receive`
  still returns it.
- The Stop hook's park gate no longer asks a parked session to re-park after
  mail rang it: once a `memory_message receive` with `ack: true` has
  returned and acknowledged that mail, the turn ends with the park as it
  stands, so a parked turn end takes one board call. An `ack` of mail that
  no receive on the session's board address returned does not count (a
  receive by a Claude Code subagent on its parent's address, or by a Codex
  thread's adapter, does). When the mail can no longer be received, park
  again or refine the park to end the turn.
