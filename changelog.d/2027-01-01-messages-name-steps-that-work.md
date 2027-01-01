### Fixed (2027-01-01 — Messages and help texts name steps that work as printed)

- After a backup that found far fewer rows, the command offered as the way back
  only rehearsed the restore and left the bank as it was. It now restores, and
  a rehearsal says how to do the real one. (#2750)
- `doctor` and the client name the installer's option as each script spells it:
  `--client` for `ops/install.sh`, `-Client` for `ops\install.ps1`.
- `pseudolife-mcp import`, and a daemon that finds its bank held by another
  process, name `docker stop pseudolife-mcp-daemon`, which works in any folder.
- The help texts no longer describe the retired lite and pip tiers, and the
  Console no longer names deleted evaluation scripts.
