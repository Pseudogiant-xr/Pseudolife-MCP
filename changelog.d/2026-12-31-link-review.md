### Fixed (2026-12-31 — A failed link review no longer leaves half a decision) [#2608]
- Accepting a link now saves the link and settles its proposal together. Rejecting a proposal and marking a pair as related also commit each decision in one step.
- A batch reports an error beside the affected proposal id and keeps the results for the other ids.
