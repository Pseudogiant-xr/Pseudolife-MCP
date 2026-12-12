### Changed (2026-12-13 — a status keeps your park, and one receive ends a parked turn) [#2393]

- A `memory_agents` update with a status and no park fields now keeps a
  standing park instead of clearing it, with its set time and expiry
  unchanged; the result says so in `park_kept` instead of the old
  `warning` and `cleared_park`. To end a park, send `park_reason` empty
  (null over HTTP), park again, or let it expire (12 hours unless set, at
  most 7 days). A caller that relied on a status to clear its park sends
  `park_reason: ""` with it.
- The Stop hook's park gate no longer asks a parked session to re-park after
  mail rang it: once a `memory_message receive` with `ack: true` has
  returned and acknowledged that mail, the turn ends with the park as it
  stands, so a parked turn end takes one board call. An `ack` of mail no
  receive returned does not count.
