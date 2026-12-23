### Fixed (2026-12-24 — opening the Console no longer makes agents wait on a bank with many lessons) [#2549]

- Opening the Console's Overview or Lessons page made every search and save wait until the page was built, and that took longer the more lessons the bank held (about 3 seconds with 5,400 of them). The daemon now looks up all the names on a page at once, does so only for the lessons on that page, and lets searches and saves through meanwhile. The Overview only counts the lessons. What the pages show is unchanged.
