### Added (2027-01-02 — The server knows what the new releases change)
- When a newer release is out, the server now also reads the texts of the
  releases you do not have yet from GitHub and serves them to a signed-in
  reader on `GET /api/update`. This prepares the Console page that will show
  what an update brings; the Console does not show them yet. The request sends
  no login and nothing about you or your memory, and
  `updates.check_releases: false` turns it off with the rest of the check.
