### Fixed (2026-12-24 — the clean-up tool deletes only what its checks saw) [#2573]

- `ops/prune_worktrees.py` could still delete a file that was copied into a cache folder or cargo target while its last look or the delete itself was running. The delete now works through the list the checks made and takes a file only if it is on that list and unchanged. Anything else stays under the folder's own name, and the output says what stayed and where.
- On Windows, a folder that is swapped for a junction while the delete runs is no longer followed.
