---
description: Check the Pseudolife-MCP memory daemon and report bank health
---
Report the state of the Pseudolife memory stack:

`memory_stats` needs the core tool tier and `memory_dream` the full one:
if your client does not list them, call `memory_toolset(action="expand")`
(one tier per call) until it reports `current: "full"`, then rediscover
tools.

1. Find out whether the daemon answers. Call `memory_stats()`: a result
   means that it is running, on whichever computer the bank is. If the call
   fails or the tool is missing, run `pseudolife-mcp doctor`. Read its
   `daemon_status`, not `ok` or the exit status, which cover other faults too:
   - `ok`: a daemon is running at the address that doctor tried. Report
     `error`, `recovery` and `app_addresses`, if they are there, as the reason
     why this session does not reach its bank.
   - `degraded`: the same, and that daemon has a fault. Step 4 finds it. Leave
     out doctor's advice to start the daemon.
   - `unreachable`: nothing answered at the address that doctor tried. Ask the
     user where the bank runs, unless they have told you; a container on this
     computer does not show it, because a bank that was moved away leaves its
     old containers stopped.
     - The bank runs on this computer, and
       `docker ps -a --filter name=pseudolife-mcp` shows
       `pseudolife-mcp-daemon` as stopped: the daemon is down. Report how to
       start it: `docker start pseudolife-mcp-postgres pseudolife-mcp-daemon`,
       adding `pseudolife-mcp-extractor` when that container exists (the
       extractor sidecar).
     - In every other case, also when nobody can answer: report that nothing
       answered, and what you saw. Do not say "down", and start nothing. What
       the user can check: on the computer that runs the bank, that Docker and
       the daemon run; from another computer, also the connection to it.
   - anything else: report it with `error` and `recovery`.

   Without the `pseudolife-mcp` command, report that the daemon could not be
   checked from here (install guide:
   https://github.com/Pseudogiant-xr/Pseudolife-MCP#quickstart). If the daemon
   is not running or was not reached, stop after this step. Leave out a later
   step whose tool or command is missing here, and say so.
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
4. Fetch `/health`. The address is the value of `PSEUDOLIFE_MCP_DAEMON_URL` in
   your shell. Print that one variable only, because the ones beside it can
   hold the login. Leave out a `/` at its end. If it is not set, use `http://127.0.0.1:8765`, which is the
   bank on this computer. This session may use another one, whose address is
   only in the client's own settings; do not print those settings. So name the
   address in the report, and say that steps 4 to 6 are about this session's
   bank only if that bank runs on this computer.
   Use `curl -q --noproxy '*' <address>/health` for an address on this
   computer and `curl -q <address>/health` for any other; in PowerShell write
   `curl.exe`. If no health report of Pseudolife comes back (JSON with
   `status` and `version`), say that `/health` could not be read from here,
   and leave out step 5. That does not show that the daemon is down.
   If `/health` reports `degraded` (or any component `error`), surface the
   failing component verbatim — do not summarize it away. The same goes
   for a `dream_tracking_error` field: `status` stays `ok`, but the dream
   cannot pull or commit until it clears, and `memory_dream(action="status")`
   carries the detail.
5. Report the backup from `/health`'s `last_backup`: its `age_hours`. A backup
   is made once a day, so up to 48 is normal. If it is older, or the key is
   absent because the daemon knows of no backup, say so. What to suggest
   depends on the client on the computer that runs the bank
   (`pseudolife-mcp --version` there):
   - before 0.36.0: `pseudolife-mcp backup` makes a backup now, but leaves no
     record, so an absent or old `last_backup` does not mean that backups have
     stopped. There is no daily job yet: `pseudolife-mcp update` to 0.36.0 or
     newer sets it up, unless the user switched it off or something else
     already backs the bank up.
   - 0.36.0 or newer: `pseudolife-mcp backup` makes a backup now, and
     the `backup` line of `pseudolife-mcp doctor` says what it knows about the
     cause. `pseudolife-mcp backup --schedule` sets the daily job up, or puts
     it back. The user decides, because they may have switched it off or back
     up in another way.

   A recent backup does not show that the bank is whole. If that `backup` line
   or a note at the start of this session says that the bank holds far less
   than before, report it. Flag a `rotation` of `held` too: a checkout's
   backup script kept every older copy, because entries, facts or lessons fell
   sharply or because none of the earlier ones could be compared with. Check for a
   wipe before anyone re-runs it with `--accept-row-drop` (on Windows
   `-AcceptRowDrop`).
6. Mention the Cortex Console for browsing: `/ui/` at the address of step 4.
   Where that address did not answer, name `pseudolife-mcp console`, which the
   user runs to open it in the browser, signed in.
