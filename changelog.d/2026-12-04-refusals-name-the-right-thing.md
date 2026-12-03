### Fixed (2026-12-04 — two refusals name the right thing) [#2070]

- `document_ingest`: when the daemon cannot search a folder on the way to
  the file, the `document_unreadable` refusal now names that folder and says
  to make it readable and searchable (`chmod a+rx` with Docker on Linux),
  instead of telling you to make the file readable. A file the daemon cannot
  read keeps its own wording.
- Installer: the refusal for a machine that still holds a lite bank no longer
  tells you to run `pseudolife-mcp backup --data-dir`, which the native client
  refuses for a lite bank. It now says to back the stopped bank up with the
  pip release that still opens it (`pseudolife-mcp` 0.23.x in its own
  virtualenv), as "Move a lite bank to Docker" in the configuration guide
  shows (part of #2014).
