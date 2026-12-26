### Fixed (2026-12-26 — The deep dream's `same-words` queue grows in steps)

- **An apply files at most 20 new `same-words` pairs per set of words.** Many
  names that share only a year or `API` no longer fill the review queue in one
  pass. The dry run lists the pairs the next apply takes up, later applies take
  up the rest, and the orphan sweep leaves the entities of a waiting pair alone.
- **An apply merges no spelling of a name while two spellings of it are told
  apart**, also when one is typed with a combined accent and the other with
  a separate one, or when one of the two entities is gone since.
- The junk judge leaves an entity with an alias alone.
