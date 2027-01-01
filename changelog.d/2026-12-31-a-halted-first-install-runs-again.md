### Fixed (2026-12-31 — a first install that stopped halfway can be run again on Docker 29)

- If an install stopped after Docker had created PostgreSQL's container but
  before it was started, every further run of the installer refused on
  Docker 29 and said that Docker could not report the container's state. It
  now starts the container and goes on. The same question failed for a
  PostgreSQL container without a health check (#2867).
