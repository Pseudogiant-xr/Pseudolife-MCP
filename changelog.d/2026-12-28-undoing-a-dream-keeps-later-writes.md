### Fixed (2026-12-28 — undoing a dream keeps what was written after it) [#2721]

- Undoing a dream (`memory_dream(action="rollback")`) no longer takes away or
  replaces a value, list member or parked alternative that you or an agent
  wrote after the dream, also when it is the same value the dream had written.
  The answer names each one it left alone and says why.
- An undo that is interrupted or meets a database error leaves each fact either
  as it was or fully undone. The answer then says `finished: false`, and undoing
  that dream again does the rest, or says `already_undone` when only the last
  answer was lost.
- A fact an undo puts back keeps its age: it no longer counts as confirmed at
  the moment of the undo.
- A dream and an undo, or two undos, no longer run at the same time. The one
  refused says what is running (`dream_in_progress` or `undo_in_progress`) and
  what to do. Ordinary writes and searches go on during an undo.
