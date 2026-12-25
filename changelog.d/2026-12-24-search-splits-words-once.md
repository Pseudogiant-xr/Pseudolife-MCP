### Performance (2026-12-24 — Searching a large memory is faster) [#2559]

- `memory_search`, `memory_recall` and the Console's search no longer split every stored note into words again each time. The daemon works out a note's words once, when a search first needs them, and keeps them with the note while it runs. Results, their order and their scores are the same as before. The difference grows with the number of notes, and several searches at once wait less for each other.
