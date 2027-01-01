### Fixed (2027-01-01 — Undoing a dream keeps a value you set later) [#2784]
- Undoing a dream that had turned a single value into a list no longer replaces a single value set after it. This could happen only on a bank that the retired Python daemon had written.
