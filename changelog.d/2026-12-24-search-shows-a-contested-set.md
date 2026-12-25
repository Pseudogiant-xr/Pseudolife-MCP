### Fixed (2026-12-24 — a search shows a disputed list as disputed) [#2278]

- A fact that holds several values was always served by `memory_search` as
  settled, even while another value waited for a decision; only
  `memory_fact_get` showed the dispute. The search entry now says
  `contested: true`, names the waiting value and its origin, and gives the
  calls that add or discard it.
