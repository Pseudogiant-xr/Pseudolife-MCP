### Fixed (2027-01-01 — Messages and help texts name steps that work as printed)

- After a backup that found far fewer rows, the command offered as the way back
  only rehearsed the restore and left the bank as it was, without saying so. The
  message now says that it is a rehearsal, and what to check first when dumps of
  several databases share the folder. (#2750)
- `doctor` and the client, when a login is missing, name `pseudolife-mcp invite`
  and `pseudolife-mcp connect`, which also work on a computer that only uses a
  bank elsewhere. They named the installer with an option that one of its two
  scripts does not take.
- `pseudolife-mcp import`, and a daemon that finds its bank held by another
  process, name `docker stop pseudolife-mcp-daemon`, which works in any folder.
- The help texts no longer describe the retired lite and pip tiers, and the
  Console no longer names deleted evaluation scripts.
