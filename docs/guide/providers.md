# Providers — one memory bank across every coding agent

The daemon speaks MCP, so any MCP-capable coding agent can use the same
bank. What differs per agent is how much of the **memory loop guidance**
its platform can carry: Claude Code and current Codex runtimes have
lifecycle hooks, while generic MCP clients only get what the protocol
itself delivers. This page is the honest map — what each provider gets,
what its platform cannot support, and what to do about the gaps. The
installer (`ops/install.sh` / `ops\install.ps1`) wires all of
this. On a first run at a terminal it prints the rows of this matrix for
the agents you chose, and every run ends with a summary per agent.

## Capability matrix

| Agent | MCP transport | Session briefing | Per-turn discipline | Standing file |
|---|---|---|---|---|
| Claude Code | stdio shim / HTTP | SessionStart hook or plugin | UserPromptSubmit hook | `~/.claude/CLAUDE.md` |
| Claude Desktop | stdio shim (entry written to `claude_desktop_config.json`) | — | — | — (server `instructions` only) |
| OpenAI Codex | stdio shim / HTTP | SessionStart hook (trust required\*) | UserPromptSubmit hook | `~/.codex/AGENTS.md` |
| Google Antigravity | stdio shim (entry written to `~/.gemini/config/mcp_config.json`) | — | — | — (server `instructions` only) |
| Gemini CLI | stdio shim / HTTP | — | — | `~/.gemini/GEMINI.md` |
| Other MCP agent | stdio / HTTP (pasted config) | — | — | `AGENTS.md` (your path) |

