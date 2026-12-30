### Performance (2026-12-30 — Fewer delays during a dream) [#2553]
- Searches and saves used to wait while a dream checked the database once for each ended session that had reported an outcome. The dream now checks those sessions in one query.
