### Fixed (2026-12-28 — a first install does not stop where the user cannot see why)

- A rerun that may not read `ops/.env` says who owns the file and which account
  runs the installer here. Before, it asked you to restore the original file
  (#2733).
- The install works on a system that lets no program run from `/tmp`: the
  downloaded client is unpacked and tried under the home folder then. The message
  about glibc now appears only when glibc is the cause (#2734).
- The first download of the local models says how large each file is and how
  far it is (#2735).
- The remote-bank guide says how to apply the compose override for a LAN
  address: run the installer again (#2735).
