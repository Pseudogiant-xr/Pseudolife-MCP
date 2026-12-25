### Fixed (2026-12-24 — the shipped GHCR overlay no longer tells you to start a retired daemon) [#2065]

- The comment in `docker-compose.ghcr.yml` gave commands that start `pseudolife-daemon:latest`, the Python daemon last published as 0.25.1. It now says that only `pseudolife-mcp update` applies the file and that the old image's line starts nothing by itself. The settings in the file are unchanged.
- The checkout's backup and restore scripts (`ops/backup.*`, `ops/restore.*`) said that the state volume holds "cortex snapshots". They now name what is there: the daemon's `config.yaml`, graph snapshots and any files from before schema v57. Only the words of one warning and one note change ([#2256]).
