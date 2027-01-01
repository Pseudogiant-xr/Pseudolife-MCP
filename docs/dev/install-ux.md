# Install and update experience

The rules are in `CLAUDE.md` ("Install and update experience"); this page
holds the style rules the installers (`ops/install.sh`, `ops/install.ps1`),
release-mode `pseudolife-mcp update` and the standalone `connect` / `expose`
commands follow. Read it before changing what any of them asks or prints.
Checkout mode is a contributor tool and is exempt; existing paths are brought
in line as they are touched, with no retrofit sweep.

- **Detect, don't ask** (tier, local or remote daemon, Tailscale, checkout
  or release). Ask only when undetectable, or before a persistent change
  the user did not choose by running the installer (a Tailscale serve, a
  firewall rule, a program the install does not otherwise configure):
  once, y/N with a stated default, answerable by a flag or `--yes` /
  `-Yes`. The installers' existing client setup (plugin, Codex hooks,
  instruction files, autostart) is what running them means and keeps its
  per-decision flags.
- **An unavoidable prompt is plain:** one sentence on what and why, then
  the question; a step only a person can do says where to click and what
  they will see, then waits and checks it happened.
- **Rerunning is safe and quiet:** on a set-up host a step changes nothing
  and says so in one line.
- **Unattended runs never hang:** inside install or update, a step needing
  a person is skipped with one line naming the command that finishes it; a
  standalone command for that step (`connect`, `expose`) refuses, saying
  nothing changed and naming `--yes`.
- **A refusal names its fix and leaves nothing half-done** (check first or
  undo on failure, then print the one fixing command or edit).
- **Contributor-only setup stays out:** the test login is created only by
  `--test-login` / `-TestLogin` and checkout-mode update, and checkout
  builds only by checkout mode.

From 0.26.0, a release-mode `update` on a Docker host whose target is newer
than the running updater hands the whole update to the target release's own
updater, before any daemon step (the full hand-off, `full-update-v1`,
`rust/shim/src/cli/update/full_handoff.rs`; user-facing description in
`docs/guide/configuration.md` "A newer release runs its own update"). A
change to how `update` decides therefore reaches a user on the update *to*
the release that carries it, not one update later. It reaches an updater
older than 0.26.0 only after that host's client has moved
(`update --clients-only`).

**An agent's run asks the user first.** A first install without a terminal
and without `--yes`, `PSEUDOLIFE_UNATTENDED=1` or an extractor choice changes
nothing, prints the questions with a flag for each answer, and exits 2. A rerun on the
bank's computer, a client-only install and a run that names its choices go
through. `PSEUDOLIFE_MCP_DAEMON_URL` with an address of this computer counts
as unset there, because Claude Code hands on the one the installer wrote. So a new question of
weight (disk, privacy, permissions) joins that list in both installers.

**The end of a run is one list on stdout**, and its exit status agrees with
it: 0 when everything is set up; 5 when it is set up and the list names what
still needs the user, detected clients, hooks awaiting approval and optional
steps the user asked for included;
2 when it refused and changed nothing (a client download already made is kept
in `~/.pseudolife-mcp/downloads`); 1 when it failed after something may
have changed. What the user chose not to have is not on the list, nor is what
this computer cannot do (client updates by schedule on a Mac); a daily backup
that cannot be set up is on it, because without one the notes can be lost. What the
installer cannot check itself stands above it and does not count. `needs_you` in
`tests/installer_fragments.py` reads the list for the tests.
