### Fixed (2026-12-31 — Undo a failed or interrupted dream) [#2746]
- A failed dream no longer blocks every earlier undo. Undo the newest run first, then retry the older one by ID. Older failures warn if a change may have gone unrecorded.
- Each dream change and its undo record now save together. Undo also respects a list you emptied and a list entry you confirmed just after the dream added it.
