### Fixed (2026-12-26 — The deep dream merges only what is the same name)

- **An apply merges two entities without a verdict only when their names are
  one name in two spellings.** Letter case, quotation marks around the whole
  name and which separator joins two words make no difference (single
  quotation marks count when the name ends in a digit). Every other
  sign (`+`, `#`, `&`), every letter of every script, the word order and a
  separator between two digits now count, so `C` and `C++`, `Müller GmbH`
  and `Möller GmbH`, or `東京 2024` and `大阪 2024` stay two entities.
- **Pairs that share their words but not their name go to the review queue**,
  once, with the reason `same-words`. `PR #2411` and `pr-2411` are such a
  pair, because `#` is a sign. A pair a merge veto refuses, such as two
  versions, just stays two entities. The merge judge does not accept a
  `same-words` row on its own; a pair that was already queued for another
  reason keeps that reason and its rules.
- **The deep dream never merges a pair that was dismissed or rejected.**
- **The junk delete counts links and facts again as it deletes**, and leaves
  an entity with an alias alone, because an alias is what a merge leaves of
  the entity it took in.
- `memory.deep_dream.auto_apply_safe` keeps its meaning and its default.
