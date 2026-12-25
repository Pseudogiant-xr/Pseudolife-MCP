### Fixed (2026-12-24 — A note stored after an import no longer takes the number of an old one) [#2379]

- After `pseudolife-mcp import`, a new note could get the number of an older,
  deleted note that a lesson or fact still names as its source. Forgetting the
  new note could then retire a lesson or fact it had nothing to do with. The
  import now numbers new notes after every id the imported lessons, facts,
  dated events and retired records still name. A bank imported
  with an earlier client is not changed.
