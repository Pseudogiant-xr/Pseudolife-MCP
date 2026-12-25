### Fixed (2026-12-24 — Merging two entities keeps what their shared links rest on) [#2280]

- When two entities that both link to the same thing are merged, the remaining link now keeps the sources of both, the stronger origin and the higher confidence. Before, the sources of one were dropped, so forgetting a single note could remove a link that another note still supported.
- When a dream found both links and only one has a recorded source, forgetting a note does not remove the merged link, as was true of the other link before the merge. The merge history (`merge_decisions`) names the notes that were recorded.
