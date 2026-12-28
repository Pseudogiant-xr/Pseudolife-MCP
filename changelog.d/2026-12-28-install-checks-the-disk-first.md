### Fixed (2026-12-28 — a first install does not fill the disk)

- The installers check Docker's free disk before they pull or build an image.
  Where the chosen extractor mode needs more, they stop with both numbers and
  name the modes that need less. Before, the default mode could fill the disk
  and fail part way (#2732).
- Building the local extractor (`sidecar`) takes 5.3 GB less disk: its model
  is no longer stored a second time in the build cache. A machine that has
  this extractor already keeps its image: neither the installer nor
  `pseudolife-mcp update` builds it again (#2732).
