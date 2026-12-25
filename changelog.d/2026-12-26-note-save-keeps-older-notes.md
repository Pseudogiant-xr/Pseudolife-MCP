### Fixed (2026-12-26 — a note that cannot be saved removes no older note)

- When a new note cannot be saved, no older note is removed to make room for
  it.
- A note with text that PostgreSQL cannot store is refused before it is saved,
  with a message that says what to change. `memory_store`, `memory_supersede`,
  `memory_consolidate`, `POST /api/supersede` and `POST /api/consolidate` name
  the code `unstorable_text`.
