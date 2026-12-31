### Fixed (2026-12-31 — Merging entities keeps a stated link even when its twin was removed) [#2607]
- When one copy of a link was removed, a live user or action link survives the merge. A live link marked `agent` yields to the removal. The result is the same whichever name the merge keeps.
