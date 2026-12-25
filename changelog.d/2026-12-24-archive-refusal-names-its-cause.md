### Fixed (2026-12-24 — A refused client archive says what is wrong with it) [#1633]

- When the client refused a release archive, one sentence listed four possible
  causes and no next step. The refusal now names the one it found, such as a
  link and its target, a file that does not belong there, or an entry over the
  limit with its size and the limit in bytes. It also says where the archive
  came from, what the archive of that release must hold, and what to do when
  you built it yourself or when it is a published one. What is accepted has not
  changed.
