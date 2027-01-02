---
description: Check the Pseudolife-MCP memory daemon and report bank health
---
Report the state of the Pseudolife memory stack:

`memory_stats` needs the core tool tier and `memory_dream` the full one:
if your client does not list them, call `memory_toolset(action="expand")`
(one tier per call) until it reports `current: "full"`, then rediscover
tools.

1. Find out whether the daemon answers. Call `memory_stats()`: an answer
   means that it is running, on whichever computer the bank is. If the call
   fails or the tool is missing, run `pseudolife-mcp doctor`. Read its
   `daemon_status`, not `ok` or the exit status, which cover other faults too:
   - `ok`: the daemon is running. Report `error` and `recovery`, if they are
     there, as the reason why this session does not reach it.
   - `unreachable`: nothing answered at the address that doctor tried. That
     does not show that the daemon is down, because the bank may be on
     another computer. Run `docker ps -a --filter name=pseudolife-mcp`.
     If it lists a stopped `pseudolife-mcp-daemon`, and
     `PSEUDOLIFE_MCP_DAEMON_URL` (see step 4) names no other computer, report
     that the daemon is down and how to start it:
     `docker start pseudolife-mcp-postgres pseudolife-mcp-daemon`, adding
     `pseudolife-mcp-extractor` when that container exists (the extractor
     sidecar). Otherwise report that the daemon did not answer, and that the
     user should check it on the computer that runs the bank, and the
     connection to that computer. After a move of the bank, leave the old
     containers stopped
     (install guide: https://github.com/Pseudogiant-xr/Pseudolife-MCP#quickstart).
   - anything else: report it with `error` and `recovery`.

   If there is no `pseudolife-mcp` command either, try the fetch of step 4:
   an answer shows that the daemon runs, but no answer does not show that it
   is down. Where the daemon cannot be reached, stop after this step.
2. Call `memory_stats()` and summarize: `total_memories`, store occupancy
   as a capacity meter (`bands[0].size` / `capacity` under the default
   flat preset — multi-band presets get a per-band table instead), the
   `preset`, and capacity pressure. A non-null `capacity_warning` means
   the store is within 20% of the point where every new memory
   permanently deletes an old one: lead the report with its `message`.
   `true_drops_total` counts those deletions all-time (`last_true_drop`
   names the most recent; `true_drops` counts only since the daemon
   started) — flag any non-zero. Then the reference bank (`reference_bank_size` /
   `reference_document_count`), and `communities`. Flag
   `weights_reset: true` if present — it means the store's counters
   restarted fresh. If `read_audit` is present, note its
   `entries.never_read_pct` as a coverage signal — the old-and-unread
   tail, not the young entries that are expected to be unread yet.
3. Call `memory_dream(action="status")` for consolidation state: `backlog`,
   `idle_seconds`, `would_fire`, `running` (a dream in flight, with its
   trigger, phase and progress; null when idle), `last_run`, and any
   pending outcome inference.
   `backlog` is what is still pending; `dream_cursor` is display metadata
   only and does not mark what has been consolidated. Fact/lesson counts
   and dream timing live here and in the Console, not in `memory_stats()`.
4. Fetch `/health` from the address that this client uses: the value of
   `PSEUDOLIFE_MCP_DAEMON_URL` in your shell, or `http://127.0.0.1:8765` when
   it is not set. Print that one variable only, because the ones beside it can
   hold the login. Use `curl -q --noproxy '*' <address>/health` for an address
   on this computer and `curl <address>/health` for any other; in PowerShell
   write `curl.exe`. If nothing answers although step 1 found the daemon
   running, the address is only in the client's own settings: say that
   `/health` could not be read from here, and leave out step 5. Do not print
   those settings, and do not report the daemon as down.
   If `/health` reports `degraded` (or any component `error`), surface the
   failing component verbatim — do not summarize it away. The same goes
   for a `dream_tracking_error` field: `status` stays `ok`, but the dream
   cannot pull or commit until it clears, and `memory_dream(action="status")`
   carries the detail.
5. Report the backup from `/health`'s `last_backup`. A backup is made once a
   day, so an `age_hours` of up to 48 is normal. If it is older, or the key is
   absent because the daemon knows of no backup, say so and suggest, on the
   computer that runs the bank:
   - `pseudolife-mcp doctor`: its `backup` line says whether the daily job is
     in place and why the last try failed;
   - `pseudolife-mcp backup`: makes a backup now;
   - `pseudolife-mcp backup --schedule`: sets up the daily job. The user
     decides, because they may have switched it off or back up in another way.

   The `backup` line and `--schedule` need client 0.36.0 or newer on that
   computer. `pseudolife-mcp update` to such a release sets up the daily job
   itself, unless something else already backs the bank up. An older client
   refuses `--schedule`, and `pseudolife-mcp backup` there leaves no record,
   so an absent or old `last_backup` does not mean that backups have stopped.

   Flag a `rotation` of `held` at any age: entries, facts or lessons fell
   sharply, so a checkout's backup script kept every older copy. Check for a
   wipe before anyone re-runs it with `--accept-row-drop` (on Windows
   `-AcceptRowDrop`).
6. Mention the Cortex Console for browsing: `/ui/` at the address of step 4.
   Where that address did not answer, name `pseudolife-mcp console`, which the
   user runs to open it in the browser, signed in.
