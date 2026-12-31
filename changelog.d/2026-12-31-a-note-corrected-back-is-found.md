### Fixed (2026-12-31 — a note corrected there and back is found again)

- When you corrected a note and then corrected it back, or saved the old
  text again, search returned only the replaced copy, marked as
  superseded, although a current note said the same. `memory_search`,
  `memory_recall` and the Console's search now return the current note
  when they find the text by meaning, by its words or by the timeline. The
  replaced copy can still appear, marked, when a filter leaves the current
  note out, when its entity slots match and the search by meaning did not
  find the text, or as a neighbour of a hit.
  Existing notes need no change.
