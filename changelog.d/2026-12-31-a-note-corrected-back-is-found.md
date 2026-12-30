### Fixed (2026-12-31 — a note corrected there and back is found again)

- When you corrected a note and then corrected it back, or saved the old
  text again, search returned only the replaced copy, marked as
  superseded, although a current note said the same. `memory_search`,
  `memory_recall` and the Console's search now return the current note. A
  replaced note with no current note of the same text is still returned and
  marked, as before. Existing notes need no change.
