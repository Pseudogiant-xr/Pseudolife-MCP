### Fixed (2026-12-31 — Keep separate documents with the same filename)
- `document_ingest` now replaces only the text stored for the same resolved server path and source label. Editing or shortening a file replaces the whole previous revision. The answer reports how many chunks it replaced and warns when an empty read or older chunks without a known path leave earlier text searchable.
