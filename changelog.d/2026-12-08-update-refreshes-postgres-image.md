### Fixed (2026-12-08 — `pseudolife-mcp update` now delivers each release's PostgreSQL image) [#2224]

- **Each release's Compose files name its own PostgreSQL image,
  `pseudolife-pg:18-<version>`**, instead of the floating `pseudolife-pg:18`,
  so release-mode `pseudolife-mcp update` recreates PostgreSQL once per
  release on that release's image, through the existing backup, rollback
  tag, health wait and restore. Before, the unchanged image name made the
  step report PostgreSQL current, and a host kept whichever image it first
  pulled, missing every OS-package fix since. The GHCR overlay names the
  image literally (the version cut moves it, and
  `rust/ci/release_version.py` checks it): update renders the files an
  earlier update used under the new release's environment, where a variable
  would stop them matching the running container. The stack-manager file
  names it literally too, so a manager's stale `PSEUDOLIFE_IMAGE_TAG` never
  moves a bank back, and a stack redeployed from a new release's file now
  recreates PostgreSQL (back the bank up first). Each move keeps the previous
  PostgreSQL image under its rollback tag, and nothing prunes those yet
  (#2228), so a host gains one PostgreSQL image per release until then.
- **Update never moves a bank onto other collation libraries.** Before the
  backup, it compares the pulled image's OS release, C library, ICU library
  and PostgreSQL major with the running server's. A bank's text indexes are
  sorted by those collations, so on any difference, or a probe it cannot
  read, PostgreSQL keeps its current container with one line saying why, and
  the daemon update goes on. This leaves a host whose cluster was built on
  Debian 13 (glibc 2.41, from the installer's floating base since
  8 December 2026) on its own image instead of moving it to the Debian 12
  release image. The `vector` extension keeps its installed version, and
  update runs no `ALTER EXTENSION`, so a restore onto the previous image
  still matches it.
- **The release workflow refuses a PostgreSQL image on other collation
  libraries.** It pushes the image by digest, checks it and the previous
  release's against `ops/pg-image-identity.json` (Debian 12, glibc 2.36,
  ICU 72, PostgreSQL 18) with the same probe
  (`rust/ci/pg_image_identity.py`), and only then tags it, so a refused
  image never carries a release's name. Moving banks to another line is the
  migration in #2225.
