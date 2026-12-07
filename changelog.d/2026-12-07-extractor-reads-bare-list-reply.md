### Fixed (2026-12-07 — a dream extractor reply that is a bare JSON list is read, not dropped)

- The dream's claims, events and relations passes now accept a model reply
  whose outermost JSON value is a list of items, such as
  `[{"description": ...}, {"description": ...}]` where the events prompt
  asked for `{"events": [...]}`. The daemon used to cut the reply from its
  first `{` to its last `}`, so a list of two or more items failed with
  `Extra data` (`events pass failed: Extra data: line 7 column 4 ...` for a
  pretty-printed list, skipping that cycle's events; on the claims pass the
  same reply could stall the dream on one batch), and a list of one item
  silently gave nothing.
- Every reply that gave claims, events or relations before gives the same
  ones: an object carrying the pass's key (`claims` or `events` for the
  claims pass) is still used first. A list is read only when it is the
  reply's outermost value, none of its items carries that key, and the pass
  gets at least one claim, event or relation from it; any other reply keeps
  its old result or error message, so a list of something else still fails
  the pass as before (the claims pass holding its batch for a retry)
  instead of succeeding with nothing.
