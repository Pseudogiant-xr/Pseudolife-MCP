### Fixed (2026-12-24 — a failed copy to the backup mirror no longer costs an older backup)

- `ops/backup.sh` and `ops/backup.ps1` removed older files from the mirror
  even when the new copy had broken off, for example on a full drive or a
  share that dropped out. The broken copy counted as the newest backup there,
  so a complete older one went. Both scripts now copy under a temporary name
  (`.part`), check the files, rename them with the dump last, and remove older
  backups only after that. A run that fails on the mirror removes no older
  backup there and says so; as before, it still exits 0.
- The mirror folder must allow renaming files. A share that only accepts new
  files now gets a warning on every run and no copy.
- A state archive that breaks off on its way out of the container is removed,
  or keeps the ending `.part` until it can be. Before, both scripts took it
  for an archive.
- A broken copy that an earlier version left on a mirror keeps its name until
  the rotation reaches it. When a run fails, the warning names the newest dump
  on the mirror with its size.
- A mirror that is the backup folder itself is skipped with a warning.
  Before, `ops/backup.sh` applied `--mirror-keep` to that folder.
- `ops/backup.ps1` never removed older backups from a mirror folder with `[`
  and `]` in its path. It now applies `-MirrorKeep` and `-KeepDays` there too.
