### Fixed (2026-12-31 — Project mail reaches peers who capitalise the name differently) [#2574]
- The board now matches the whole project name without regard to letter case when sending to `project:<name>`, just as it does when listing peers. To retry a send with the same request ID, keep the original spelling.
