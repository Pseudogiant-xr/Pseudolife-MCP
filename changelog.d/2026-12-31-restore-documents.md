### Fixed (2026-12-31 — Restore warns about documents still in an old state archive) [#2666]
- Both checkout restore scripts now warn when the restored state includes
  a ChromaDB store and the bank has no completed import marker. The restore
  continues. The guide explains how to recover the documents from the
  original backup pair.
