### Fixed (2026-12-24 — A merge or junk decision that fails is no longer recorded as accepted) [#2289]

- Accepting a merge or a junk entity in the Console or through `memory_graph_review` now happens completely or not at all. If it fails part way, or the daemon stops in the middle, nothing is recorded, the proposal stays in the queue and you can accept it again. Before, the history could say "accepted" for a merge that never happened, and a retry added a second record.
- The deep dream's own removal of junk entities follows the same rule, so an entity is never removed without a record of why.
