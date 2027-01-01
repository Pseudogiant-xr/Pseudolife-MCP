### Fixed (2027-01-01 — A first install runs the release's PostgreSQL image)

- The installers built PostgreSQL from the checkout, on a base image that moves
  with its publisher. They now pull the release's own image,
  `ghcr.io/pseudogiant-xr/pseudolife-pg:18-<version>`, the one every
  `pseudolife-mcp update` uses, and refuse when they cannot. So a bank starts on
  the same C library and text sorting it will meet after an update. (#2226)
- A rerun of the installer keeps the image that PostgreSQL's container runs.
  Before, it moved a PostgreSQL that an update had put on the release's image
  back to a local build. A PostgreSQL that an older installer built stays a
  local build, which a rerun can build again, until the next update. With the
  container removed (`docker compose down`), a rerun still uses a local build
  where there is one. An image or a `build:` of your own in
  `docker-compose.override.yml` stays yours.
