### Fixed (2026-12-31 — Keep the Facts page readable after a malformed request)
- The Console API now rejects non-text names with HTTP 400 and identifies the field to correct. A number in place of a fact name could make the whole Facts page fail until the daemon restarted. Fact, graph and curation writes now check names before changing the bank. Episode writes also check the title when they use it.
- To forget all facts for an entity, omit the attribute. An explicit `null` now returns 400 and leaves the facts in place.
