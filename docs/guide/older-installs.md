# An older install

One-time steps for an install that predates the change each section names,
and how to remove what a retired kind of install left behind. A new install
needs nothing on this page. Part of the
[user guide](../../README.md#documentation).

## A lite bank (the pip package, no Docker)

The lite tier, the pip package with an embedded PostgreSQL bank and no
Docker, is retired. There are no new lite installs, the installer does not
set up a daemon on a machine that still holds an unmigrated lite bank, and
the native client does not open one. Do not upgrade a lite install in
place. Move its bank with
[Move a lite bank to Docker](configuration.md#move-a-lite-bank-to-docker),
which backs the stopped bank up with the pip release that still opens it
and restores it into the new Docker bank.

To remove a lite install instead of moving it:

1. Close the coding agents and stop the lite daemon (Ctrl-C once in its
   terminal, or stop its own service or task).
2. If you want a last copy of the bank, back it up now with the pip release
   that
   [Move a lite bank to Docker](configuration.md#move-a-lite-bank-to-docker)
   names. The native client does not open a lite bank, and the next step
   removes the program that does.
3. Remove the MCP registration: `claude mcp remove pseudolife-memory`,
   `codex mcp remove pseudolife-memory`.
4. Run `pip uninstall pseudolife-mcp`.
5. If you have installed Pseudolife again since then (a Docker bank, or
   only the client), stop here and leave the data directory in place: on
   Windows and Linux it also holds the native client. Otherwise, to delete
   the bank too, delete the per-user data directory:
   `%LOCALAPPDATA%\pseudolife-mcp` on Windows,
   `~/.local/share/pseudolife-mcp` on Linux (or
   `$XDG_DATA_HOME/pseudolife-mcp`),
   `~/Library/Application Support/pseudolife-mcp` on macOS, or wherever
   `PSEUDOLIFE_MCP_DATA_DIR` points. The lite bank is the folder there that
   holds `embedded_pg/`.

## A Docker host on the retired Python daemon

Such a host moves to the Rust daemon on its next attended
`pseudolife-mcp update`, after the update has checked the configuration,
downloaded the models and backed the bank up. The daemon has to be healthy
and to require a bearer token before the move. If anything refuses before
the backup, the update stops, says why, and leaves the Python daemon running
as it was.

- The installer refuses such a host and names the same command: update
  first, then rerun the installer.
- The scheduled `--unattended` update holds on such a host until one
  attended `pseudolife-mcp update` makes the move.
- An updater older than 0.26.0 does not move a host that chose the Python
  daemon: it stops at the pull of a Python image that 0.26.0 does not
  publish, with nothing changed. Run
  `pseudolife-mcp update --clients-only && pseudolife-mcp update` there;
  the first command installs a 0.26.0 or later updater.
- A machine that keeps the Python client, and so its frozen updater, runs
  `pseudolife-mcp update --engine rust` instead.
- A Python daemon that runs without a bearer token gets one first, through
  the handover that
  [Changing daemon bearer settings](configuration.md#changing-daemon-bearer-settings)
  describes.

The whole procedure: [Daemon engine](install-and-move.md#daemon-engine).

## An install from 0.15.0 or earlier

That release has no `pseudolife-mcp update` command (its client answers
"unknown mode"), and its daemon never announces a release. This also covers
every install from before the agent board, which arrived with 0.16.0.

- **A machine that only runs the client** against a bank elsewhere (a pipx
  or pip install of the Python client): rerun the installer as you
  installed it. It installs the native client and moves the registrations
  to its launcher. After that, `pseudolife-mcp update` exists.
- **A Docker host:** the installer refuses a host whose daemon is the
  Python daemon and names `pseudolife-mcp update`, which this install does
  not have. No way from 0.15.0 or earlier is tested yet
  ([#2667](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/2667)).
  Take a backup with that release's own `ops/backup.sh` (Windows:
  `ops\backup.ps1`) before you try anything.
- **A lite install:** move its bank, as above.

On a current install whose agents have no token yet (the installer's last
lines and `pseudolife-mcp doctor` say that the agent board is off), rerun
the installer: it creates the token and adds it to the Claude Code
registration. If the install was made with `--no-token`, a rerun repeats
that choice; add `--no-token=0` (PowerShell: `-NoToken:$false`) to end it
([the agent board and the token](install-and-move.md#what-the-installer-sets-up)).

## Two upgrades that are not automatic

Neither can be done safely in place, and a new install needs neither. Each
has a runbook.

- **A bank older than 0.11.0 (schema v25).** Every embedding column moved
  from `vector(384)` to `vector(1024)`, so the daemon refuses to start
  rather than half-migrate. Re-embed the bank offline with the v0.23.1
  release:
  [the v25 migration runbook](../runbooks/embedding-v25-migration.md).
- **A Docker bank created before 2026-08-14 (PostgreSQL 16 to 18).** A
  major version of PostgreSQL cannot reuse the old data volume.
  `pwsh ops/migrate-pg18.ps1` moves the bank and compares the row counts,
  but its last step, starting the daemon, fails today. The runbook gives
  the two commands that finish it:
  [the PostgreSQL 18 migration runbook](../runbooks/postgres-18-migration.md).

## A plugin marketplace added as `Pseudogiant-xr/Pseudolife-MCP`

Installers up to 0.16.1 added the Claude Code marketplace by that short
name. Claude Code refreshes such a marketplace over SSH, which fails on a
machine with no GitHub SSH key. `pseudolife-mcp update` and the installers
move it to the HTTPS URL themselves, with backups. If that step reports a
failure, do it by hand:

1. In `settings.json` (`$CLAUDE_CONFIG_DIR`, else `~/.claude`), set the
   `source` of the `pseudolife-mcp` entry under `extraKnownMarketplaces` to
   `{"source": "git", "url": "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git"}`.
2. Run:

   ```bash
   claude plugin marketplace add https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
   ```

Never run `claude plugin marketplace remove` for it: that uninstalls the
plugin.

## Volumes from before the rename

Early installs created the volumes `ops_pseudolife_pgdata` and
`ops_pseudolife_data`. Do not rename them. Keep pointing at them: before
you install, create `ops/.env` with

```text
PSEUDOLIFE_BANK_VOLUME=ops_pseudolife_pgdata
PSEUDOLIFE_STATE_VOLUME=ops_pseudolife_data
```

With a stack file, put the two lines in its `.env`. If they are missing,
the start fails safely with "external volume not found": an external
volume is never created or emptied for you.

## Board mail wakes idle sessions (updates past 2026-09-28)

Once the plugin and the client have moved (any client update, then a
restart of the agent), a Claude Code session and a Codex task with a
`codex` CLI are woken when mail arrives that clears the need they parked
on. Before this, both wake paths were opt-in. Urgent mail, a signed
maintainer message, the conductor's mail and the daemon's message that a
lease was granted can ring a session too; plain mail waits for its next
turn, and rings are capped
([what rings a session](configuration.md#park-records-and-the-wake-decision)).
To keep the old behaviour:

- set `PSEUDOLIFE_AGENT_WAKE_HOOK=0` in the `env` block of
  `~/.claude/settings.json`;
- set `PSEUDOLIFE_CODEX_DOORBELL = "0"` in the `env` table of the Codex
  server.

`PSEUDOLIFE_AGENT_COORDINATION=0` in either place turns the board off for
that client. `pseudolife-mcp doctor` shows each client's wake path under
`wake`.

## What a retired install left behind

- **The logon task of the host-process daemon** (Windows). A machine that
  ran the retired host-process daemon still has it. Remove it with
  `Unregister-ScheduledTask -TaskName "Pseudolife-MCP Daemon"`.
- **Hooks in `~/.claude/settings.json`.** An install without the Claude
  Code plugin wrote its hooks there: a SessionStart briefing, a second
  SessionStart entry with `--coordination`, and a UserPromptSubmit entry
  that runs `prompt-hook`. On a daemon host the commands begin with
  `docker exec pseudolife-mcp-daemon pseudolife-mcp`; a client-only install
  wrote the client's full path. `ops/install-hook.sh --remove-legacy`
  (Windows: `ops\install-hook.ps1 -RemoveLegacy`) removes the exact entries
  that the installers wrote, after a backup, and lists an edited copy for
  you to review. The entries of a client-only install carry a full path
  and are not on that list: remove them by hand. A timestamped `.bak-*`
  file sits beside each file that an installer edited.
