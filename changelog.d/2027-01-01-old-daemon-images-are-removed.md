### Fixed (2027-01-01 — updates no longer leave one daemon image per release behind)

- `pseudolife-mcp update` removed the daemon's old rollback tags, but the
  release's own tag still kept each old image on the disk. When the last
  rollback tag of an image goes, the update now removes that release tag too,
  unless a container uses the image or it has another name. It does so only
  once the new daemon is healthy; before, an update whose daemon then failed
  had already removed older rollback images. An update that first imports a
  bank of the retired Python daemon still removes rollback tags earlier.
  Images whose rollback tag an earlier update removed stay; the
  disk-retention guide shows how to list and remove them (#2887).
