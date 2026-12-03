### Fixed (2026-12-04 — two refusals name the right thing) [#2070]

- `document_ingest`: when the daemon cannot search a folder on the way to
  the file, the `document_unreadable` refusal now names that folder and says
  to make it readable and searchable, instead of telling you to make the
  file readable. With Docker, both this fix and the one for an unreadable
  file are now made on the host (`/documents` is a read-only mount of
  `~/.pseudolife-mcp/documents` by default), not on the container path. A
  path refused for another reason, such as a name too long for the
  filesystem, is no longer given a permission fix.
- Installer: the refusal for a machine that still holds a lite bank no longer
  tells you to run `pseudolife-mcp backup --data-dir`, which the native client
  refuses for a lite bank. It now says to back the stopped bank up with the
  pip release that still opens it (`pseudolife-mcp` 0.23.x in its own
  virtualenv), as "Move a lite bank to Docker" in the configuration guide
  shows (part of #2014).
