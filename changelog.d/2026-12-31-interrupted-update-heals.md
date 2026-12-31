### Fixed (2026-12-31 — an interrupted update puts itself right on the next run)

- An update that was cut short (Ctrl+C, a closed window, a power cut) while it replaced the server could leave the server down, and every later `pseudolife-mcp update` refused and named rollback commands that nobody had seen (#2740). Now you run `pseudolife-mcp update` again: it brings the previous server back and starts over, or checks the new server and finishes the update, and says which. The bank and the backup are not touched.
- If the new server stays unhealthy, the run prints the full commands that bring the previous one back.
- An update that was cut short while it updated this computer's apps, or whose apps' step failed, was taken for a finished one. The next run now finishes it.
- `pseudolife-mcp update --check` and `pseudolife-mcp doctor` say when an unfinished update waits. For such a repair the scheduled update starts a server that is down, but never stops one that runs; it leaves that to `pseudolife-mcp update`.
- This works from this release on. If the update to this release is itself interrupted and the next `pseudolife-mcp update` refuses, run the installer again.
