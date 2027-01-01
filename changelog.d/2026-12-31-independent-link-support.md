### Fixed (2026-12-31 — Forgetting a note keeps links stated independently) [#2609]
- A link stated without a recorded note now survives forgetting a note that also supports it, even after merging names. The bank keeps the recorded sources alongside that independent support.
- Schema v63 adds a flag on links. Older links with recorded notes keep the previous forgetting rule because the upgrade cannot reconstruct earlier support.
