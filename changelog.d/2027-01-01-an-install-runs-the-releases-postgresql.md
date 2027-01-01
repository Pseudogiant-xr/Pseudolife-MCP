### Fixed (2027-01-01 — A first install runs the release's PostgreSQL image)

- The installers built PostgreSQL from the checkout, on a base image that moves
  with its publisher. They now pull the release's own image,
  `ghcr.io/pseudogiant-xr/pseudolife-pg:18-<version>`, the one every
  `pseudolife-mcp update` uses, and refuse when they cannot. So a bank starts on
  the same C library and text sorting it will meet after an update. (#2226)
- A rerun of the installer keeps the image PostgreSQL runs. Before, it moved a
  PostgreSQL that an update had put on the release's image back to a local
  build, also after `docker compose down`. A bank on a local build stays there
  until the next update, and an image or a `build:` of your own in
  `docker-compose.override.yml` stays yours.
