### Fixed (2026-12-24 — text PostgreSQL cannot store is refused with what to change)

- A fact, list item, world fact or session title with text that PostgreSQL
  cannot store is refused before it is saved, with a message that says what to
  change. The tools and `POST /api/facts/set` name the code `unstorable_text`.
- `POST /api/facts/set` answers `400` to `null` or an object in place of text,
  and to a confidence its column cannot hold. `0`, `false`, `0.0` and `[]` are
  taken as before.
- The dream's result now counts claims it could not store, with the field, and
  the note's id when it is known (`claims_not_stored`, `not_stored`).
