### Fixed (2026-12-24 — conductor-watch sends its quiet line again once a `done` park has lapsed) [#2403]

- A session that had parked `done` got no quiet line from
  `pseudolife-mcp conductor-watch` any more, even after that park had lapsed
  (12 hours by default) and the board counted the session as unparked. The
  watcher now reads the park's end as the board does. A `done` park that still
  stands keeps it silent, as before.
