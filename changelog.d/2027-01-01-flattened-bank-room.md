### Fixed (2027-01-01 — Leave room for notes when flattening a bank) [#2850]
- `migrate-flat` now gives retired bands at least 10,000 places, preserves larger totals and fits every existing note. It reports the count and limit and warns when the bank is full. An already flat bank that fits its limit keeps it.