\* Hook availability depends on the runtime and policy — see
[Codex specifics](#codex-specifics) below.

Every agent also gets, with no files touched:

- the **memory tools**;
- the MCP server **`instructions` field**: a compact statement of the
  memory loop, supplied at connect time. The client controls how it uses
  that field. The daemon's string is deliberately client-neutral and capped
  at 512 characters (guard-tested); the stdio shim appends the messageboard
  check-in when its coordination adapter is up, and may put a notice above
  it (a rejected token, a client and daemon version mismatch, a Codex hook
  approval Codex will refuse, board state, or a daemon that did not answer
  at startup).

## The hook-equivalent ladder

The installer combines the available delivery layers. These guide the model;
they do not enforce semantic compliance with every memory instruction:

1. **MCP registration** — the tools themselves. Universal.
2. **Server `instructions`** — the protocol-level memory loop. Universal,
   automatic.
3. **Standing instructions file** — the full memory-loop block
   (`examples/CLAUDE.memory.md`) appended to the agent's global context
   file. For Gemini CLI and generic agents this supplies the full policy,
   without a live briefing, so the installer appends it, and does not always
   ask first. Codex's automatic-memory approval also covers this fallback if
   hook verification fails. Unattended Codex setup requires explicit
   `--codex-hook-trust yes` for that combined approval;
   `--instructions skip` always prevents a standing-file edit.
4. **SessionStart hooks** — a concise memory guide and bounded daemon-served
   briefing, plus an independent coordination check-in instruction. The memory
   briefing keeps complete items and reports omissions; detailed guidance stays
   in the standing block. Claude Code (hook or plugin), Codex
   (approve setup or review the definitions in `/hooks` first).
5. **Per-turn hooks** — Claude Code and current Codex runtimes.
   - With the plugin, a memory-change note is printed only when new lessons
     or other sessions' status notes landed since the last one, with a
     one-line reminder ("Memory loop: before a review, a design or
     work in a new area, recall (`memory_search` + `memory_lesson_search`) and
     compare memory against the files; `memory_store(source="status")` when
     long work starts or ends; `memory_outcome` with `used_ids` when an outcome
     lands.").
   - The `ops/install-hook.*` fallback installs the same note
     (`pseudolife-mcp prompt-hook`, run through `docker exec -i` on the
     Docker tier, where the briefing runs). Re-running it replaces the fixed
     per-prompt line older installers wrote.
   - A separate coordination handler covers changed inbox previews. Full
     addressed messages are read through `memory_message`, then acknowledged
     after reading.

The coordination hook does not register a second mailbox or own credentials:
the existing adapter remains responsible for identity and its lease. The agent
sets `project`, `task` and `status` using `memory_agents(action="update")`, lists
peers, and receives pending mail at the first task and on resume. Disabled or
unavailable coordination is reported once; ordinary memory work continues.
Seeing a preview is not an acknowledgment, and a peer's message cannot grant
user approval or reserve a resource.

Desktop Code modes that run the coding runtime can use its hooks. Ordinary
chat and other MCP clients must use the server instructions and supported
standing/project instructions instead; installing an MCP connection does not
create a per-turn hook. They receive coordination hints on supported tool
results, with no promise of an idle-session wake. Task-specific recall uses
`memory_search` and `memory_lesson_search` after the task is known; the global
startup briefing is not a relevance-ranked answer to a prompt it has not seen.

## One more axis: who dreams

The provider that *talks* to the bank and the model that *consolidates* it
are separate choices, and the installer wires both. `--extractor` /
`-Extractor` picks the dreamer, independently of `--client`. An interactive
installer run asks; an unattended run, or one with no terminal, takes
`sidecar`. The values:

- `sidecar`: the bundled CPU model.
- `claude-fallback` / `claude-only`: a Claude Max plan via the CLI shim.
- `openai-fallback` / `openai-only`: a ChatGPT plan via the Codex CLI shim.
- `endpoint` / `endpoint-fallback`: any OpenAI-compatible server, no shim
  (`--extractor-url` and `--model`).

See [Dreaming](dreaming.md#extractor-modes-and-dreamer-models) for the
modes, the models and the measured extraction quality per model.

## Claude Code

Full parity. The [plugin](../../plugin/README.md) is the recommended
hooks/commands layer. It is the only path that registers the session
identity with the daemon (SessionStart forwards Claude Code's own
`session_id`) and closes the episode on SessionEnd. Its `Stop` hook (on by
default since 2026-09-28, `PSEUDOLIFE_AGENT_WAKE_HOOK=0` turns it off) also
wakes an idle session when board mail that clears its declared need arrives
(see
[Configuration](configuration.md#waking-an-idle-claude-code-session-the-stop-hook)).

`ops/install-hook.*` is the non-plugin fallback. It installs:

- the SessionStart briefing (`pseudolife-mcp briefing --hook-json`, which
  serves the plugin hook's memory core and bounded briefing);
- the per-turn memory-change note (`pseudolife-mcp prompt-hook`, the plugin
  hook's note). It prints only when new lessons or other sessions' status
  notes landed since the session's last note. Re-running the installer
  replaces the static discipline echo older versions wrote.

It installs no SessionEnd hook and no identity registration: those sessions
fall back to the shim header or idle-gap sessionization (see
[Episodes](episodes.md#session-lifecycle--daemon-owned-episodes)).

The MCP transport comes from the installer either way (stdio shim by
default), registered with `PSEUDOLIFE_WRITER_ID=claude-code` so writes are
attributed per provider.

To register it by hand for one project, copy
[`examples/.mcp.json`](../../examples/.mcp.json) to the project's
`.mcp.json` and replace `/home/<user>` with your home folder. It runs the
native launcher (on Windows, the full path of
`%LOCALAPPDATA%\pseudolife-mcp\bin\pseudolife-mcp.exe`, with each backslash
doubled in JSON) against the daemon URL, reading the bearer from an
owner-only token file (the installer writes one in the
[folder of its bank](configuration.md#token-files-stored-for-an-address); a
paired machine uses the file pairing created); leave out `PSEUDOLIFE_MCP_TOKEN_FILE` only for a daemon
with no bearer.

Upgrading from the fallback to the plugin leaves its hooks in
`~/.claude/settings.json`, where they duplicate the plugin's. The installer
offers to remove them once the plugin is installed and enabled for all
projects (`--claude-legacy-hooks remove` / `-ClaudeLegacyHooks remove` does
it unattended), and `ops/install-hook.sh --remove-legacy`
(Windows: `ops\install-hook.ps1 -RemoveLegacy`) does the same by hand. Only the exact entries the installers wrote are removed, after a
backup; an edited copy of one is listed for review and kept.

With the coordination adapter enabled, the plugin's coordination
UserPromptSubmit hook prints the session's coordination digest (the
fallback's `prompt-hook` does not). The digest is pending addressed mail,
rendered by the shim into a per-session file, and it is printed only on the
turn after it changed. See
[Configuration](configuration.md#experimental-agent-coordination) for the
file layout and `PSEUDOLIFE_DIGEST_DIR`.

Claude Code reads `CLAUDE.md`, not `AGENTS.md` — see
[the AGENTS.md standard](#the-agentsmd-standard) for the one-line bridge.

## Claude Desktop

`claude-desktop` in the installer's `--client` list writes the stdio-shim
entry into `claude_desktop_config.json` — Desktop has no `mcp add`. The
native client does the merge as `pseudolife-mcp installer claude-desktop`,
which the installers run. It also runs by hand with `--command <absolute shim path>`
(`--dry-run` prints the resolved path and entry). What Desktop does
differently, and what the entry carries because of it:

- **Its own name.** The entry is `pseudolife-desktop`. Desktop's Code tab
  runs Claude Code, which starts its own per-session `pseudolife-memory`
  server; where an app-level entry carries the same name, Desktop sends the
  session's `mcp__pseudolife-memory__*` calls to the app-level entry and the
  session's own server gets none (seen live on 2026-09-21), so the session
  has no board identity of its own.

  The registrar renames an entry it wrote under the old name, recognised by
  `PSEUDOLIFE_WRITER_ID=claude-desktop` in its `env`, and keeps its other
  settings: hand-added `env` keys, a configured token-file path, a literal
  token to migrate. When both names exist, `pseudolife-desktop` wins
  wherever both set a key, the old entry fills the gaps, and the output
  names the `env` keys whose old values were dropped (names, never values),
  apart from the settings the registrar rewrites on every run.

  A `pseudolife-memory` entry the registrar did not write is left untouched
  and reported on every run, and `pseudolife-desktop` is written beside it,
  so Desktop loads both. Every rewrite backs the config up first
  (`claude_desktop_config.json.bak-pseudolife-<timestamp>`). Afterwards Chat and Cowork
  list the tools as `mcp__pseudolife-desktop__*`.
- **Sanitized launch environment.** Desktop starts MCP servers with PATH
  plus a few system variables — none of your shell's exports. So `command`
  is the shim's absolute path (a bare `pseudolife-mcp` would not resolve),
  and a token-gated daemon gets `PSEUDOLIFE_MCP_TOKEN_FILE` — the path of a
  private file holding the bearer, reloaded per call — in the entry's
  `env`. A token exported in the OS environment never arrives.

  When the daemon is token-gated the installer *writes* that file
  (owner-only) from one of three sources:

  - `PSEUDOLIFE_MCP_TOKEN` in its own environment or `ops/.env`;
  - a unique `claude-desktop` principal in `PSEUDOLIFE_MCP_TOKENS`;
  - a literal token already in the entry.

  The shim reads the file first and unconditionally, so the registrar never
  points at a file it did not write or validate. With no token to write it
  registers without a credential and says so (exit 3): re-run with
  `PSEUDOLIFE_MCP_TOKEN` set. Without a usable credential the client exits
  at startup and names the missing setting (or the unusable token file) on
  stderr, which Desktop writes to its log
  ([Troubleshooting](troubleshooting.md#claude-desktop)). The older message
  *"unhandled errors in a TaskGroup"* came from the retired Python client.
- **The shim must be able to read that file.** PyPI releases through
  0.15.0 read only the literal `PSEUDOLIFE_MCP_TOKEN`, which Desktop never
  delivers. Before writing anything the registrar runs `<command> --help`
  and looks for the `PSEUDOLIFE_MCP_TOKEN_FILE` line a capable shim prints;
  a shim that answers without it is refused (exit 4, nothing written) with
  the fix named — install the native client (rerun the installer), then
  rerun — and so is a shim from before `--help` existed (it answers
  "unknown mode").

  A probe that yields no evidence (missing, not executable, timeout, any
  other non-zero exit, exit 0 with no output) is not blocking: the run
  proceeds and says the check did not happen, so a clean exit 0 from the
  registrar is proof only when it printed
  `shim check: … reads PSEUDOLIFE_MCP_TOKEN_FILE`. The probe gets no stdin
  and not the token variable. `--skip-shim-check` bypasses it for a wrapper
  the probe cannot see through.
- **Credential preservation on updates.** An ordinary rerun reuses and
  validates the entry's existing private token-file path, even if it differs
  from the installer's default. `PSEUDOLIFE_MCP_TOKEN_FILE` explicitly selects
  a replacement; an unusable replacement leaves the existing configuration
  intact. If a token map has no unique `claude-desktop` credential for a fresh
  setup, registration refuses to guess: provide an explicit private token
  file for that client. Credential values are never command-line arguments
  or printed configuration.
- **Config location.** macOS `~/Library/Application Support/Claude/`, Linux
  `~/.config/Claude/` (or `$XDG_CONFIG_HOME/Claude/`), Windows
  `%APPDATA%\Claude\` — except the Store/MSIX build, whose real file is
  `%LOCALAPPDATA%\Packages\Claude_*\LocalCache\Roaming\Claude\claude_desktop_config.json`
  (an unpackaged shell's `%APPDATA%\Claude` may not even exist). The
  registrar prefers the package cache when it exists and prints the path
  it wrote.
- **No hook layer, no standing file.** Desktop reads no `CLAUDE.md`; the
  MCP server `instructions` field is its whole briefing. Writes carry the
  `claude-desktop` writer id, so a shared bank can tell Desktop sessions
  from Claude Code ones and tier them separately.
- **Reload.** Fully quit Desktop (tray / menu-bar icon) and relaunch after
  any config change — closing the window does not reload the file.

## Codex specifics

MCP wiring is first-class (`codex mcp add`, shim or `--url` HTTP;
`PSEUDOLIFE_WRITER_ID=codex`). Current Codex runtimes support SessionStart,
UserPromptSubmit, and SessionEnd on Windows as well as Unix. Hooks are
enabled by default; the canonical feature key is `hooks` (`codex_hooks` is a
deprecated alias). A managed policy or `[features] hooks = false` can
disable them. This is runtime support, not a model capability or a promise
about ordinary ChatGPT conversations. See the
[official hook protocol](https://learn.chatgpt.com/docs/hooks).

### Hook setup and approval

The Docker installer defaults to automatic hook-source detection. One setup
choice picks among three outcomes:

- automatic memory briefings, reminders, and session cleanup (plus, where
  the agent board is on, a board check-in at session start and a new-mail
  hint when a peer's message is waiting);
- standing instructions only;
- skipping this integration.

The automatic choice approves PseudoLife's current hook definitions and
permits the standing memory block as a fallback if verification fails:

- the three SessionStart handlers (memory, memory policy, board check-in),
  the two UserPromptSubmit handlers and SessionEnd;
- with the plugin, its `Stop` entry (Claude Code's wake hook, on by
  default; in Codex it runs only the park gate);
- with the plugin, its `SubagentStart` and two `SubagentStop` handlers
  (Claude Code's subagent board hooks, a no-op in Codex, plus the park
  gate);
- with the plugin, its `PreToolUse` guard;
- with the plugin, its `StopFailure` handler (Claude Code's wake hook after
  a failed turn, a no-op in Codex), if Codex lists it.

The same consent approves the `memory_message` tool
([below](#credentials-budgets-and-installer-flags)) and, if you said yes to
Codex hook trust, each later release that an update installs
([Plugin hooks: what an update refreshes](#plugin-hooks-what-an-update-refreshes)).
It does not approve unrelated hooks or turn off Codex's trust checks. If
automatic setup cannot use the installed runtime's trust interface, it
reports the problem and asks you to open `/hooks` (Codex CLI) or
Settings > Hooks (Codex app) to review and trust the definitions.

For an existing installation with the daemon running, rerun the installer
with `--codex-hook-trust yes` (`-CodexHookTrust yes`), which runs the same
setup step: a rerun of a Docker install does not ask, so it approves only
with that flag. For a bank on this computer, add `--client` only to add Codex,
naming every app you use. For a bank on another computer, name `codex` alone,
[with its own token file](remote-bank.md#with-the-installer-client-only-path).

Auto detection reuses an enabled PseudoLife plugin when its complete hook
bundle matches this installation. Otherwise it installs a private copy of
the hook scripts for the three lifecycle events and writes manual definitions to the Codex home
(`~/.codex/hooks.json` by default). Known old manual definitions are handled
to avoid duplicate PseudoLife events; unrelated hooks are preserved. An
incomplete or unrecognized plugin bundle requires review rather than
automatically granting trust. Disabled hooks and intentional feature or
policy restrictions remain in place.

### Manual copy: the launcher

Codex approves a hook by its definition (the command, timeout, `async` and
`statusMessage`), not by the script the command runs. Measured on Codex
0.158.0, editing a script leaves the approval in place and editing the
command asks again.
This is still true of manual copies on later Codex releases (checked on
Codex 0.175.0). Plugin hooks differ: from Codex 0.164.0 their approval also
covers a hash of the whole installed plugin copy, so any change to the
plugin's files needs one approval in `/hooks` again
([configuration](configuration.md)).

The manual copy therefore runs through a launcher,
`~/.codex/pseudolife/hooks/run.sh` (`run.ps1` on Windows), whose commands
never change. It runs the script bundle that `current` beside it names.
Bundles are content-addressed and verified, and so are the launchers.

The update (`pseudolife-mcp update`, or from a checkout
`ops/update.ps1 -All` or `ops/update.sh --all`) does this without asking,
because nothing Codex approved changed:

1. It writes the new bundle.
2. It checks it.
3. It moves `current`.
4. It removes the bundle it replaced.

Bundles from before the launcher stay, since a Codex session started
earlier may still run them. Three cases need one more step:

- **A manual copy set up before 2026-09-30** names a bundle directly in its
  commands. The update says so, and one more installer run that approves
  the Codex hooks (`--codex-hook-trust yes`, `-CodexHookTrust yes` on
  Windows) is the last approval it needs.
- **A broken `current` pointer.** The launcher says to rerun the installer
  and approve the Codex hooks.
- **A client older than 0.26.0** does not know this release's launcher
  bytes, so its `doctor` and installer verification report the launchers as
  missing or modified: update that client, or rerun its own installer and
  approve the Codex hooks.

Codex bounds SessionEnd and Interrupt timeouts to 1..3 seconds before
hashing their definitions
([verified source](https://github.com/openai/codex/blob/b741e480e203f037ca726bc2a76d99a8e8668e66/codex-rs/hooks/src/engine/discovery.rs#L742-L796)).
On builds with that normalization, changing a SessionEnd timeout from 10
to 3 keeps the same trust identity; approve only if Codex asks.

### Plugin hooks: what an update refreshes

When Codex runs the plugin's hooks instead, it installs them from its
PseudoLife marketplace (`[marketplaces.pseudolife-mcp]` in `config.toml`)
into the copy it runs hooks from
(`~/.codex/plugins/cache/pseudolife-mcp/pseudolife-memory/local`). Every
Codex start refreshes each git marketplace it has configured, so a
marketplace that names no `ref` follows the repository's default branch,
and its copy changed with almost every merge. Codex 0.164.0 and later tie a
plugin hook's approval to the whole copy, so each of those changes stopped
the hooks until they were approved again.

**Pinned to the release.** The installer, run from a release checkout on a
host where the plugin is already set up, and a release update
(`pseudolife-mcp update`, the unattended run included) whose shim step
reports the release it installed pin the marketplace to that release:
`ref = "vX.Y.Z"`. Codex's own refresh then finds the tag unchanged (one
`git ls-remote` per start) and leaves the copy alone; that holds while
release tags stay lightweight, because on Codex 0.175.0 a marketplace
pinned to an annotated tag was cloned again on every start. The copy, and with it
the approval, changes only when an update moves it to the next release. To
pin, the update:

- writes the ref through Codex's configuration API (`config/batchWrite`,
  refused if `config.toml` changed meanwhile), after a private backup of
  `config.toml`; it never edits the file itself;
- runs Codex's refresh (`marketplace/upgrade`) in an app-server of its own,
  started with plugins off, because Codex's startup refresh would otherwise
  clone the default branch into the same folders at the same time;
- checks that the refresh landed: Codex's install record names the release
  tag and this repository, the installed copy holds exactly the clone's
  `plugin/` folder (plus the `.codex-plugin` folder Codex adds), and its
  `release.json` names the release; otherwise it puts the previous ref back (unless someone changed
  the marketplace meanwhile), and Codex's next start then refreshes the copy
  for that ref; a failed pin never fails the update, and one line says what
  happened and keeps Codex's own error;
- starts no Codex at all when `config.toml` already names the release and
  the copy passes that check.

When the ref already names the release but Codex did not replace a file it
had open, the line says so: with Codex closed, reinstall the plugin
(`codex plugin add pseudolife-memory@pseudolife-mcp`), then rerun the
installer or `pseudolife-mcp update --clients-only`.

It pins only what is ours: this repository's marketplace as Codex writes
it (`source_type = "git"`, any spelling of its GitHub URL, no sparse
checkout, no key Codex does not define), with no `ref` or a release tag. A branch, a commit, a
fork or a local folder you set is left alone, with one line saying so; to
follow a branch, set `ref` to it and every update keeps it. A marketplace
that another configuration layer sets in any key (the system configuration,
or a project's `.codex/config.toml` in a git repository that holds your
temporary folder, even one Codex does not load because the project is not
trusted) is left alone too, as is one where Codex reports a layer the pin
does not recognise (managed, MDM or enterprise): the update keeps the
marketplace as it is, and its line names the layer (with its file or
folder where Codex reports one), which is where to look. A checkout-mode
update never moves the ref, and neither does a release update whose shim
step reports no installed release (one line says so). The installer pins
only when the checkout's `plugin/` folder equals its release tag's,
because it checks the hooks against that checkout right after; from any
other checkout it leaves the ref and names the `git checkout vX.Y.Z` to
use. It adds no marketplace on a new host; once the plugin is installed
through Codex's plugin manager, the next update or installer run pins it.

**Approvals after a move.** Moving the copy to a new release changes it, so
on Codex 0.164.0 and later Codex refuses the PseudoLife hooks until they
are approved again. If you said yes to Codex hook trust (the installer's
prompt, `--codex-hook-trust yes` / `-CodexHookTrust yes`, or `pseudolife-mcp
update --codex-hook-trust yes`), the release update approves them again for
the release it installed and says so in one line. A yes means trusting the
hook scripts of each later release of this repository the update installs;
`--codex-hook-trust no` (installer or update) turns it off. The update
approves only when every check passes:

- your yes is recorded, as exactly the record the installer or update
  writes (`pseudolife/hook-trust.json` under the Codex home); approvals
  already in Codex's files are not a yes;
- it is a release update, and the pin left the marketplace on this
  release's tag (never checkout mode, a branch, a fork or a local folder);
- its hook records are in exactly a shape this release knows (Codex
  0.164.0 or later; before it an update leaves approvals valid, so there is
  nothing to do);
- the copy Codex installed is this release: the update clones the release
  tag itself, with the same git Codex uses, and the copy must equal that
  clone's `plugin/` folder file for file, with the hash the update computes
  equal to the one Codex reports (the only extras allowed are the skills
  Codex generates from the plugin's own commands);
- only handlers you had approved for the copy installed just before the
  update are approved again, and only while still enabled and with the same
  definition; a new handler, one you switched off, and one whose definition
  the release changed wait for you in `/hooks`, and nothing else in Codex's
  configuration changes;
- the write goes through Codex's configuration API (`config/batchWrite`
  with a version check), after a private backup of `config.toml`; if the
  file changed meanwhile nothing is written, and `pseudolife-mcp update
  --clients-only --tag <release>` finishes the job (a plain update on a host
  whose daemon already runs the release has nothing to do); a write whose
  answer Codex lost is reported as unconfirmed, naming the earlier
  `config.toml`, never as unchanged.

With nothing to approve (every handler switched off, a marketplace you set
yourself, a Codex before 0.164.0) it says nothing. Otherwise it approves
nothing, says why with the one fix, and the update
reports `needs-approval` with the steps (open `/hooks` and approve the
PseudoLife handlers). An approval already out of date before the update
(the copy had changed since you approved it) is not carried: approve once
in `/hooks`, or rerun the installer with `--codex-hook-trust yes`, and later
updates carry it from then on. Without a recorded answer, the approval
steps also name both ways to say yes. A failure here never fails the
update, but `--codex-hook-trust` that cannot be recorded refuses the update
before it changes anything. Codex before 0.164.0 keeps its approvals while the hook definitions
in `plugin/hooks/hooks.json` are unchanged and asks only when one changed.
The update moves the copy even when the release changes a definition, then
prints the approval steps.

**A marketplace left alone.** For a marketplace the update did not pin (a
branch you chose), it still refreshes the copy through `codex plugin
marketplace upgrade pseudolife-mcp` when only the scripts are behind. It
first reads that branch's `hooks.json` from a private, blob-less clone in a
temporary directory (never Codex's own clone) and upgrades only when its
normalized definitions match the installed ones, applying the same timeout
normalization on read-back. A changed approved definition is never
knowingly upgraded automatically: the step stays `behind` and says why when
it finds no Codex CLI or git, the read or the upgrade fails, the branch
changes an approved definition, or the branch has nothing newer. If the
branch moves between inspection and Codex's fetch and a changed definition
lands, the read-back reports `stale` with the approval steps.

Codex keeps one installed copy and replaces it in place, as an update from
its plugin manager does, so there is no older copy kept beside it. The CLI
and the desktop app share the Codex home, so both pick up the new scripts.

**Finding the tools.** The update finds the Codex CLI in one of four
places:

- on PATH;
- through `PSEUDOLIFE_CODEX_BIN`;
- in the Windows desktop app's build folder;
- in the standalone package the desktop app installs under the Codex home
  (`packages/standalone/current/bin`).

A missing or relative configured `PSEUDOLIFE_CODEX_BIN` is a setup error;
the update does not fall back to another binary. The git used for the
branch check comes only from absolute PATH entries, excluding implicit
working-directory lookup, and reads `hooks.json` as UTF-8.

### Claude Code's hooks in the plugin

The plugin's `hooks.json` also carries Claude Code's wake hook on
`Stop` (on by default since 2026-09-28), so Codex 0.148 and later lists a
fourth PseudoLife hook (earlier releases skip async hooks there). In Codex
it runs only the
[Stop-hook park gate](configuration.md#waking-an-idle-claude-code-session-the-stop-hook):
one request asking the daemon whether the thread parked, answered with
Codex's documented `{"decision": "block", "reason": ...}` when it did not,
and nothing otherwise (an explicit `PSEUDOLIFE_AGENT_WAKE_HOOK=0` turns it
off). On Windows the native command runs it; on macOS and Linux the bash
script does, in Codex context, through the managed connection file. The
wake itself is Claude Code's. Codex's own wake path is the
[doorbell](configuration.md#codex-doorbell), also on by default when a
`codex` CLI is found; a woken task needs `memory_message` approved, or it
stalls on a prompt (hook setup approves that tool with your consent). Setup
approves the Stop hook with the other three, and disabling it in
`/hooks` does not block setup. After a plugin update, Codex's startup hook
review lists it until setup reruns. Manual installs keep the three lifecycle
events.

The plugin also carries a `SubagentStop` entry that runs the same park gate
when a Codex child thread (`collaboration.spawn_agent`, or a fork) stops,
under the child's own board address: the lookup is keyed by the payload's
`agent_id`, the child's thread id, never by the root's `session_id` (see
[the Stop hook](configuration.md#waking-an-idle-claude-code-session-the-stop-hook)).
In Claude Code the entry does nothing. Setup approves it with the others
and treats it as optional, like `Stop`; an existing install lists it once in
Codex's startup hook review, so approve it there or rerun the installer
with `--codex-hook-trust yes` (`-CodexHookTrust yes`) after the update.

The plugin also carries Claude Code's subagent board guard on `PreToolUse`
(matched to `memory_agents` and `memory_message` only; since 2026-09-30),
which stops a Claude Code subagent writing to the board under its parent's
address ([Delivery and recovery](configuration.md#delivery-and-recovery)).
Codex 0.158 lists it as a further PseudoLife hook (`pre_tool_use`), but a
Codex child has a board address of its own, so in Codex it allows every
call: the native command exits at once, and the bash script sees the Codex
context and exits too. Setup approves it with the others and does not
require it: a Codex that does not list it, or a user who disabled it in
`/hooks`, still reaches ready. Left unapproved, Codex skips it, which is
the same outcome; `pseudolife-mcp doctor` reports it among the unapproved
handler positions until setup reruns.

### Credentials, budgets and installer flags

For authenticated stdio connections, setup prepares a private bearer file and
records the same daemon URL and file path for the shim and lifecycle hooks.
Updating that file changes the credential used by subsequent operations; users
do not need to copy the bearer into each hook or restart a file-backed shim.
An already running older shim needs one reconnect after upgrading. See
[credential configuration and mailbox continuity](configuration.md#codex-cli-and-desktop)
for existing installations and rotation behavior.

After a successful fresh Codex registration, the installer supplies missing
startup and tool budgets of 240 seconds and marks memory as required. Explicit
settings and existing registrations are preserved. If saving these defaults
fails, setup says so and suggests a rerun, which does not add them. Run
`pseudolife-mcp installer codex-runtime-defaults` instead, and retry the Codex
task.

| Setting | Installer flag |
|---|---|
| Hook source; default `auto` | `--codex-hooks auto\|manual\|plugin\|skip` |
| Scoped approval; default `ask` | `--codex-hook-trust ask\|yes\|no` |
| Standing block; default `auto` | `--instructions auto\|append\|skip` |

PowerShell uses `-CodexHooks`, `-CodexHookTrust`, and `-Instructions` with
the same values. For unattended setup, explicit `yes` authorizes scoped
trust and the fallback; `ask` without an interactive terminal does not grant
approval.

The same approval, `yes` or a yes at the prompt (which names it), also sets
`approval_mode = "approve"` for the `memory_message` tool, so a task the
doorbell wakes can read its board mail without stalling on a prompt. It keeps
any value you set yourself and approves no other tool; Codex approves per
tool, so this also covers sending board mail
([details](configuration.md#codex-cli-and-desktop)).

These commands set up a new installation with Codex alone. On an existing one,
rerun the installer as you installed it and add the flags that follow
`--client codex` here:

- **Bank on this computer:** name every app you use in `--client`, because the
  list replaces the saved one. `--instructions append` then applies to each
  listed app that has a standing file, except Claude Code while its plugin is
  switched on for all projects.
- **Bank on another computer (client-only install):** name `codex` alone, [with
  its own token file](remote-bank.md#with-the-installer-client-only-path).

```bash
# Full unattended setup with automatic memory approved:
ops/install.sh --extractor sidecar --client codex --codex-hook-trust yes
# Standing instructions only:
ops/install.sh --extractor sidecar --client codex --codex-hooks skip --instructions append
```

```powershell
ops\install.ps1 -Extractor sidecar -Client codex -CodexHookTrust yes
# Standing instructions only:
ops\install.ps1 -Extractor sidecar -Client codex -CodexHooks skip -Instructions append
```

`--instructions append` can keep a standing copy even with working hooks.
Explicit `--instructions skip` prevents that edit, including fallback;
`--codex-hooks skip` leaves existing hooks alone. The older
`ops/install-hook.ps1 -Client codex` and `ops/install-hook.sh --client codex`
still write briefing and reminder definitions, but do not perform the new
trust and readiness workflow.

The Windows installer and plugin supply `commandWindows` overrides, which
Codex runs; Claude Code ignores the field and runs its Bash plugin commands
through Git Bash, which it must find on the machine (see the plugin README's
[Windows](../../plugin/README.md#windows) section). Plugin SessionEnd on
Windows uses a bounded request inside Codex's three-second maximum, with
idle reaping as fallback.
SessionStart retries one transient failure within its 15-second budget. The
native command escapes non-ASCII context so redirected JSON stays valid under
Windows OEM code pages as well as UTF-8.

**Readiness requires execution.** The helper obtains hook identities and
hashes from the installed Codex runtime, backs up configuration, and persists
approved trust through Codex's configuration interface. It then checks the
startup briefing, per-prompt reminder, and episode open/close effects through
an actual local Codex lifecycle, without sending requests to an external
model provider. It reports memory ready only when those checks pass. The
check uses the configured Codex home in a temporary workspace;
project-specific overrides or a different app runtime can affect another
task. Start a fresh task in your Codex application to receive its startup
briefing.

If the runtime's hook or trust interface is unavailable or unsupported, or a
hook fails verification, setup reports what remains unresolved and provides
`/hooks` repair guidance. It installs the standing block only when approved;
installed files or saved hashes alone never count as working hooks. New or
changed normalized definitions require approval again. Manual copies run
through the fixed launcher commands above, so a script update needs no new
approval: the script bundles stay content-addressed, and only the `current`
pointer moves to a new one after it is verified.

### Hooks versus AGENTS.md

The default SessionStart policy is a compact core of the memory
instructions, not the full block in `examples/CLAUDE.memory.md`; append that
block when you want the complete guidance. Neither replaces the rest of a
project's `AGENTS.md`: personality, coding rules, project conventions, and
other instructions still belong there. A custom daemon
`hook-instructions.md` is served after the core, capped at 3.5 KB.

| Mechanism | What it supplies |
|---|---|
| `AGENTS.md` memory block | Standing guidance to recall, capture, and reflect when the client loads instructions |
| `SessionStart` | A compact memory policy, a live briefing, and session episode identity |
| `UserPromptSubmit` | A short note on a prompt after memory changed (new lessons, other sessions' status notes); nothing otherwise |
| `SessionEnd` | Automatic session episode cleanup |

Hooks provide timed execution and lifecycle bookkeeping. Their briefings
and reminders still rely on the model to act on instructions: they do not
block work when recall is skipped or guarantee a memory write. Use verified
hooks as the primary integration and standing instructions when hooks cannot
run, or keep both when a standing copy is useful for subagents.

### Verify the registered runtime

The installers download and verify the native client and run the Codex
setup as its steps (`pseudolife-mcp installer codex-credentials`,
`codex-hooks`, `codex-runtime-defaults`), with no Python involved. Fresh
registrations name the client's launcher by its full path
(`~/.local/share/pseudolife-mcp/bin/pseudolife-mcp`, or
`%LOCALAPPDATA%\pseudolife-mcp\bin\pseudolife-mcp.exe` on Windows), so an
older `pseudolife-mcp` elsewhere on `PATH` is not mistaken for it. An
existing registration that names the bare command is checked: when
`pseudolife-mcp` on `PATH` resolves to a different executable, the installer
says so; remove the earlier one from `PATH`, then rerun.

For an update, use the intended checkout and rerun its installer with the
same client selection when migrating an installation from before the agent
board. The update paths:

- `pseudolife-mcp update` moves the daemon, the shim and the plugin cache
  from a release.
- From a checkout, `ops/update.ps1` / `ops/update.sh` update the daemon only
  by default, and `-All` / `--all` also refresh host shims and client plugin
  caches, followed by a client restart.

Follow [Updating](configuration.md#updating-pseudolife-mcp-update) for the
steps of an update, and [An older install](older-installs.md) for an install
that has a step of its own first. Existing custom MCP
registrations are preserved. If one points at a Python interpreter (the
retired Python client), step 3 below moves it.

Update the Pseudolife plugin through the client's plugin manager, or with
`pseudolife-mcp update` or `-All` / `--all`, which install Claude Code's new
copy beside the one running sessions use
([where the plugin lives](configuration.md#where-the-plugin-lives-one-cache-folder-per-commit)).
Codex before 0.164.0 keeps its hook approvals when only the scripts change;
0.164.0 and later ask for one approval in `/hooks` after any change to the
plugin copy. A release update pins Codex's PseudoLife marketplace to its
release, so that copy changes only at a release, and says when an approval
is needed ([what an update refreshes](#plugin-hooks-what-an-update-refreshes)). Editing a
plugin cache directly does not survive plugin updates.

Stdio registrations must set `PSEUDOLIFE_MCP_NO_SPAWN=1` so a client always
waits for the Docker daemon: the native shim starts a daemon only when
`PSEUDOLIFE_MCP_SERVE_COMMAND` names one, and this setting rules that out
too. A missing, disabled, or unverified setting leaves setup
incomplete. Add the setting to the existing registration while preserving
its command, arguments, daemon URL, credential path, and other environment
entries. If a client's registration command cannot set environment variables,
upgrade the client or configure that entry manually before using the shim.

1. Inspect `codex mcp list` and `codex mcp get pseudolife-memory` (or the
   plugin's MCP configuration). Keep one registration. Identify the exact
   executable; a retired Python client (a repo venv, a pipx or `pip --user`
   install) is not the native launcher or the plugin cache.
2. With that executable run `pseudolife-mcp doctor`. It reports the
   client's executable, its folder and version, health, instructions and tool
   annotations. It neither starts a daemon nor calls a bank tool. A healthy
   endpoint alone does not establish a working stdio handshake.
   - **Credential.** A shell without `PSEUDOLIFE_MCP_TOKEN` or
     `PSEUDOLIFE_MCP_TOKEN_FILE` borrows the token from the Claude Code
     registration (`~/.claude.json`, or under `CLAUDE_CONFIG_DIR`), else
     from the Codex one (`config.toml` under `CODEX_HOME`, default
     `~/.codex`). `credential_source` names which, and a daemon that
     requires a token with none found reports `BearerMissing`. A
     registration's token is for the address in that registration. If the
     shell names another one in `PSEUDOLIFE_MCP_DAEMON_URL`, the token is
     not used, and `saved_login` says whose it is and names both
     addresses. A Codex registration without an address is for
     `http://127.0.0.1:8765`, where Codex connects then.
   - **Board.** Its `board` line says whether the agent board is on for
     that environment's token, or the daemon's reason it is off.
   - **Coordination.** Its `coordination` snapshot separates daemon
     reachability, authenticated bearer admission, saved-instance
     registration and transport inventory. Select `--host codex` or
     `--host claude-code` to report that host's configured wake path; the
     default `generic` host reports unsupported idle wake.
     `--host claude-desktop` reports no session mailbox because its MCP
     process is shared across conversations. Wake configuration is never a
     delivery receipt. See the
     [coordination diagnostic quickstart](configuration.md#coordination-diagnostic-quickstart)
     for an optional saved-instance check and an isolated fixture proof.
   - **Failures.** An unreachable daemon report tells you to start it; a
     handshake timeout suggests checking MCP access and increasing
     `doctor --timeout` if needed.
   - **Startup instructions.** If the shim cannot fetch startup
     instructions within five seconds, it logs a sanitized stderr message
     and still initializes. Tool requests retain their own fresh upstream
     connections, but persistent authentication failures still need
     correction; reconnect after recovery to receive the startup guidance.
3. If the registration points at a Python interpreter (a pipx, `pip
   --user` or installer-managed Python client), rerun the installer: it
   moves the registration to the native launcher, backing up each file it
   changes. An editable or custom registration is preserved with a warning;
   point its command at the launcher by hand. If the native client's
   handshake fails while the daemon is healthy, `doctor` names the repair:
   `pseudolife-mcp update --clients-only --reinstall --tag <version>`.
4. Reconnect and ask for a real memory search and lesson search. Confirm the
   tools are callable in the new task; `doctor` only proves protocol inventory.
   Store a truthful decision and verify it from another task when testing writes.

For a daemon that may still be starting, add `startup_timeout_sec = 240`,
`tool_timeout_sec = 240`, and `required = true` to the existing MCP server
table. With `PSEUDOLIFE_MCP_NO_SPAWN=1` the shim waits 5 seconds for the
daemon, then starts from the handshake it cached for that URL; the tool
budget allows first-call model loading and leaves a margin beyond the
shim's 180-second operation deadline. Prewarm the daemon if the
initial model download takes longer. `required` waits for memory's initial
catalog and makes startup failure explicit. Codex otherwise has a 10-second
startup timeout and may assemble an optional catalog earlier. See
[official MCP configuration](https://learn.chatgpt.com/docs/extend/mcp?surface=cli).

### Discovery and approvals

Prefer the needed catalog at connection time. With `PSEUDOLIFE_MCP_TOOLSET`
unset the daemon defaults to `full`; the bundled compose file sets it to
`core`. Deployments can override that with a principal-specific tier map.
For clients that retain their initial catalog, the operator can explicitly
choose `codex:full` in `PSEUDOLIFE_MCP_TIER_MAP` for the intended identity and
then reconnect. Do not change the shared default or another principal simply
to discover one tool. A bearer principal takes precedence over writer identity;
check which identity the registration actually uses.

A September 2026 Codex check expanded core to full: the server listed 35 tools
(the full tier then; 38 today) and sent `list_changed`, but the running turn
retained its initial 22 callable tools (the core tier then; 24 today). That
verifies a current-turn limit only. After expansion, check a fresh
task/reconnection's actual callable catalog; do not infer success from the
server inventory or notification. Client `enabled_tools`/`disabled_tools`
filters can narrow it further.

All tools carry approval hints. Searches are read operations over claims;
access telemetry can still update. Explicit retention reinforcement and tools
mixing status with mutation (toolset, dream, graph review) are marked writes.
Destructive hints also cover replacing document chunks during reingestion and
replacing canonical facts through `memory_store` when auto-promotion is enabled.
Hints inform a client's `default_tools_approval_mode = "writes"`; they are not
authorization and do not override per-tool approval settings or managed policy.
An allow-once prompt does not guarantee durable approval. Inspect any existing
`tools.<tool>.approval_mode` override if prompts differ from the server default.
The installer and doctor do not change approval policy, with one exception:
Codex hook setup, when you approve the hooks, sets `memory_message` to
`"approve"` unless you already chose a value for it.

Codex can also filter tools **client-side, per project**: a project-scoped
`.codex/config.toml` (loaded for trusted projects only) may register the
server with an `enabled_tools` allow-list, exposing just a subset of the
memory tools to that one project (`disabled_tools` is the matching
deny-list, applied after it):

```toml
# <project>/.codex/config.toml — trusted projects only
[mcp_servers.pseudolife-memory]
command = "/home/<user>/.local/share/pseudolife-mcp/bin/pseudolife-mcp"
enabled_tools = ["memory_search", "memory_store", "memory_outcome"]
startup_timeout_sec = 20
tool_timeout_sec = 60

[mcp_servers.pseudolife-memory.env]
PSEUDOLIFE_WRITER_ID = "codex"
PSEUDOLIFE_MCP_NO_SPAWN = "1"
PSEUDOLIFE_MCP_DAEMON_URL = "http://127.0.0.1:8765"
PSEUDOLIFE_MCP_TOKEN_FILE = "/home/<user>/.pseudolife-mcp/<name>.token"
```

`command` is the native launcher's full path
(`%LOCALAPPDATA%\pseudolife-mcp\bin\pseudolife-mcp.exe` on Windows), and
`PSEUDOLIFE_MCP_TOKEN_FILE` names the owner-only file holding the daemon's
bearer; the token itself never goes in the config. Copy the values from
your global registration in `~/.codex/config.toml`, including any other
`env` keys it carries (`codex mcp get pseudolife-memory` lists the keys but
masks their values). The bare HTTP form (`url = "http://127.0.0.1:8765/mcp"` in place
of `command` and `env`) sends no token, so it works only against a daemon
with no bearer.

This complements the daemon's server-side
[toolset tiers](configuration.md#toolset-tiers): tiers key the roster to
the caller's identity for every session, while `enabled_tools` narrows it
further for a single project without touching the daemon. One operational
note: reconnect after registering a server and verify a real tool call in
the new task rather than relying on a config write.

## Gemini CLI

MCP wiring is first-class and scriptable (flags verified against Gemini CLI
0.57.0):

```bash
gemini mcp add -s user -e PSEUDOLIFE_WRITER_ID=gemini -e PSEUDOLIFE_MCP_NO_SPAWN=1 \
  -e "PSEUDOLIFE_MCP_TOKEN_FILE=<token-file>" \
  -e PSEUDOLIFE_MCP_DAEMON_URL=http://127.0.0.1:8765 \
  pseudolife-memory "$HOME/.local/share/pseudolife-mcp/bin/pseudolife-mcp"
# HTTP sends no token, so only for a daemon with no bearer:
gemini mcp add -s user -t http pseudolife-memory http://127.0.0.1:8765/mcp
```

`-s user` matters — Gemini defaults to *project* scope. The token file is
the owner-only file holding the daemon's bearer (the installer writes one in
the [folder of its bank](configuration.md#token-files-stored-for-an-address);
a paired machine uses the file pairing created); the token itself never goes on the command line.

**If an earlier installer replaced your Gemini CLI entry**, first select
the profile to repair. For `~/.gemini/settings.json`, unset `GEMINI_CLI_HOME`
in this shell. For another profile, set it to the folder containing that
profile's `.gemini` directory. `connect` checks only the active profile.

Run `pseudolife-mcp connect <address> --client gemini` with the original
bank's address. If you have a separate token file valid at that address,
add `--token-file <path>`. If you have no usable login, get a new
[pairing code](remote-bank.md#troubleshooting) and add `--read-code` instead.
Accept the plan only if it names the exact settings file you meant to
repair. Restore custom settings such as `timeout` or `trust` in that file's
`pseudolife-memory` entry.

> **Auth caveat:** since 2026-06-18 Google no longer serves individual-tier
> accounts (free, Google AI Pro, AI Ultra) through Gemini CLI — OAuth
> sign-in fails with `IneligibleTierError`, pointing at Antigravity as the
> migration path. The wiring above is auth-independent and stays correct,
> but to actually run sessions an individual account needs API-key auth
> (set `GEMINI_API_KEY`); enterprise Gemini Code Assist licenses keep
> working unchanged.

If you migrated to **Google Antigravity**, open it once to create
`~/.gemini/config`, or use a Google model in T3 Code once: T3 Code brings its
own copy of Antigravity, and the installer then creates that folder. T3 Code
takes the entry over from there at its next start of Antigravity, unless its
own settings file already names other servers; the installer and
`pseudolife-mcp doctor` then say which file that is. T3 Code writes no thread
titles or commit messages with an Antigravity that has an MCP server; if you
used a Google model for them, choose another one in its settings. Gemini CLI is
optional. For a bank on this computer, run the installer of release 0.32.0 or
newer; only releases after 0.35.0 find the copy in T3 Code. Antigravity needs
the `shim` transport. Name every app you use, because the list replaces the saved one. For
example, with Claude Code, Codex and Antigravity:

```bash
ops/install.sh --transport shim --client claude,codex,antigravity
# Windows: ops\install.ps1 -Transport shim -Client "claude,codex,antigravity"
```

For a bank on another computer, use step 2 below. Without a client list, an
unattended first install adds Antigravity when `~/.gemini/config` exists or
T3 Code's Antigravity has started without a Pseudolife entry. A rerun adds it
too, unless you chose the saved list yourself, by flag or at the prompt;
`pseudolife-mcp doctor` and `update` then say that it has no entry. The `all`
alias still selects Claude Code, Codex and Gemini CLI.

The installer writes a stdio entry in `~/.gemini/config/mcp_config.json`.
It sets `PSEUDOLIFE_WRITER_ID=antigravity`, `PSEUDOLIFE_MCP_NO_SPAWN=1`,
`PSEUDOLIFE_MCP_DAEMON_URL` and, for a protected bank,
`PSEUDOLIFE_MCP_TOKEN_FILE`. Only the file path belongs in the entry. Never
point a token file at a different bank. `update` and the installers keep its
login in [the folder of its bank](configuration.md#token-files-stored-for-an-address).

To use a bank at another address, run `pseudolife-mcp connect <address>`, as
for every other client ([Moving a client to a new
daemon](remote-bank.md#moving-a-client-to-a-new-daemon)); `move` does it by
itself. If Antigravity lost its login, [restore it](remote-bank.md#troubleshooting)
with `--client antigravity`. With a new pairing code, run this command
and enter the code when prompted.

An entry that you copied into T3 Code's own settings file is not changed by
`connect`, `move` or `update`. After one of them has changed the bank or the
login, copy the `pseudolife-memory` entry again, leave the other servers in
that file, and restart T3 Code.

```bash
pseudolife-mcp connect <address> --read-code --client antigravity
```

If Antigravity already works with your bank, you have nothing to do, even when
an installer run names a custom entry. If it does not work yet and `connect`
leaves the entry alone:

1. Remove `pseudolife-memory` from `mcpServers` in
   `~/.gemini/config/mcp_config.json`. Leave the other servers. If you added
   settings of your own to the entry, keep a copy of it.
2. **Bank on this computer:** run the installer as above. If you keep a token
   map of your own (`PSEUDOLIFE_MCP_TOKENS`), it needs one token for
   `antigravity`. If you deployed the bank with your own Compose stack, use
   [its client command](install-and-move.md#deploy-and-connect-clients) with
   `--client antigravity` and a token file that the bank still accepts.

   **Bank on another computer:** run `pseudolife-mcp invite <new-name>` there,
   with a name that you have not used before. It prints a pairing code. Then
   run this here, with your own values for `<url>` (the bank's address),
   `<code>` and `<new-name>`:

   ```bash
   ops/install.sh --client-only --daemon-url <url> --client antigravity --pairing-code <code> --token-file ~/.pseudolife-mcp/<new-name>.token
   # Windows: ops\install.ps1 -ClientOnly -DaemonUrl <url> -Client antigravity -PairingCode <code> -TokenFile "$HOME\.pseudolife-mcp\<new-name>.token"
   ```

3. Refresh the MCP servers in Antigravity, as described next.

A running Antigravity picks the file up from the refresh button in
Settings → Customizations → Installed MCP Servers, and asks per-tool
approval on first use. Verified live 2026-08-31: tools discovered, search
and fact writes round-tripped, writes attributed as writer `antigravity`.

**If a run says `Interrupted Antigravity recovery`:** an earlier run was
stopped while it changed `mcp_config.json`, and Antigravity may have saved its
own settings at that moment. Where no such save can be lost, the next run of
`update`, `connect` or the installer finishes the change by itself. Otherwise it
leaves the file alone and names a folder,
`~/.gemini/config/.client-native-backup-<id>`. Then:

1. Quit Antigravity. If `~/.gemini/config/mcp_config.json` is there, copy it to
   a place outside `~/.gemini/config`.
2. Compare it with the files in that folder, which are earlier or later versions
   of it. Not all of them are always there: `observed` is what the stopped run
   had read, `previous` is the version that it replaced, `pending` is its new
   version or the replaced one, and `contested` is one that it took out again. On Windows the new
   version can also lie beside the folder, as `.client-native-pending-<id>`.
3. Make `mcp_config.json` the version that you want, with every server you use.
   If it is missing, copy that version to this name.
4. Move the whole folder out of `~/.gemini/config`, and keep it until
   Antigravity works again.
5. Run the same command again, then refresh the MCP servers as above.

`PSEUDOLIFE_MCP_NO_SPAWN=1` belongs on Docker-tier shim registrations
(every provider): it makes the shim wait for the compose container, and
keeps it from starting a daemon of its own even where
`PSEUDOLIFE_MCP_SERVE_COMMAND` names one.

The installer sets up no hooks for Gemini CLI, so the standing file supplies
the policy: the installer appends the block to `~/.gemini/GEMINI.md`
(Gemini's default context file on a stock install; it also reads `AGENTS.md`
where that has been configured as the context file name).

## Other MCP agents (Cursor, Windsurf, Zed, Copilot CLI, …)

With `generic` in its `--client` list, the installer prints two `mcpServers`
shapes (in Zed, the key is `context_servers`), plus the usual config homes
per tool. For a bank on this computer, name
your other apps in that list too, because it replaces the saved one.

- **stdio shim**: per-session identity. It needs the `pseudolife-mcp` client
  on `PATH` or by its full path in `"command"`: the native client the
  installers set up.
- **plain HTTP**, which sends no token, so it works only against a daemon
  with no bearer.

The printed stdio shape carries no credential either. For a daemon with a
bearer, which is the default install, add the token file and daemon URL to
its `env`:

```json
{
  "mcpServers": {
    "pseudolife-memory": {
      "command": "/home/<user>/.local/share/pseudolife-mcp/bin/pseudolife-mcp",
      "env": {
        "PSEUDOLIFE_WRITER_ID": "mcp-client",
        "PSEUDOLIFE_MCP_NO_SPAWN": "1",
        "PSEUDOLIFE_MCP_DAEMON_URL": "http://127.0.0.1:8765",
        "PSEUDOLIFE_MCP_TOKEN_FILE": "/home/<user>/.pseudolife-mcp/<name>.token"
      }
    }
  }
}
```

`PSEUDOLIFE_MCP_TOKEN_FILE` names an owner-only file holding the bearer
(one the installer or pairing wrote; see
[adding a machine](remote-bank.md#adding-a-machine-invite-and-pair)), never
the token itself. A local install that wires only `--client generic` writes
no token file for it: reuse another client's file, or pair one.

These agents get the tools and the server `instructions` field. There is no
hook layer to wire, so the installer appends the standing block to
`~/AGENTS.md`, or to the file you name (`--agents-file <path>`). Writes
arrive as the neutral `mcp-client` writer unless you set
`PSEUDOLIFE_WRITER_ID` in the server's `env`.

## Registering an agent by hand

The installer writes every registration on this page. These are the same
registrations by hand, for an agent it did not set up or a machine where
you keep your own configuration. In each of them:

- `<launcher>` is the full path of the native client that the installer
  set up: `~/.local/share/pseudolife-mcp/bin/pseudolife-mcp`, or
  `%LOCALAPPDATA%\pseudolife-mcp\bin\pseudolife-mcp.exe` on Windows. Do not
  install the client with pip: PyPI stops at 0.27.0, the retired Python
  client.
- `<token-file>` is an owner-only file that holds only the daemon's bearer
  token. The installer keeps it in the
  [folder of its bank](configuration.md#token-files-stored-for-an-address);
  a stack that you deployed yourself has its `client.token`. The client
  reads the file on each call, so the token never appears in a registration.
- `PSEUDOLIFE_MCP_NO_SPAWN=1` belongs on every registration: the client
  then never starts a daemon of its own. It waits up to 5 seconds for the
  daemon, and otherwise starts without memory and keeps retrying.

### Claude Code

```bash
claude mcp add --scope user pseudolife-memory \
  -e PSEUDOLIFE_WRITER_ID=claude-code -e PSEUDOLIFE_MCP_NO_SPAWN=1 \
  -e PSEUDOLIFE_MCP_TOKEN_FILE=<token-file> \
  -e PSEUDOLIFE_MCP_DAEMON_URL=http://127.0.0.1:8765 "--" <launcher>
```

Keep the quotes around `"--"`: without them, PowerShell does not pass the
`--` on to an app that npm installed. The same holds for Codex below.
`--scope user` registers it for every project; drop it to register for the
current project only. The installer also sets
`PSEUDOLIFE_AGENT_STATE_DIR=~/.pseudolife-mcp/claude-code-agents`, which
keeps a resumed session's address on the agent board.

With the [plugin](../../plugin/README.md), also set
`PSEUDOLIFE_MCP_TOKEN_FILE` and `PSEUDOLIFE_MCP_DAEMON_URL` in the `env`
block of `~/.claude/settings.json`, because the plugin's hooks read Claude
Code's own environment and not the registration. The plugin itself is two
commands inside Claude Code:

```text
/plugin marketplace add https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
/plugin install pseudolife-memory@pseudolife-mcp
```

Direct HTTP needs no client on the machine, but concurrent sessions then
share one episode identity, so it fits a single session best. This bare
form works only against a daemon with no bearer token, which the installer
never sets up:

```bash
claude mcp add --transport http --scope user pseudolife-memory http://127.0.0.1:8765/mcp
```

The same as JSON goes into `~/.claude.json` under the top-level
`mcpServers` key for every project, or into a `.mcp.json` at a project's
root for that project:

```json
{
  "mcpServers": {
    "pseudolife-memory": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp"
    }
  }
}
```

For a daemon that requires a token, add a `headers` key to that entry:
`"headers": { "Authorization": "Bearer <your-token>" }`. That stores the
token itself in the file, which the client's token file avoids.

### Claude Desktop

Name `claude-desktop` in the installer's `--client` list. For a bank on
this computer, name your other apps too, because the list replaces the
saved one:

```bash
ops/install.sh --client claude,claude-desktop      # Windows: ops\install.ps1 -Client "claude,claude-desktop"
```

For a bank on another computer, use
[one run for each app](remote-bank.md#with-the-installer-client-only-path).

Desktop has no `mcp add`: its servers are in `claude_desktop_config.json`
([where it is](#claude-desktop)). The entry by hand:

```json
{
  "mcpServers": {
    "pseudolife-desktop": {
      "command": "<launcher>",
      "env": {
        "PSEUDOLIFE_WRITER_ID": "claude-desktop",
        "PSEUDOLIFE_MCP_NO_SPAWN": "1",
        "PSEUDOLIFE_MCP_DAEMON_URL": "http://127.0.0.1:8765",
        "PSEUDOLIFE_MCP_TOKEN_FILE": "<token-file>"
      }
    }
  }
}
```

Both paths have to be absolute, because Desktop starts the client with
almost none of your environment; in JSON on Windows, double each
backslash. After any edit, quit Desktop fully from the tray or menu-bar
icon and start it again: closing the window does not reload the file.

### Codex

Give Codex a token file of its own: with a token per principal, another
client's file would make Codex act as that client.

```bash
codex mcp add pseudolife-memory \
  --env PSEUDOLIFE_WRITER_ID=codex --env PSEUDOLIFE_MCP_NO_SPAWN=1 \
  --env PSEUDOLIFE_MCP_TOKEN_FILE=<token-file> \
  --env PSEUDOLIFE_MCP_DAEMON_URL=http://127.0.0.1:8765 "--" <launcher>
```

Over HTTP, with no client on the machine, Codex sends the bearer from an
environment variable:

```bash
codex mcp add pseudolife-memory --url http://127.0.0.1:8765/mcp \
  --bearer-token-env-var PSEUDOLIFE_MCP_TOKEN
```

Or the same entry in `~/.codex/config.toml`:

```toml
[mcp_servers.pseudolife-memory]
url = "http://127.0.0.1:8765/mcp"
bearer_token_env_var = "PSEUDOLIFE_MCP_TOKEN"
```

For either HTTP form, export `PSEUDOLIFE_MCP_TOKEN` in the environment
that starts Codex. The token stays out of `config.toml`, and Codex reads
it when it connects. Without `--bearer-token-env-var` the registration
works only against a daemon with no bearer token.

### Gemini CLI and other agents

The commands for Gemini CLI are under [Gemini CLI](#gemini-cli), and the
JSON for any other agent under
[Other MCP agents](#other-mcp-agents-cursor-windsurf-zed-copilot-cli-).

### The standing instructions by hand

The block in [`examples/CLAUDE.memory.md`](../../examples/CLAUDE.memory.md)
teaches the loop: recall at the start (`memory_search`,
`memory_lesson_search`, `memory_fact_get`, `memory_world_search`), capture
as you go (`memory_store` with an honest `origin`, `memory_fact_set` for
canonical facts, `memory_world_set` for cited external facts,
`source="status"` for verbose logs, so that they stay out of the dream),
and reflect at the end (`memory_outcome`, with `used_ids` naming the hits
that you really used).

`ops/install.sh --instructions append` writes it where it is not already
present, but not for Claude Code while its plugin is switched on for all
projects: the plugin then gives each session a short version. With
[`memory_policy.variant: none`](configuration.md#startup-memory-policy-memory_policy)
it gives none, and with `full_separate_hook` the full text, which then needs
no block. To add the block by hand, first check that the file has no such
block, then, from a checkout:

```bash
cat examples/CLAUDE.memory.md >> ~/.claude/CLAUDE.md
cat examples/CLAUDE.memory.md >> ~/.codex/AGENTS.md
cat examples/CLAUDE.memory.md >> ~/.gemini/GEMINI.md
```

```powershell
Add-Content "$env:USERPROFILE\.claude\CLAUDE.md" (Get-Content examples\CLAUDE.memory.md -Raw)
Add-Content "$env:USERPROFILE\.codex\AGENTS.md" (Get-Content examples\CLAUDE.memory.md -Raw)
```

A project's own `CLAUDE.md` or `AGENTS.md` works the same way.

### Check a registration

- `claude mcp list` should show `pseudolife-memory` as connected. In a
  folder that you have not trusted, Claude Code shows `Not checked`
  instead.
- `codex mcp list` should list it as `enabled`; Codex does not test the
  connection there.
- `gemini mcp list` should list it.

Then ask the agent to *"store a memory that this install works"*, run
`pseudolife-mcp console`, and look for the note in the Stream view.

## The AGENTS.md standard

`AGENTS.md` is the cross-vendor standard for standing agent instructions
(launched by OpenAI in 2025, since transferred to the Linux Foundation's
Agentic AI Foundation; read by 30+ agents including Codex, GitHub Copilot,
Cursor, Gemini CLI, Zed, and Windsurf). A per-project `AGENTS.md` carrying
the memory block reaches almost every agent at once. Claude Code is the
holdout — it reads `CLAUDE.md` — but a `CLAUDE.md` whose **first line is
`@AGENTS.md`** imports the shared file, so one copy serves every tool:

```text
@AGENTS.md
```

## Writer ids

Each first-class provider's shim registration carries its own
`PSEUDOLIFE_WRITER_ID` (`claude-code` / `claude-desktop` / `codex` /
`gemini` / `antigravity`), which the shim forwards as the `X-PL-Writer`
header — so a shared bank can tell which agent wrote what, and toolset tiers
can be keyed per client. HTTP registrations cannot carry env; there the daemon-side
default in `ops/.env` applies (the installer sets it to the single selected provider's id, or the
neutral `mcp-client` for multi-provider and generic installs). Details:
[session identity](configuration.md#session-identity) and
[toolset tiers](configuration.md#toolset-tiers).
