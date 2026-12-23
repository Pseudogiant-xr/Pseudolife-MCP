### Fixed (2026-12-24 — the clean-up tool looks once more before it deletes a cache folder, and keeps what it had to leave aside) [#2573]

- `ops/prune_worktrees.py` deleted a folder under a cache root, and the cache of `--mine`, without a last look, so a file copied in after the check went with it. Both are now compared with what the checks saw, as cargo targets are: on any difference the folder is put back and kept, and the output names the difference.
- A copy into an idle cache or cargo target restarts the waiting period, also when the copied files keep their old times, and so does a folder that was put back. Before, the next run could delete what this one had kept.
- When the tool cannot put a folder back, or stops in the middle of a delete, the folder stays beside its old place as `.<name>.retention-<pid>-<time>`. A later sweep took one in a cache root for an idle cache and deleted it. It is now only listed, with the name it had, and a cache folder or cargo target that holds one, at any depth, is kept.
- A cargo target whose build notes cannot be read for a moment, just before the delete, is kept and reported as skipped. Before, nothing or only a part was deleted, and the output and the ledger said the target was removed.
- Ctrl-C during the last look puts the folder back under its own name.
