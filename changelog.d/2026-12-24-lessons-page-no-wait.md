### Fixed (2026-12-24 — opening the Console no longer makes agents wait on a bank with many lessons) [#2549]

- Opening the Console's Overview or Lessons page made every search and save wait until the page was built, and that took longer the more lessons the bank held (about 3 seconds with 5,400 of them). The daemon now looks up the names of one page in a single query, only for the lessons on that page, and no longer holds its write lock while it does. What the pages show is unchanged.
- The Overview, and the dream's check whether a pass is due, also ran one query for every ended session that had logged an outcome, with the same lock held. They now read the outcomes once.
