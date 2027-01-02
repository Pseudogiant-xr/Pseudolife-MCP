# Install and move

Use the [installer](../../README.md#quickstart) for a Docker bank:
`ops/install.sh` on Linux/macOS or `ops/install.ps1` on Windows. The lite
tier (a pip install with an embedded PostgreSQL bank) is retired: a machine
that still holds a lite bank moves it first with
[Move a lite bank to Docker](configuration.md#move-a-lite-bank-to-docker),
because the installer refuses it until then. To relocate an
existing Docker bank, use [`pseudolife-mcp move`](remote-bank.md#moving-a-bank)
from its current host. Install the destination first and review `--dry-run`.
Never hand-write or flatten a compose file to install or move a bank.

## What an install consists of

One **memory daemon** owns the bank and serves MCP over streamable HTTP at
`http://127.0.0.1:8765/mcp`. **PostgreSQL 18 with pgvector** is the durable
source of truth; the daemon keeps a copy in memory that it loads at startup
and writes through. Both run in Docker and restart with Docker, so no logon
task is needed. Each agent session attaches through the `pseudolife-mcp`
client, a small program on the host that the agent starts over stdio (the
"shim"). It gives each session an identity of its own, which concurrent
sessions need.

```text
Claude Code session ─┐
Codex session ───────┼─ pseudolife-mcp ──► memory daemon ──► PostgreSQL + pgvector
another machine ─────┘  client (stdio),    (single writer,   (Docker volume)
                        one per session     in Docker)
```

A single writer means that concurrent sessions cannot overwrite each other,
and every write is a transaction, so a crash cannot leave half a bank.

- **The single writer is enforced.** The daemon holds a PostgreSQL
  advisory lock, the *writer lease*, on its bank. A second daemon cannot
  open the bank: it serves no memory, its `/health` reports `degraded` and
  names the holder, and it retries. A script or eval that opens the live
  bank through the service is refused the same way. Stop the daemon before
  any offline maintenance that opens the bank.
- **A failed load serves nothing.** If the bank fails to load at startup,
  the daemon serves nothing rather than a partly loaded bank, and `/health`
  reports `degraded` with the reason in `not_ready` until a retry succeeds.

On top of the stored notes sit the canonical layers (current facts, world
facts, lessons and their time stamps:
[the memory model](memory-model.md)), joined to a typed knowledge graph
([retrieval and the graph](retrieval.md)). Where the data lives and how to
back it up: [Configuration: data layout](configuration.md#data-layout).

Other machines can use the same bank through a client-only install that
runs just the client:
[Sharing one bank across machines](remote-bank.md).

## What the installer asks

A first install at a terminal asks, in this order:

1. **Where the memory bank lives:**
   - on this machine (the default);
   - on another machine that already runs it: a client-only install, which
     asks for the daemon's URL and for a pairing code from
     `pseudolife-mcp invite`, or a token;
   - on this machine, with other machines connecting to it
     ([Sharing one bank across machines](remote-bank.md)).
2. **Which agents to connect.** You can choose several; Enter takes Claude
   Code. The installer then prints what each chosen agent gets: a session
   briefing, a note per turn, a standing file.
3. **The preflight** runs next. It is not a question: it checks the
   machine and prints one exact fix for each thing that is missing,
   Docker's Compose v2 and buildx plugins included.
4. **Which dream extractor** turns notes into facts. Enter takes `sidecar`
   ([the modes](dreaming.md#extractor-modes-and-dreamer-models)). An
   `endpoint` mode then asks for the server's URL and the model's name, and
   a `claude-` or `openai-` mode asks which model.

After the stack has started, it can ask a few more, each only where it
applies:

| Question | Asked when | Answer by flag |
|---|---|---|
| Remove the old hooks from `~/.claude/settings.json`? | The Claude Code plugin is installed and an earlier install's hooks are found | `--claude-legacy-hooks remove\|keep` |
| Codex: automatic hooks, standing instructions only, or skip? | Codex is selected | `--codex-hooks skip`, `--codex-hook-trust yes\|no` |
| Append the standing instructions to `~/.gemini/GEMINI.md`, or to which file for another agent? | Gemini CLI or a generic agent is selected, and the block is not there yet | `--instructions append\|skip`; `--agents-file <path>` for a generic agent |
| Add this `ufw` rule now? | Linux, a CLI shim extractor, and the firewall keeps the daemon's container from the shim | `--firewall-rule yes\|no` |
| Run `expose tailscale` now? | The bank is on this machine with others connecting | none |
| Set up maintainer passkeys? | A bank on this machine, with no passkeys yet | none |
| A daily job that updates the client? | A client-only install, not on macOS | `--client-update-schedule yes\|no\|HH:MM` |

Each PowerShell flag has the same name in its own form (`-CodexHooks skip`,
`-Instructions append`). A rerun of a local install asks nothing, also at a
terminal: it reuses the choices that the first run recorded.

**Choosing the agents by flag:**

```bash
ops/install.sh --client codex                  # Windows: ops\install.ps1 -Client codex
ops/install.sh --client claude,codex,gemini    # several
ops/install.sh --client generic                # another MCP agent (Cursor, Windsurf, Zed, ...)
```

For a bank on this computer, name every app you use: the list replaces the
saved one.

## What the installer sets up

After the extractor choice, the installer:

1. writes its settings to `ops/.env`, and creates a bearer token there when
   none is set (owner-only, never printed);
2. brings the stack up;
3. installs the Claude Code plugin (or, without it, hooks in
   `settings.json`) and the Codex hooks, for the agents you chose;
4. registers the `pseudolife-mcp` client with each agent, with a writer id
   per agent and an owner-only token file. `--transport http` cannot carry
   the token: the installer refuses it, or reports that agent as not set
   up;
5. checks the daemon's health;
6. prints, for each agent, what was set up and what that agent's platform
   cannot support, then a line that says whether the agent board is on or
   why it is off (`pseudolife-mcp doctor` says the same);
7. on a first install at a terminal, opens the Console in your browser
   (`pseudolife-mcp console`, which other runs name instead of running).

You can run the installer again at any time, and `--extractor <mode>`
switches the extractor. If an app stays disconnected, check whether
[Docker could verify the bank's address](configuration.md#token-files-stored-for-an-address)
or [the program the app starts is missing](configuration.md#missing-launcher).

**The agent board and the token.** The token that step 1 creates also turns
the [agent board](configuration.md#turning-the-board-on) on. A rerun on an
existing install adds the token file to the Claude Code registration in
place. `--no-token` / `-NoToken` is refused, because an install needs a
bearer token; `--no-token=0` / `-NoToken:$false` clears a `--no-token` that
an earlier run recorded. `pseudolife-mcp doctor --host codex` (or `--host
claude-code`) prints a compact view of one agent's connection to the board
([coordination diagnostic quickstart](configuration.md#coordination-diagnostic-quickstart)).

**Codex, Gemini CLI and other agents.** What the Codex choice sets up, how
its hooks are approved, and where the standing instructions go for agents
without hooks: [Providers](providers.md#codex-specifics).

## Unattended install

**An agent asks you first.** A first install on this computer decides about
many GB of disk and about where your notes go. So when nobody can answer (no
terminal on stdin) and the command line makes no choice, the installer changes
nothing, prints the questions with the flag for each answer, and exits with
status 2. The agent puts them to you and runs the installer again with your
answers, for example:

```bash
ops/install.sh --yes --client claude,codex --extractor claude-only --codex-hook-trust yes
# Windows (pwsh 7+):
# ops/install.ps1 -Yes -Client claude,codex -Extractor claude-only -CodexHookTrust yes
```

`--yes` / `-Yes`, `PSEUDOLIFE_UNATTENDED=1` or `--extractor` / `-Extractor` is a
choice, and what you leave out then takes its default from the table below. A
run with `--client-only` or another computer's address, and a rerun on the
computer that runs the bank, do not stop at the questions.

**What selects unattended mode.** `--yes` / `-Yes`, `PSEUDOLIFE_UNATTENDED=1`,
and no terminal on stdin. A pseudo-terminal does not identify an agent: set
that environment variable or pass the flag when no person can answer. The
header says "Unattended install", and each default choice is reported.

**How it ends.** The last lines name the apps that are set up, what the
installer cannot check for you, and then either "Done." or what still needs
you, one line for each point. The exit status
says the same:

| Status | Meaning |
|---|---|
| 0 | Everything is set up |
| 5 | It is set up, and the list at the end says what still needs you |
| 2 | Refused; nothing was changed. A client download already made is kept in `~/.pseudolife-mcp/downloads` |
| 1 | It failed after something may have changed, for example during a download; run it again after the fix that it names |

**What it does not grant.** These options take documented defaults; they do
not grant consent to an optional firewall rule, exposure, hook trust or
scheduled jobs.

**The defaults, and what overrides each:**

| Choice | Unattended default | Override |
|---|---|---|
| Extractor | The CPU sidecar on a fresh local install, which is refused when Docker reports 4 GiB of memory or less. A client-only install has no extractor choice. | `--extractor` / `-Extractor` |
| Clients | Omitted `--client` / `-Client` selects installed Claude, Codex and Gemini CLIs, and Google Antigravity (`shim` transport only) when `~/.gemini/config` exists or T3 Code's own Antigravity has started without a Pseudolife entry, or `generic` when none are found. A rerun of a local install starts from its saved list, and adds Antigravity when it is found that way and the list was detected ([Antigravity](providers.md#gemini-cli)). | Explicit client flags. Bank on this computer: name every app you use, because the list replaces the saved one. Bank on another computer (client-only install): [one run for each app](remote-bank.md#with-the-installer-client-only-path) |
| Existing legacy hooks | Kept. | `--claude-legacy-hooks remove` / `-ClaudeLegacyHooks remove` |
| Codex hooks | They receive no trust, and the end of the run lists that as open (status 5). | `--codex-hook-trust yes` / `-CodexHookTrust yes`; or choose `--codex-hooks skip --instructions append` for standing instructions |
| Gemini and generic standing instructions | Their standing-instruction prompt's Enter default: append to `~/.gemini/GEMINI.md` or `~/AGENTS.md`. | `--instructions skip` / `-Instructions skip` skips that choice |
| An `ask` firewall rule | Skipped with the finishing command. | On Linux, `--firewall-rule yes` authorizes that rule |
| An `ask` client-update schedule | Skipped with the finishing command. | Client-only `--client-update-schedule yes\|HH:MM` opts into its timer |

The Console is not opened; the summary prints `pseudolife-mcp console`.
The tunnel was retired: `--tunnel` / `-Tunnel` is refused before the host
changes. See [Tunnels](tunnels.md) to remove one that an earlier release
set up.

**Reruns:**

- A rerun asks nothing and reuses the installer choices recorded in
  `ops/.env`; explicit flags override them. The hook trust, firewall and
  schedule answers are not recorded: pass those flags again.
- Reruns preserve unchanged managed files and client runtimes, and skip
  Docker startup and build when the checkout, the configuration and the
  running images match the last healthy install. Stopped containers use
  existing images.
- Older endpoint and CLI-shim configurations are recovered from their
  managed settings and shim autostart records. If an older local endpoint
  named `extractor` has no record identifying its family, repeat its
  original extractor flags once; the installer preserves the configuration
  instead of guessing a CLI family from the port.
- Docker reruns also check stack ownership, recorded volumes, credentials
  and ports before changing anything; `--yes` does not bypass these
  refusals. Use [Installer refusals](#installer-refusals) when preflight
  stops.

**An existing remote bank.** Use `--client-only --daemon-url <url>` with
`--token-file <existing-path>` or `--pairing-code <code>` (PowerShell:
`-ClientOnly`, `-DaemonUrl`, `-TokenFile`, `-PairingCode`). To create a new
private token file, use `--token-file <new-path> --read-token` and supply
the token through stdin; PowerShell uses `-TokenFile <new-path> -ReadToken`
with the same stdin requirement. An unattended run refuses terminal token
input instead of waiting for it. Name one app with `--client` / `-Client`, and
use [one run for each app](remote-bank.md#with-the-installer-client-only-path):
a run gives its one token file to every app that it sets up.

## Linux and Docker Engine notes

**The `docker` group.** On Linux with Docker Engine, your user must be in
the `docker` group: `sudo usermod -aG docker $USER`, then log out and in
again. The preflight checks this. Membership of that group is equivalent to
root on the machine; the README has the warning and the way round it,
under [What it needs](../../README.md#what-it-needs).

**buildx.** Docker Engine also needs the buildx plugin, which Docker
Desktop bundles: the Dockerfiles' `RUN --mount` caches need BuildKit, and
without buildx the build stops with "the --mount option requires BuildKit".
The preflight fails without it and prints the install line for each distro:

- Arch: `sudo pacman -S docker-buildx`
- Debian or Ubuntu with Docker's repository, or Fedora:
  `docker-buildx-plugin`

**Host firewall.** In the Claude and Codex CLI shim extractor modes on
Linux, `ops/install.sh` also checks that the daemon's container reaches the
shim on the host. A host firewall such as ufw can drop that traffic, and
dreams then pause (or fall back to the sidecar) while the shim itself looks
healthy. The summary marks `[!] Extractor shim`, and a warning above it
names the cause.

When ufw is enabled with a dropping input policy, that warning names the
narrowest rule:

```text
sudo ufw allow from <the daemon's network> to <docker0 address> port <shim port> proto tcp comment 'pseudolife dream shim'
```

`--firewall-rule ask|yes|no` (default `ask`) decides whether to add it:

- `ask` offers it once at a terminal on a first install, defaulting to no,
  and probes again once the rule is added. A rerun does not ask: pass
  `--firewall-rule yes`;
- an unattended run changes no firewall unless given `--firewall-rule yes`,
  and prints the command instead.

`ops/install.ps1` has no equivalent: the check and the flag are Linux-only.

## What it takes on disk

What each part keeps on disk once it is installed:

| Part | Size |
|---|---|
| The daemon's image | about 0.3 GB (measured 2026-11-10) |
| The daemon's pinned models, downloaded once into their own volume | about 2.5 GB |
| The PostgreSQL image, downloaded at install | about 0.6 GB (measured 2026-08-20) |
| The extractor sidecar's image | 1.2 GB (measured 2027-01-01) |
| The extractor sidecar's model, downloaded once into its own volume | 5.3 GB |
| The `pseudolife-mcp` client | about 18 MB as a download (release 0.33.0, Linux) |

`claude-only`, `openai-only` and `endpoint` run no sidecar: such an
install is ~6.5 GB lighter. Your memory itself is in the two data volumes and grows with what the agents store.

The installer needs free disk before it starts: the measured figures
for a whole install are in the README, under
[What it costs](../../README.md#what-it-costs). What the installer asks
for, part by part, is in the disk table under
[Daemon engine](#daemon-engine).

## Daemon engine

The daemon and PostgreSQL run in Linux containers on x86_64 (amd64)
and arm64. Use Docker Engine on Linux or Docker Desktop on x64 Windows,
an Intel Mac or an Apple silicon Mac. Docker selects the native release
image from the same version tag on either architecture.

On ARM, the installer and updater check the selected release's
`RELEASE-READY.json` for both `linux/amd64` and `linux/arm64`.
The installer pulls the daemon's and PostgreSQL's images, as on x86_64. A
release update that recreates PostgreSQL pulls its published
image after checking the Compose definition. For each release image
they pull, the installer and updater check that Docker selected Linux
arm64 and that the repository digest matches the release's image index.
Leave `DOCKER_DEFAULT_PLATFORM` unset so Docker can
select the native image. Older releases with only amd64 images
cannot host a native ARM bank. Choose a release with both images or
[connect to a bank on another computer](remote-bank.md#with-the-installer-client-only-path).
The hosted Mac checks exercise the client against a daemon built from
source. They do not verify Docker Desktop's image selection on Apple silicon.

**Memory.** What a host needs depends on the extractor mode, because the
default mode, `sidecar`, runs a bundled local model beside the daemon. The
measured reference points (fresh Linux x64 hosts, 2 CPUs, no swap, watched
for ten minutes after the install, November 2026):

- With the sidecar, a 4 GiB host crash-looped (the kernel killed the daemon
  and the model server in turn) and a 10 GiB host held.
- Without it (`claude-only`, `openai-only`, `endpoint`), the daemon alone
  held on 4 GiB.
- Sizes between 4 and 10 GiB, load from extraction or dreams, and swap were
  not measured.

The installers read Docker's memory before anything is pulled (`docker
info`, which under Docker Desktop is its VM's memory, the limit that
applies), rounded to the nearest GiB:

- On a host of 4 GiB or less, an install that would take the default
  `sidecar` because no mode was given is refused before anything changes.
  The refusal names the modes that run no sidecar, or `--extractor sidecar`
  (`-Extractor sidecar`) for a host that can carry it (swap, or a lighter
  sidecar model as [Dreaming](dreaming.md) describes).
- On such a host, a sidecar mode (`sidecar` or any `-fallback` mode) given
  by flag, chosen in the menu or recorded by an earlier run goes on with a
  warning instead.
- Between 4 and 10 GiB a sidecar install goes on with a one-line note, and
  so does a daemon-only install below 4 GiB.
- A host whose memory Docker does not report is not checked.

**Disk.** Before anything is pulled or built, the installers compare what the
chosen extractor mode needs at its peak with the free space where Docker keeps
its data. A first install, or a switch to the local extractor, that does not
fit is refused, with both numbers and the modes that need less.

| What is still to be installed | Free disk asked for | Peak use |
|---|---|---|
| The daemon and PostgreSQL (every mode) | 6 GB | 5.1 GB |
| The local extractor (`sidecar` and the `-fallback` modes), in addition | 7 GB | 6.5 GB |

- The daemon's figures were measured on 28 December 2026 on Ubuntu 24.04 with
  Docker 29.1.3, the local extractor's on 1 January 2027 with Docker 29.
- Whatever the mode, have 9 GB free: later steps refuse below 8 GiB on the disk
  of your home folder, and a backup before an update needs the same.
- What the host already has is not asked for again, so a rerun on an installed
  host is not refused for space it does not use.
- With an extractor image from an older release, which has the model inside, the
  installer copies the model into its volume and then removes that image. It
  needs 7.3 GB free for the second copy; with less, the extractor stays on the
  old image and the installer says so
  ([the sidecar's model](dreaming.md#the-sidecars-model)).
- The installer says what it can need, and goes on, where it cannot tell
  exactly: after an install that broke off, with a
  `docker-compose.override.yml` of your own that changes the extractor (it may
  use a smaller model), with Docker Desktop (its data is on a virtual disk of
  its own), a remote Docker, Docker's images and volumes on two disks, or a
  containerd that was started with options of its own.

**The extractor's service (Linux).** The modes that ask Claude Code or Codex
(`claude-only`, `openai-only` and the `-fallback` modes) run a small service
on this computer, which `install.sh` registers with `systemd --user`. It
checks that before anything is pulled:

- On a first install with an `-only` mode, a computer where `systemctl --user`
  does not answer is refused. The refusal says what to do and names the modes
  that do not depend on the service.
- A `-fallback` mode, whose bundled model does the work meanwhile, and a rerun,
  also after `docker compose down`, go on with a warning. There you can start
  the service by hand, with the command that the run prints at its end.

`install.sh` on Linux and `install.ps1` also warn when a mode uses Claude Code
and it does not look signed in for that service: in your `~/.claude` folder,
not only in the shell's environment. Sign in, and rerun the installer if the
run has ended by then. Notes are kept meanwhile.

**A new install.** A new Docker install runs the Rust daemon, from the image
the checkout's release publishes. Before any container starts, it:

1. checks free disk space;
2. pulls that image;
3. downloads the pinned models (about 2.5 GB, once, into their own
   `pseudolife_rust_models` volume, which stays out of every backup).

It records the selection once the daemon reports ready at that release.
`--engine rust` names the same engine explicitly.

The Python daemon is retired, so no install takes it. The install refuses
with the cause and its fix, and starts nothing:

- without a bearer token (`--no-token`, or `--transport http` with no token
  set);
- when the release publishes no Rust image, or its models cannot be
  downloaded.

`--engine python` (Windows: `-Engine python`) is refused.

**A host that already has a daemon or a bank.** The installer refuses these
before anything changes:

- **A host whose Python daemon runs.** Move it to Rust first with
  `PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update` (on Windows
  `$env:PSEUDOLIFE_SHIM_ENGINE = 'native'` first; a native client older than
  0.26.0 runs `pseudolife-mcp update --clients-only` first), which backs up
  the bank, moves it and checks it, then rerun the installer.
- **A host whose Python daemon answers `/health` without reporting itself
  healthy** (a 503 included). It is told to restore its health first
  (`docker logs pseudolife-mcp-daemon` shows why), because update moves only
  a healthy daemon.
- **A host whose Python daemon is stopped, and a bank volume no daemon
  runs.** The installer no longer starts the retired daemon that checks and
  moves a bank. Start that daemon with its own compose file, move a Python
  one with `PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update` (on Windows
  `$env:PSEUDOLIFE_SHIM_ENGINE = 'native'` first; a native client older than
  0.26.0 runs `pseudolife-mcp update --clients-only` first), then rerun.

A bank volume the installer itself created for an install that never
finished (`ops/.env` records no finished install) is not refused: a rerun
finishes that install.

**Updating a host still on the Python daemon.** A release-mode
`pseudolife-mcp update` moves a Docker host still on the Python daemon to
the Rust daemon: the Python daemon is retired and gets no more fixes, so no
release update keeps it, whatever an earlier `--engine python` recorded. An
ordinary update makes the move from a script, an SSH command or an agent's
shell too.

Before it downloads the models or backs anything up, the update asks the
Rust image whether it supports this bank's configuration
(`pseudolife-daemon check-config`: a non-default reranker or embedding
model, for instance, is not). If that check, or anything else before the
backup, refuses, the update removes what it pulled for the move and stops
with the refusal and its fix; the Python daemon keeps running as it was, and
the next update tries again once the cause is fixed. A release that
publishes no Rust image is refused the same way.

These do not make the move, or are refused:

- The scheduled `--unattended` update does not make the move: on a Python
  host it holds and asks for one attended `pseudolife-mcp update`.
- `--no-backup` is refused on a Python host.
- `--engine python` is refused in release mode. A checkout deploy refuses it
  too, before any backup, unless the checkout predates 30 November 2026 and
  still has `ops/Dockerfile.daemon`; the refusal names
  `pseudolife-mcp update --engine rust --checkout <repo>` instead.

The one run that stays on Python is the explicit bearer handover
(`--allow-auth-change`): the move needs a bearer, so a Python daemon that
runs without one first gets it that way, and the next attended update moves
the host. That handover names `--tag 0.25.1`, the last release that
publishes the Python daemon image (a newer tag fails at the pull with
nothing changed); a Python daemon newer than 0.25.1 was built from a
checkout and takes the checkout handover from a checkout at its own version
tag
([Changing daemon bearer settings](configuration.md#changing-daemon-bearer-settings)).

**Direct upgrades.** The floor for direct upgrades is 0.28.0. Check the
whole installation. Even with a newer daemon, a host can still have a
Python client or a restored bank that needs a legacy import. Releases
published after 1 February 2027 may require hosts below the floor or
still in one of these older states to upgrade to 0.30.0 first. No path
will be removed before that date. Until a release removes one, all
upgrade paths work as they do today.

**Older updaters.** From 0.26.0 the installed updater hands the update to
the target release's updater; an older one deploys with its own rules. An
updater older than 0.26.0 does not move a host that chose the Python daemon
to 0.26.0: it stops at the pull of a Python image 0.26.0 does not publish,
with nothing changed. Run this there; the first command installs a 0.26.0 or
later updater, and the second moves the host:

```bash
pseudolife-mcp update --clients-only && pseudolife-mcp update
```

A machine still on the Python client runs the frozen Python updater, which
stays on a recorded Python daemon choice; run `pseudolife-mcp update
--engine rust` there, or move the machine to the native client first
([Native client](#native-client)).

**Legacy banks.** When the native updater deploys a Rust daemon over a
legacy bank, it first runs the archived Python 0.23.1 daemon to finish the
import. This applies to banks below schema 57, with counters still in
`weights.pt`, or with an unfinished Chroma import. The archived image is
available only for Linux amd64, including x64 Docker Desktop running Linux
containers. Before moving one of these banks to ARM, finish the import
and update on an amd64 host. Make and verify a fresh backup there,
then move that backup to the ARM host. The Python updater uses its own import path.

**Scheduled updates on a Python host.** A scheduled (`--unattended`) update
on a Python host always holds and posts one notice, also when the host is
already at the newest release, because the move to the Rust daemon needs an
attended run. Run `pseudolife-mcp update` once at a terminal. A scheduled
run leaves an interrupted attended bridge in place. Use the same command at
a terminal to resume it.

**Reruns.** A rerun keeps the engine already installed, also after `docker
compose down`. A Rust daemon stays on the release it was installed or last
updated to: move it with `pseudolife-mcp update`, not by pulling the
checkout and rerunning. That update also brings the PostgreSQL container the
installer created in line with the release's definition, after the backup
and before the daemon, and restores the previous container if the new one
fails its health check
([Docker runtime account](configuration.md#docker-runtime-account)). The
installer switches no engine: on a host still on the Python daemon it
refuses, `--engine rust` included, and names
`pseudolife-mcp update`, which backs up the bank, tags a rollback, and
accepts the Rust daemon only after it passes its health check; if it fails,
it prints the commands that restore the previous one. A Rust daemon selected
by checkout-mode `update --checkout` is left to that command: the installer
refuses and names it. `--engine` applies only to a Docker install, so a
client-only install refuses it.

**An existing ARM host.** If your bank runs older amd64 images under
emulation, rerunning the installer keeps the accepted release. If it
lacks native images, the installer stops. Start a stopped bank with its
original deployment, run `pseudolife-mcp update --clients-only` to get a
current client, then run `pseudolife-mcp update` to move to a release
with both ARM images. Each service that update recreates uses the native
arm64 image. A service left unchanged keeps its current image.

On a rerun the installer checks the cached daemon image against the
accepted release's marker. It can reuse that image while the registry
is offline if the release assets are reachable. If the daemon tag still
points to an amd64 image or the wrong index, the installer keeps the
accepted record.
Follow the printed pull command to restore the native image and rerun.
A rollback tag is local, so restore it with the printed pull and tag
commands if it is missing.

**PostgreSQL's image.** A first install runs the release's own image,
`ghcr.io/pseudogiant-xr/pseudolife-pg:18-<version>`, and builds none. A rerun
keeps the image PostgreSQL runs; `pseudolife-mcp update` moves it to the next
release's. A PostgreSQL that the installer of release 0.35.0 or earlier built
stays a local build, which a rerun can build again, until the next update. With
the container removed (`docker compose down`), a rerun uses a local build where
there is one, and otherwise the image of the release this host runs. An
image or a `build:` of your own in `docker-compose.override.yml` is always kept.

The installer reads the Compose files without filling in their variables. So an
`extends:` in your override whose `file:` path holds a variable, such as
`${PARTS}/common.yml`, stops it with `Cannot render the stack's Compose
configuration`, before anything starts. Write that path out, then rerun.

**PostgreSQL on a rerun.** A rerun that would not replace the PostgreSQL
container leaves it as it is and takes no backup. When it would (a rebuilt
image or a changed definition), or when Compose's dry run cannot say, the
installer first takes the steps release-mode `pseudolife-mcp update` takes:
it checks that the new definition can start on the bank (the same mounts,
data directory and owner), compares the new image's OS release, C
library, ICU library and PostgreSQL major with the running server's, backs
the bank up and tags the running image with a `-pre-install-<time>` suffix.
The checkout's backup script writes that backup to `<checkout>/data/backups`,
where its own retention rotates it (7 days by default); a checkout without
the script uses update's built-in backup, in `~/.pseudolife-mcp/backups`.
Only then does the installer recreate PostgreSQL and wait for the same
cluster to report healthy, and it puts the previous image back if that fails or if PostgreSQL came up on an
image it did not check. A refusal names its cause and fix
([Installer refusals](#installer-refusals)).

Before the recreate and again at the end, the installer prints the command
that brings PostgreSQL back on its previous image. Run that printed line,
which names this run's files. Its shape follows; when the run had
`PSEUDOLIFE_IMAGE_TAG` set, the line sets it first (`PSEUDOLIFE_IMAGE_TAG=<value>`,
in PowerShell `$env:PSEUDOLIFE_IMAGE_TAG='<value>';`):

```text
docker compose -p pseudolife-mcp --env-file <checkout>/ops/.env -f <checkout>/ops/docker-compose.yml <this run's other -f files> -f ~/.pseudolife-mcp/update-engine/docker-compose.rollback-pg-<time>-<id>.json up -d --no-deps --no-build --timeout 120 --pull never --force-recreate pseudolife-pg
```

It recreates PostgreSQL from the current Compose definition with only the
image set back, so a setting the rerun changed (the account, capabilities,
healthcheck or environment) stays changed: the old image alone does not roll
those back.

**Known gap (issue #2417).** An image tag that another build or pull moves
after the installer's last check of it and before Compose creates the new
container is not refused beforehand. The installer finds it after the
recreate and puts PostgreSQL back on its previous image, or prints the
command that does if that fails, but until then the daemon can reach a
server on an image whose collations were never compared. That window is
five Docker calls allowed 60 seconds each (normally a few seconds in all),
then the create inside one Compose call allowed 1,800 seconds. Those are
limits on each Docker client call, which a timeout stops while Docker may
finish what it started, not a bound on the window's elapsed time.

## Native client

The installers install only the native client. It runs its setup and
client-registration steps without host Python. It checks the platform archive
against `SHA256SUMS` and confirms that the client supports the installer's
setup commands before making changes. Use the installer and native archive
from the same release. A rerun of the installer on a machine with the Python
client moves it to the native client, also with `--yes` or redirected input.
The client choice is independent of `--engine`, which selects the Docker
daemon.

The Python client is retired, and the installer never installs it. It
refuses, changing nothing, when:

- `PSEUDOLIFE_SHIM_ENGINE=python` is set (exit 2): unset it, or set it to
  `native`, and rerun;
- an earlier install recorded a Python client choice in
  `~/.pseudolife-mcp/client-engine` (exit 2): rerun with
  `PSEUDOLIFE_SHIM_ENGINE=native` (`$env:PSEUDOLIFE_SHIM_ENGINE = 'native'`
  in PowerShell), which moves the machine to the native client and removes
  the record.

Where the native client cannot serve the machine, the installer refuses
before it changes anything, naming the cause and the one fix and keeping
any verified download for a later run. The cases are in
[Installer refusals](#installer-refusals): no client for the platform or the
release, a client that does not run there, a missing Visual C++ runtime on
Windows, a checkout ahead of its release or a release not yet published, and
a tunnel the Python client registered to start by itself. If that tunnel
refusal comes only after an earlier step changed the host, the install stops
part way and says so: the steps it completed are kept, and a rerun finishes
once the autostart is removed.

A checkout of `master` is ahead of its release when its installers need a
newer installer protocol than that release's client answers (between 0.29.0
and 0.30.0, protocol 6 where the 0.29.0 client answers 5), so run the
installer of a release tag, which matches that release's client.

The Windows x64 native client bundles its C runtime starting with 0.25.1.
If an older archive fails to start because a system library is missing
(`0xC0000135`), use a release that bundles the runtime or install the
Microsoft Visual C++ Redistributable for x64 to keep using that archive.
Starting with 0.25.1, the native installers and the native updater's
hand-off probe identify this loader error when they detect it.

On a machine still on an installer-managed Python client from 0.23.0 or later,
the frozen Python updater moves it: `pseudolife-mcp update` at a terminal, or
`pseudolife-mcp update --clients-only` on the newest Python release (an older
client updates on Python first, then runs `pseudolife-mcp update
--clients-only`). With a recorded Python choice, run
`PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update --clients-only`, or rerun
the installer with that setting. Running sessions keep their runtime. New
sessions use the native client through the existing launcher. A pip or pipx
install gets no release after 0.27.0, where PyPI stays: rerun the installer to
move the machine to the native client. A lite bank moves to Docker instead
(above). See [The native client](configuration.md#the-native-client) for the
supported platforms.

The tunnel command was retired. A tunnel the Python client registered to
start by itself blocks the move until that autostart is removed; [the tunnel
guide](tunnels.md#autostart-and-private-storage) gives the commands and the
rest of the cleanup.

The tunnel was retired, so `--tunnel` (`-Tunnel`) is refused with exit 2
before the host changes.

When the native installer sets up Codex with a daemon token (the local
install's own or a supplied file), it waits up to three minutes for an
authenticated daemon read. It retries a connection failure or server error
while the daemon starts. A rejected token (HTTP 401 or 403) stops the check
immediately. If the check fails, the installer completes the rest of the
setup and skips Codex registration.

If a part of the setup fails, the native installer completes the rest and
exits with status 5. Its last lines name each open point and what to do about
it: an app that could not be connected (named by you or detected), its plugin
or hooks, Codex hooks that await approval, a model that the daemon cannot
reach or that wants a key, an extractor shim that does not start by itself,
[a daily backup](configuration.md#the-daily-backup) that could not be set up,
and a step you asked for besides (`pseudolife-mcp expose tailscale`, the
passkeys, `--test-login`, `--client-update-schedule` except on a Mac, which
has no scheduler for it). What the installer
cannot check, such as the login in a registration of your own or the
configuration that you paste into another app, stands above that list and does
not change the exit status.

On reruns, the native installer can check a client without changing its
registration. It uses read-only helpers to inspect the Pseudolife entry in
Gemini's configuration, verify the existing bearer token with the daemon,
and identify connection plans that need only credential verification.

An identical client-only rerun with `--token-file` leaves Codex's
registration on Codex's own copy of that token while the copy holds the
same token, and says there is nothing to write; a rotated token in the file
moves the registration to the file.

For a current registration on a client-only rerun, credential verification
can wait up to three minutes if the daemon is unreachable. If a grouped
client-only check fails, the installer checks the clients separately and
keeps completed work.

For a new client-only machine, [pair it to the daemon](remote-bank.md#adding-a-machine-invite-and-pair)
with `--pairing-code` / `-PairingCode`. The installer creates a private token
file. If you supply an existing token file with `--token-file` / `-TokenFile`,
use an owner-only regular file. For a new registration on a daemon that
requires a bearer token, use the default stdio transport
(`--transport shim` / `-Transport shim`). The installer can preserve an
existing HTTP registration and exit 0 with a warning to verify the
credential in the client.

Since Codex 0.164, changing any file in the installed plugin can invalidate
hook approvals. A full release upgrade from 0.29.0 runs the new updater
in your terminal. Before refreshing the official marketplace plugin, it
asks once if you have enabled hooks approved for the installed bundle
and no saved choice. **Yes** lets this and later
updates reapprove enabled hooks with unchanged commands after verifying the
release. Their scripts can change and run outside the sandbox. **No** (Enter)
allows the refresh and leaves approval to you. Review changed commands or
stale approvals in `/hooks` in the Codex CLI or **Settings > Hooks** in the
Codex app, then start a new session.

When that decision is pending, an unattended run or a run without terminal
input leaves the plugin in place and prints a command using the full path
to the updated launcher. Run the printed command in a terminal (PowerShell
on Windows) to answer, or append `--codex-hook-trust yes` or
`--codex-hook-trust no` to set or change your choice. The 0.29.0 updater
doesn't accept that flag and closes input when handing off a client-only
update. Keep the printed launcher path even if your usual command still
starts 0.29.0. Keep the daemon URL and downgrade option if shown, replacing
a URL placeholder with your original endpoint. If the updater cannot
read Codex settings or policy, resolve the reported problem before retrying.

Older approvals that only cover the command, including those still working
through Codex's legacy baseline, cannot be carried forward. If those are
your only approvals, the update refreshes without asking. Review the hooks
once in Codex after the refresh.

## Installer refusals

Both Docker installers check before creating volumes or rewriting
configuration, including on `--yes` / `-Yes` runs. A refusal leaves the
existing bank and configuration intact. Use the recovery named in its
message, then rerun the original installer:

| What preflight found | Recovery |
|---|---|
| A foreign container, even stopped, or a selected volume attached to another stack | Maintain it with that stack's own compose file. For clients only, use `ops/install.sh --client-only --daemon-url <url> --client <app> --pairing-code <code>` (Windows: `ops/install.ps1 -ClientOnly -DaemonUrl <url> -Client <app> -PairingCode <code>`), [one run for each app](remote-bank.md#with-the-installer-client-only-path). |
| An existing volume not recorded by this install | Restore the original `ops/.env`, including `POSTGRES_PASSWORD`, `PSEUDOLIFE_BANK_VOLUME` and `PSEUDOLIFE_STATE_VOLUME`; do not delete the volume. For pre-rename volumes, use the exact names printed by preflight. |
| Postgres rejects `POSTGRES_PASSWORD` | Restore that setting from the original `ops/.env`. If a stopped container records a different initialization password, start the original stack with its own compose file so preflight can verify the current password. |
| Port 8765 or 5433 belongs to another service | Stop or reconfigure that service, then rerun. The installer's own bound ports are valid on reruns. If the refusal says no service answered on the port, the installer has already waited up to 70 seconds, and a service that stopped a moment ago most likely held it: rerun in about a minute. |
| A different install directory or missing recorded origin | Rerun from the original checkout with its original `ops/.env`; restore that checkout or env file if missing. A stack using multiple env files is maintained with `pseudolife-mcp update`. |
| The configuration no longer retains daemon authentication | Restore the original `ops/.env` instead of generating replacement credentials. |
| No extractor mode given, so the default `sidecar`, on a Docker host with 4 GiB of memory or less | Rerun with a mode that runs no sidecar: `--extractor claude-only`, `--extractor openai-only`, or `--extractor endpoint --extractor-url <url> --model <name>` (Windows: `-Extractor ...`), or give Docker more memory, or, on a host that can carry it, `--extractor sidecar` ([Memory](#daemon-engine)). |
| An arm64 host with a release that lacks native server images | Choose a release with both arm64 images, or install the daemon on an x86_64 Linux host and run `ops/install.sh --client-only --daemon-url <url> --client <app> --pairing-code <code>` here (Windows: `ops/install.ps1 -ClientOnly -DaemonUrl <url> -Client <app> -PairingCode <code>`), [one run for each app](remote-bank.md#with-the-installer-client-only-path). |
| The checkout's release predates its installer, or is not published yet | Check out the newest release tag and rerun its installer: `git fetch --tags origin && git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname \| head -n 1)"` (PowerShell: `git fetch --tags origin; git checkout (git tag --list 'v[0-9]*' --sort=-v:refname \| Select-Object -First 1)`). |
| A tunnel the Python client registered to start by itself | Remove that autostart with the command the refusal names, then rerun the installer. That ends the tunnel for good; [Tunnels](tunnels.md) has the rest of the cleanup. |
| `PSEUDOLIFE_SHIM_ENGINE=python` (exit 2) | The Python client is retired: unset the variable, or set it to `native`, and rerun. |
| A Python client choice recorded in `~/.pseudolife-mcp/client-engine` | Rerun with `PSEUDOLIFE_SHIM_ENGINE=native` (PowerShell: `$env:PSEUDOLIFE_SHIM_ENGINE = 'native'`); that run moves the machine to the native client and removes the record. |
| No native client for this platform, or none in the checkout's release | Run the installer on a platform releases carry (Linux x86_64 or aarch64, macOS Intel or Apple silicon, Windows x86_64); a machine there can use a daemon elsewhere with `--client-only`. |
| `ops/.env` belongs to another account, and this one may not read it | Run the installer as the account that installed Pseudolife from this checkout. On Linux and macOS the message names it. |
| The downloaded client does not run on this host | On Linux, use glibc 2.35 or newer (Ubuntu 22.04, Debian 12), or, when the message says that no program may run from a folder, allow programs to run there as it says; on macOS, 11 or newer; on Windows, check that nothing (an antivirus or an execution policy) blocks it. |
| Windows cannot start the client because a system library is missing (`0xC0000135`) | Install the Microsoft Visual C++ Redistributable for x64, or check out a release tag that bundles the Windows C runtime and rerun its installer. |
| The host's daemon is the retired Python daemon, running | Move it to the Rust daemon first with `PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update` (Windows: `$env:PSEUDOLIFE_SHIM_ENGINE = 'native'` first), which backs up the bank, moves it and checks it, then rerun the installer. A native client older than 0.26.0 keeps a recorded Python daemon choice: run `pseudolife-mcp update --clients-only` first, then that update. |
| The host's Python daemon is stopped, or a bank volume exists that no daemon runs | Start the daemon that last ran the bank with its own compose file (for the Python daemon, `docker start pseudolife-mcp-daemon` also works); if it is the retired Python daemon, move it with `PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update`; then rerun the installer. A native client older than 0.26.0 keeps a recorded Python daemon choice: run `pseudolife-mcp update --clients-only` first, then that update. A bank volume the installer created that never held a deployment is not refused: a rerun finishes that install. |
| `--tunnel` / `-Tunnel` | Rerun without it: the tunnel was retired ([Tunnels](tunnels.md)). |
| The Rust daemon needs its bearer token, and this install would mint none: `--no-token` (`-NoToken`), or `--transport http` (`-Transport http`) with no token set, given now or recorded in `ops/.env` by an earlier run (exit 2) | Rerun with `--no-token=0 --transport shim` (Windows: `-NoToken:$false -Transport shim`), which clears both if an earlier run recorded them, so the installer mints a token. Or set `PSEUDOLIFE_MCP_TOKEN` in `ops/.env` yourself and rerun with the same flags, which keep that token; `--transport shim` matters either way, because an HTTP registration carries no token, so the daemon refuses its calls. |
| A client-only install given `--no-token`, `--no-token=0` or `--transport http` (Windows: `-NoToken`, `-NoToken:$false` or `-Transport http`) | Drop them: they configure a local daemon or a registration that cannot carry the token, and the token is the remote daemon's, given with `--pairing-code` or `--token-file` (`-PairingCode`, `-TokenFile`). |
| `PostgreSQL's container pseudolife-mcp-postgres is paused` (named before anything else) | An installer run pauses it for a few seconds while it keeps a copy of it, and a run stopped in those seconds leaves it paused. If no other installer run is under way, run `docker unpause pseudolife-mcp-postgres`, then rerun. |

A Docker install's PostgreSQL step ([PostgreSQL on a rerun](#daemon-engine))
can refuse later, after `ops/.env` was written and, on a build, after the
images were built. Except where a pause row below says otherwise, a refusal
before the recreate and before the other services start leaves PostgreSQL as
the run found it and starts no other service (a missing daemon container may
have been created, not started). Every refusal names its cause and fix, and
the next run checks again:

| What the PostgreSQL step found | Recovery |
|---|---|
| `docker pause pseudolife-mcp-postgres failed or did not answer in time` | The pause may still have taken effect, or another installer run may hold the container paused for its own copy. If `docker ps` shows `pseudolife-mcp-postgres` as Paused and no other installer run is under way, run `docker unpause pseudolife-mcp-postgres`, then rerun. The installer keeps no record of a run in progress, so confirm that yourself: no installer still running in another terminal, script or agent session against this Docker host. |
| `Docker could not unpause pseudolife-mcp-postgres after keeping a copy of it` | This run paused it: run `docker unpause pseudolife-mcp-postgres`, then rerun. |
| The new image `has` a different OS release, C library, ICU library or PostgreSQL major than the running server, or `does not report` them | Moving the bank there is a migration of its own (issue #2225): check out the release this bank runs on (`git checkout v<version>`) and rerun its installer. |
| `the installer could not read the OS release, C library, ICU library and PostgreSQL major` | Rerun once `pseudolife-mcp-postgres` is running and Docker can start the image the message names. |
| `the backup failed`, or another backup refusal | Fix the error the backup printed above it, then rerun. PostgreSQL was not replaced. |
| `now names another image than the one the installer checked` | Another build or pull ran meanwhile: rerun once it has finished. |
| A PostgreSQL container under another name (`remove the container_name override for pseudolife-pg`) | Remove that `container_name` override, then rerun: the installer moves PostgreSQL only as `pseudolife-mcp-postgres`. |
| The image a stopped PostgreSQL container was created from is gone (`start it (docker start pseudolife-mcp-postgres)`) | Run `docker start pseudolife-mcp-postgres`, then rerun: the installer copies only a running container. |
| The container holds files outside its volumes (`See docker diff pseudolife-mcp-postgres`) | They could be bank data, so no copy was made. Rerun once `docker diff pseudolife-mcp-postgres` lists only `/run/postgresql`. |
| `PostgreSQL came up on` an image the installer did not check | It is back on its previous image; rerun. If putting it back failed too, the message prints the command that does it. |
| The new definition would start PostgreSQL on other data, a new empty cluster, a data directory owned by another uid, or a cluster whose identity cannot be read | Nothing was changed. Make the fix the message names (`PSEUDOLIFE_BANK_VOLUME`, a bind directory, `PGDATA` in the override file, the `chown` it prints, or starting the container), then rerun. |
| `the pseudolife-mcp-postgres container is not healthy` | Read `docker logs pseudolife-mcp-postgres`, fix the cause, then rerun. |
| `PostgreSQL did not start on this release's definition` | PostgreSQL is back on its previous image; report the cause at the issue tracker the message names before rerunning. If restoring it failed too, the bank volume is unchanged and the backup holds it: run the command the message prints, then rerun. |
| Docker or Compose did not answer or could not render the stack, the build or `up` failed, the rollback image could not be kept or tagged, or PostgreSQL or its files changed during the backup | Fix what the message names (often `docker info`, `ops/.env`, the override files or free disk space), then rerun. |

## Running under Portainer or another stack manager

Use [`ops/docker-compose.stack.yml`](../../ops/docker-compose.stack.yml)
unchanged with Portainer, Dockge, Komodo, or a plain Docker Compose folder.
It is self-contained: two GHCR images, no local builds, includes, or overlays.
This is a Docker Compose deployment, not a Swarm stack. Its daemon is the
Rust daemon, pinned by default to the release the file comes from; on
first start it downloads its pinned models (about 2.5 GB, once) into the
`pseudolife_rust_models` volume, which stays out of every backup.

A stack deployed from an earlier release's file may still run the retired
Python daemon. Move it with `pseudolife-mcp update` on the Docker host
(["Updates, backups and names to preserve"](#updates-backups-and-names-to-preserve)
gives the command): it backs the bank up, checks the configuration against
the Rust image, finishes any legacy import and only then recreates the
daemon. Do not move it by pasting the new file over the old stack in the
manager, which swaps the engine with none of those steps. Once the update
reports the Rust daemon healthy, replace the stack in the manager with this
release's file (same project name and env file), so that a later redeploy
from the manager keeps the Rust daemon instead of restoring the old image.
The source-build installer remains the normal path, including automated
extractor setup. This alternative lets a stack manager own the containers.

### Prepare a fresh Docker host

Run these commands on the Docker host, with Docker Compose v2, Python 3,
`curl`, and the GitHub CLI installed. Download from the selected published
release tag, keeping a host copy for updates and recovery:

```bash
mkdir -p ~/pseudolife-stack
cd ~/pseudolife-stack
VERSION="$(gh release view --repo Pseudogiant-xr/Pseudolife-MCP --json tagName --jq .tagName)"
curl -fLo docker-compose.stack.yml \
  "https://raw.githubusercontent.com/Pseudogiant-xr/Pseudolife-MCP/$VERSION/ops/docker-compose.stack.yml"
```

The stack file ships in version-tagged source. The release asset
`pseudolife-compose-<version>.tar.gz` contains the native updater's compose
bundle; use the source file above for this path.

These next commands are for a **new, empty bank only**. If either container
or volume already exists, stop and identify its bank first. To relocate an
existing bank, use `move`; to retain pre-rename volumes, keep their exact
names in `PSEUDOLIFE_BANK_VOLUME` / `PSEUDOLIFE_STATE_VOLUME` instead of
creating empty replacement volumes.

```bash
[ ! -e .env ] && [ ! -e client.token ] || { echo "Keep existing credentials; stop here" >&2; exit 1; }
for container in pseudolife-mcp-daemon pseudolife-mcp-postgres; do
  if docker container inspect "$container" >/dev/null 2>&1; then
    echo "Existing $container: identify its bank before continuing" >&2; exit 1
  fi
done
for volume in pseudolife-mcp-bank pseudolife-mcp-state; do
  if docker volume inspect "$volume" >/dev/null 2>&1; then
    echo "Existing $volume: identify its bank before continuing" >&2; exit 1
  fi
done
docker volume create pseudolife-mcp-bank
docker volume create pseudolife-mcp-state
umask 077
python3 - "${VERSION#v}" <<'PY'
from pathlib import Path
import secrets
import sys
token = secrets.token_urlsafe(32)
password = secrets.token_hex(32)
with Path('.env').open('x') as env:
    env.write(f'POSTGRES_PASSWORD={password}\nPSEUDOLIFE_MCP_TOKEN={token}\n')
    env.write(f'PSEUDOLIFE_IMAGE_TAG={sys.argv[1]}\n')
with Path('client.token').open('x') as credential:
    credential.write(token + '\n')
PY
chmod 600 .env client.token
```

The stack file mounts no documents folder, so `document_ingest` refuses
every file (`no_document_roots`) on a stack the manager deployed. A stack
manager would resolve `~` in such a mount under its own account, not yours.
`pseudolife-mcp update` mounts `~/.pseudolife-mcp/documents` read-only at
`/documents`; ingest then reads `/documents/<name>`.

The first token authenticates the reserved `default` principal. Keep it
private; never paste it into chat or tracked YAML. The Rust daemon gives
the writable bank its identity at startup. Once it is ready, use
[`pseudolife-mcp invite`](remote-bank.md#adding-a-machine-invite-and-pair) on the
daemon host to issue separate credentials to other machines. The stack
passes through every runtime setting from `ops/docker-compose.yml`, including
`PSEUDOLIFE_MCP_TOKENS`, `PSEUDOLIFE_MCP_TIER_MAP`, the dream, fallback and
judge keys, memory limits, and both volume-name overrides. Put overrides in
the same env file, not in a rewritten compose file.

### Deploy and connect clients

In your manager, name the Compose project/stack **`pseudolife-mcp`**, paste
the unchanged stack file, and load `.env` as its substitution environment.
Keep the host copy of that env file synchronized with the manager's values.
If the manager changes the project name despite top-level `name:`, use its
Compose-project setting to retain `pseudolife-mcp`. For a plain folder:

```bash
docker compose --env-file .env -f docker-compose.stack.yml up -d --wait --wait-timeout 2400
curl --fail http://127.0.0.1:8765/health
```

Once the `pseudolife-mcp` client is on the Docker host,
`pseudolife-mcp installer keep-volumes on` starts a small container outside
the stack that
[keeps the bank's volumes safe from a Docker prune](configuration.md#the-bank-survives-a-clean-up-of-docker).
`pseudolife-mcp update` on that host does the same.

If the daemon's log shows `could not download` for its models (the stack's
network has no internet access, or a proxy only the host knows), install
them once into the models volume from the default network, then start the
daemon again:

```bash
docker volume create --label com.docker.compose.project=pseudolife-mcp \
  --label com.docker.compose.volume=pseudolife_rust_models pseudolife-mcp_pseudolife_rust_models
docker run --rm -e PSEUDOLIFE_DAEMON_MODELS_DIR=/models \
  -v pseudolife-mcp_pseudolife_rust_models:/models \
  --entrypoint pseudolife-daemon \
  "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:${VERSION#v}" provision models --if-missing
docker restart pseudolife-mcp-daemon
```

Ports remain loopback-only: Postgres on 5433 and the daemon on 8765. For
clients on another machine, follow the [remote-bank guide](remote-bank.md)
to expose the daemon with authentication; keep Postgres private.

The fresh stack needs no extractor process. `/health` reports
`extractor: "none"`: storage, search and explicit facts work, but
automatic dream extraction writes no facts and new memories wait until
you configure an extractor. Existing volumes can retain an extractor
configured in the Console; an empty environment value does not erase that configuration.

Install the clients using a checkout of the same release, **client-only**
so the installer does not take over the stack. On the Docker host:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
git checkout "$VERSION"
ops/install.sh --client-only --client codex \
  --daemon-url http://127.0.0.1:8765 \
  --token-file "$HOME/pseudolife-stack/client.token"
```

Choose `--client claude`, `--client gemini`, or a comma-separated list as
needed: every app in the list uses this one token file. On another computer,
use the daemon's reachable URL and [one run for each app](remote-bank.md#with-the-installer-client-only-path),
each with its own pairing code or private token file. To repoint clients that are
already registered (connect does not create missing registrations):

```bash
pseudolife-mcp connect http://127.0.0.1:8765 \
  --token-file "$HOME/pseudolife-stack/client.token"
```

### Enable an extractor when wanted

Choose one path, then redeploy with the same env file:

- **Existing OpenAI-compatible endpoint:** set `PSEUDOLIFE_DREAM_BASE_URL`
  to its container-reachable `/v1` URL, `PSEUDOLIFE_DREAM_MODEL` to the served
  model, and `PSEUDOLIFE_DREAM_API_KEY` when required. A host endpoint uses
  `host.docker.internal`, not `localhost`; it must listen where Docker can
  reach it. See [endpoint examples](dreaming.md#upgrading-the-extractor--bigger-local-models).
- **Claude or Codex CLI shim:** from the client checkout run
  `ops/install-shim-autostart.sh` (Claude) or
  `ops/install-codex-shim-autostart.sh` (Codex), optionally with `--model`.
  These register a Linux user service, through the installed native client
  on a host without Python; Windows has matching `.ps1` scripts.
  Set the stack's
  `PSEUDOLIFE_DREAM_BASE_URL` to `http://host.docker.internal:8082/v1`
  (Claude) or `http://host.docker.internal:8086/v1` (Codex), and
  `PSEUDOLIFE_DREAM_MODEL` to the shim's model. The CLI must be signed in
  on that host. [Shim setup](dreaming.md) has the platform details, and
  [Linux and Docker Engine notes](#linux-and-docker-engine-notes) the host firewall.
- **CPU sidecar:** in a checkout, opt into
  [`ops/docker-compose.stack-extractor.yml`](../../ops/docker-compose.stack-extractor.yml)
  as a second file; set `PSEUDOLIFE_DREAM_BASE_URL` to
  `http://pseudolife-extractor:8081/v1` and `PSEUDOLIFE_DREAM_MODEL=extractor`.
  Run `docker compose --env-file "$HOME/pseudolife-stack/.env" -f
  ops/docker-compose.stack.yml -f ops/docker-compose.stack-extractor.yml up
  -d`. Nothing is built: its first start downloads the model (5.3 GB) into a
  Docker volume.

Run directly, `pseudolife-mcp extractor-shim install-autostart claude|codex`
registers the stable `pseudolife-mcp` launcher (a checkout build registers
itself), so the shim follows updates; `--native-exe` names another program on
purpose. `pseudolife-mcp update` moves a registration under the default name
(`pseudolife-sonnet-shim.service` / `pseudolife-codex-shim.service`, or the
Windows tasks `Pseudolife Claude Shim` / `Pseudolife Codex Shim`) that still
runs a numbered runtime onto the launcher, changing only its program. A
registration under another `--name` is outside this, and a disabled task
does not start at all.

When update cannot make that move (from a normal shell it cannot change a
Windows task an elevated PowerShell registered, which every S4U task is), its
note says the autostart still runs a numbered runtime and names the command
that moves it. If that runtime is still installed, the task can be left as
it is: it keeps starting that version and update keeps the runtime, so do
not remove it by hand. To follow later releases, run the printed command
once, as the same user, from Windows PowerShell opened with Run as
administrator; it carries over the task's settings file and, where the task
has them, `--repo`, `--receipt-dir` and `--task-logon-type S4U`, and names
the stable launcher both as the program and as `--native-exe`. Use the
command update printed. For an Interactive Claude task on the default
settings file, with no `--repo` or `--receipt-dir`, it is:

```powershell
$launcher = Join-Path $env:LOCALAPPDATA 'pseudolife-mcp\bin\pseudolife-mcp.exe'
& $launcher extractor-shim install-autostart claude --env-file "$env:USERPROFILE\.pseudolife-mcp\extractor-shims.env" --native-exe $launcher
```

Leaving `--task-logon-type S4U` off an S4U task registers it as Interactive,
which then starts only while you are signed in.

If the note says the runtime is no longer installed, the task cannot start
until that command runs. Update rewrites the apply command on the first line
of a Windows settings file only after a move, and only when the line is
exactly as `install-autostart` wrote it; otherwise use the command in
update's output, not that line.

If the Console owns the extractor settings (`extractor_source: config`),
configure its Extractor panel there instead; the panel says whether a daemon
restart is needed. Check `pseudolife-mcp doctor`
and the Console's dream status after enabling an extractor.

### Updates, backups and names to preserve

Run release-mode update **on the Docker host**, where Docker can inspect
the containers, with the retained host env file:

```bash
pseudolife-mcp update --env-file "$HOME/pseudolife-stack/.env"
```

It backs up, tags the previous image for rollback, recreates only the daemon,
checks health, then updates clients. The PostgreSQL container belongs to the
stack, so update leaves it as it is and says so; redeploy the stack from the
release's `ops/docker-compose.stack.yml` to pick up a change to it. From
0.28.1 that file names the release's own PostgreSQL image
(`pseudolife-pg:18-<version>`, written out rather than read from
`PSEUDOLIFE_IMAGE_TAG`, so a stale pin there never moves the bank back), so
the redeploy recreates PostgreSQL on it, on the same volume, without update's
backup: run `pseudolife-mcp backup` first. It
recognizes the compose project from container labels when the original compose
files exist on the host (for example, a plain compose folder or a manager with
a shared compose directory). Keep that env file available and identical to the
manager's environment, especially passwords, tokens and legacy volume names.

The three ways PostgreSQL can change here protect the bank differently.
Release-mode update backs the bank up and tags the daemon's rollback image
before anything moves, and recreates PostgreSQL itself only when the shipped
Compose files (an installer's or update's) created it, so on this stack it
leaves PostgreSQL as it is; with `--no-backup` it leaves PostgreSQL as it is
everywhere. An installer rerun on this stack's hosts is client-only (above)
and never touches PostgreSQL; on a Docker install the installer manages, a
rerun backs up, checks the new image and tags the running one before it
replaces PostgreSQL ([PostgreSQL on a rerun](#daemon-engine)). A manager
redeploy runs none of this, so it takes no backup, compares no image and
tags nothing for rollback.

If the manager keeps its compose files inside its own container (Portainer
commonly does), update finds them missing on the host and refuses, naming
the paths the daemon's labels record. Export the manager's original stack
YAML and environment, put them at those exact paths on the host (the
retained files above are the originals of this unchanged stack), then run
the update with the env file:

```bash
docker inspect -f '{{ index .Config.Labels "com.docker.compose.project.config_files" }}' pseudolife-mcp-daemon
pseudolife-mcp update --env-file "$HOME/pseudolife-stack/.env"
```

The updater retains the running project label and adds the GHCR and Rust
image overlays. An env file alone cannot recover a missing compose file;
update refuses that path before changing the stack. Never substitute a
flattened or installer compose file for the manager's original
configuration.

If the manager must perform the redeploy itself, first run the standalone
backup below and retain the old image tag for rollback. Set
`PSEUDOLIFE_IMAGE_TAG` in both manager and host env file to the chosen
published release, redeploy the unchanged stack, and verify `/health` and
a memory call. Run `pseudolife-mcp update --clients-only --tag <that-version>
--daemon-url <url>`, with the bank's address, on client machines afterwards.

Before the manager's **next redeploy**, set `PSEUDOLIFE_IMAGE_TAG` in both
its environment and the host env file to the version the successful update
reports (without `v`). Update's image-tag override applies to that command;
a manager redeploy with an old pin can start old code against a newer schema.
Disable automatic image-only redeploys; a manager-driven update needs the
explicit backup, previous tag and verification above. Retain the compose file and secrets
alongside backups; never rotate the Postgres password by editing `.env`
alone on an existing database.

For a standalone backup, run on the Docker host; no checkout is needed:

```bash
pseudolife-mcp backup --out "$HOME/pseudolife-backups"
```

Keep both the database dump and state archive, and copy them to another
disk/host. To replace a bank from that pair, run
`pseudolife-mcp restore --backup-file <dump.sql.gz> --state-archive <state.tgz>`.
[Backup and restore](configuration.md#backups) explains
the space checks, restore confirmation and safety backup. Checkout
`ops/backup.*` / `ops/restore.*` remain available for mirrored backups and
scratch restore rehearsals. A stack that the installer did not set up has no
daily backup until `pseudolife-mcp update` or
`pseudolife-mcp backup --schedule` has run on its host
([the daily backup](configuration.md#the-daily-backup)).

The manager must preserve project `pseudolife-mcp`, service names
`pseudolife-pg` / `pseudolife-daemon`, container names
`pseudolife-mcp-postgres` / `pseudolife-mcp-daemon` (and
`pseudolife-mcp-extractor` if opted in), and the **existing** external bank
and state volume names. Keep the loopback port bindings, log limits and
daemon capabilities/security options. Never use `down -v`, delete a state
volume, or let the manager replace an external volume with an empty one.
Keep one daemon for one bank.

## Remove Pseudolife

On a machine that only connects to a bank elsewhere (a client-only
install), one command removes everything:

```bash
pseudolife-mcp uninstall
```

It shows what it found, what goes and what stays, and asks once.
`--dry-run` only shows it, and `--yes` does not ask. The bank and its
machine are not touched. An entry that you changed yourself stays and is
named with its file, and so do the copies that earlier runs kept of your
settings. A service or a scheduled task that starts exactly what
Pseudolife's setup wrote goes, also when you gave it another start time,
because it could only fail without the program. One that starts anything
else stays and is named, and so does a service that you built something on,
such as a drop-in file, a link or another timer. If
`PSEUDOLIFE_MCP_DATA_DIR` names a folder other than `~/.pseudolife-mcp`, the
command leaves everything in it alone and names the folder; only the program
itself and the client's `extractor-settings` folder go, if they are in it.
Where you put a link
in the place of a folder of Pseudolife's, the link and what it leads to stay
and are named. A program at a place of your own choice
(`PSEUDOLIFE_SHIM_RUNTIMES` and `PSEUDOLIFE_SHIM_LAUNCHER`, or behind a link)
stays there, and the command names that place. A plugin marketplace that you
set to a branch or a repository of your own stays, too, with every file that
came from it. If the command stops in the middle, run it again. Do not set
Pseudolife up again while it runs: that is not protected against. If the
command itself is gone by then, only files without a use are left:

- **Linux and macOS:** delete the folders `bin` and `runtimes` in
  `~/.local/share/pseudolife-mcp`, and the link `~/.local/bin/pseudolife-mcp`
  if it points there (`ls -l` shows it).
- **Windows:** delete the same two folders in `%LOCALAPPDATA%\pseudolife-mcp`,
  and remove `%LOCALAPPDATA%\pseudolife-mcp\bin` from your user `PATH`.

Leave anything else in that folder: on a machine that once ran the retired
lite tier it is that bank.

It handles one Claude Code profile and one Codex home: the default ones, or
those that `CLAUDE_CONFIG_DIR` and `CODEX_HOME` name when you run it. It
names other profiles that it finds beside them in your home folder
(`~/.claude-work`, for example). Disconnect those with step 3.

On the machine that runs the bank, that command does not remove the bank's
containers yet. `pseudolife-mcp uninstall --clients-only` does step 3 there,
the extractors' autostarts, the daily backup and the scheduled update of
step 2, the programs and the command of step 7, and the logins of step 8.
The daily backup that Pseudolife set up ends with it; a task or a cron line
that runs a backup script from `ops` goes on. Two things need the client, so
do them before you run it: the backup of step 1, and `pseudolife-mcp expose
off` of step 2. By hand remain after it:

- in step 2, the Console's tailnet address, and the jobs that you registered
  with the scripts in `ops`;
- steps 4 to 6;
- in step 7, the folder `compose`, and the rest of step 8.

Do the steps in this order. An agent that still has a hook or a
registration for a program that is gone reports an error in every session,
and Codex can fail to start.

Nothing here deletes your memory until step 9, and step 9 is optional.

The steps cover what the installer and the `pseudolife-mcp` client set up
with their default names and folders, and the backup job and the Docker
cache job of the scripts in `ops`. They are not a list of everything: a
job, a folder or a copy that you set up yourself or under a name of your
own is yours to remove (what the steps do not reach is listed in
[#2641](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/2641)).

**What holds your memory:** the bank volume and the state volume in Docker,
the backups in `~/.pseudolife-mcp/backups` (and `data/backups` in a
checkout), the files in `~/.pseudolife-mcp/documents`, and, if you once
moved the bank between machines, a full copy of it in
`~/.pseudolife-mcp/moves` on both machines. Backups that you sent
elsewhere hold it too: the folder named in `PSEUDOLIFE_BACKUP_MIRROR`, and
any other folder that you gave a backup or a restore as an option.
**What holds a login:** `ops/.env` in the checkout, and every `*.token`
file under `~/.pseudolife-mcp` (also in its `banks` folder) and
`~/.codex/pseudolife`.
**What opens the bank again:** `ops/.env` is the only place that holds the
bank's password, so keep it for as long as you keep the volumes (step 8).
Everything else is disk space or a setting.

On Windows, `~` is `%USERPROFILE%`. Where Codex uses another folder
(`CODEX_HOME`), read `~/.codex` as that folder. Where Claude Code uses
another folder (`CLAUDE_CONFIG_DIR`), read `~/.claude` as that folder.

If you connected several Claude Code profiles or Codex homes, do that part
of step 3 once for each. Run its commands with `CLAUDE_CONFIG_DIR` or
`CODEX_HOME` set to the folder, in a window that you close afterwards:
`uninstall` goes by the same variables. For the default profile
(`~/.claude`, `~/.codex`) the variable must not be set.

### 1. Take a last backup and write down the volume names

```bash
pseudolife-mcp backup --keep-days 36500
docker inspect -f '{{range .Mounts}}{{.Type}} {{.Name}} {{.Destination}}{{println}}{{end}}' pseudolife-mcp-postgres pseudolife-mcp-daemon
```

With `--keep-days 36500` the backup deletes no earlier one. Without it, a
backup removes the backups that are older than seven days, apart from the
newest eight, one for each of the four weeks before and one for each of the
six months before those. Go on only when it has printed the paths of both
files, the dump and the state archive. The backup needs 2 GiB of free disk plus
one and a half times the size of the bank, both where the backups go and in
Docker's storage, and writes nothing when it refuses.
Without a backup, do step 9 only if you want the memory gone for good.

The second command prints one line for each volume or folder: its type, its
name and its path in the container. The path says what it is:

- `/var/lib/postgresql` or `/var/lib/postgresql/data`: the bank;
- `/data`: the daemon's state;
- `/models`: the search models, which can be downloaded again;
- `/documents`: a line that starts with `bind`. It is the folder
  `~/.pseudolife-mcp/documents`, not a volume.

Write the three volume names down. Step 4 removes the containers that know
them.

### 2. Stop what the client started

These commands need the `pseudolife-mcp` client, so run them before step 7.
Run the ones that apply to your install.

```bash
pseudolife-mcp extractor-shim uninstall-autostart claude   # a claude-only or claude-fallback install
pseudolife-mcp extractor-shim uninstall-autostart codex    # an openai-only or openai-fallback install
pseudolife-mcp backup --unschedule                         # the daily backup; your backups stay
pseudolife-mcp update --unschedule                         # a scheduled update, if you set one up
pseudolife-mcp expose off                                  # a Tailscale forward, if you set one up
tailscale serve --https=8443 off                           # the Console's tailnet address, if `maintainer setup` made one
```

If you gave `maintainer setup` another port with `--https-port`, use that
port in the last line.

What the first four commands remove, in case the client is already gone:

| | Linux (`systemctl --user`, files in `~/.config/systemd/user`) | Windows (Task Scheduler) |
|---|---|---|
| Extractor shim autostart | `pseudolife-sonnet-shim.service` (Claude), `pseudolife-codex-shim.service` | `Pseudolife Claude Shim`, `Pseudolife Codex Shim` |
| Daily backup | `pseudolife-backup.timer`, with a `.service` of the same name | `Pseudolife Backup` |
| Scheduled update | `pseudolife-update.timer`, `pseudolife-client-update.timer`, each with a `.service` of the same name | `Pseudolife Unattended Update`, `Pseudolife Client Update` |

By hand on Linux: `systemctl --user disable --now <name>`, delete the
files, then `systemctl --user daemon-reload`. On Windows, delete the tasks
in Task Scheduler.

On macOS Pseudolife registers only the daily backup, as
`~/Library/LaunchAgents/org.pseudolife.backup.plist`; by hand, run
`launchctl bootout gui/$(id -u)/org.pseudolife.backup` and delete that file.
It has no autostart for the extractor shim and no `update --schedule`. Stop the shim if you started
one by hand, and remove any entry of your own scheduler that runs
`pseudolife-mcp`.

Jobs that you registered with the scripts in `ops` also stop here, while
the checkout is still there:

```powershell
ops\install-backup-task.ps1 -Uninstall        # Windows: the daily backup task
ops\install-cache-retention.ps1 -Unregister   # Windows: the weekly Docker cache task
```

On Linux and macOS, if you added a cron entry that runs `ops/backup.sh`,
delete that line (`crontab -e`).

### 3. Disconnect each agent

Close the agent first.

**Claude Code**

```bash
claude mcp remove pseudolife-memory
claude plugin uninstall pseudolife-memory@pseudolife-mcp
claude plugin marketplace remove pseudolife-mcp
```

Then open `~/.claude/settings.json` and delete `PSEUDOLIFE_MCP_TOKEN_FILE`
and `PSEUDOLIFE_MCP_DAEMON_URL` from its `env` block. If the file still has
`hooks` entries whose command contains `pseudolife-mcp briefing`,
`pseudolife-mcp prompt-hook`, `pseudolife-mcp episode-start` or
`pseudolife-mcp episode-end`, or an `echo` whose text contains
`mid-session discipline` or `Pseudolife coordination:` (an install
without the plugin wrote them), delete those entries too. Claude Code leaves the plugin's files behind:
delete the folder `~/.claude/plugins/cache/pseudolife-mcp`.

**Codex**

```bash
codex mcp remove pseudolife-memory
```

Then, in `~/.codex`:

1. In `hooks.json`, find every entry whose `command` or
   `commandWindows` names a file in the folder `pseudolife/hooks` (on
   Windows the file writes it as `pseudolife\\hooks`). Older installs
   have a folder with a long name of digits and letters after it. Do not
   delete them yet.
2. In `config.toml`, delete the `[hooks.state."..."]` tables of those
   entries. Each is named after `hooks.json`, the event and two positions
   counted from 0 in the file as it is now: the entry's place under that
   event, then the hook's place inside the entry. For example,
   `[hooks.state."/home/<user>/.codex/hooks.json:session_start:0:0"]` is
   the first hook of the first entry under `SessionStart`. If Pseudolife's entries are the
   only ones in `hooks.json`, that is every table that names
   `hooks.json`. Check that no `[mcp_servers.pseudolife-memory...]` table
   is left.
3. Now delete those entries from `hooks.json`, and leave other tools'
   entries. Check that no entry names the folder `pseudolife/hooks` any
   more.
4. Delete the folder `~/.codex/pseudolife` and the file
   `~/.codex/.pseudolife-setup.lock`.
5. If you added the Pseudolife plugin to Codex yourself
   (`pseudolife-memory@pseudolife-mcp`), remove it and its marketplace in
   Codex's plugin manager.

**Gemini CLI**

```bash
gemini mcp remove pseudolife-memory -s user
```

**Claude Desktop:** remove `pseudolife-desktop` from `mcpServers` in
`claude_desktop_config.json` (macOS `~/Library/Application Support/Claude/`,
Linux `~/.config/Claude/`, Windows `%APPDATA%\Claude\`, or for the Store
build `%LOCALAPPDATA%\Packages\Claude_*\LocalCache\Roaming\Claude\`). Also
remove `pseudolife-memory` there if its `env` sets `PSEUDOLIFE_WRITER_ID` to
`claude-desktop`: older installers used that name. Then fully quit the app
and start it again.

**Google Antigravity:** remove only `pseudolife-memory` from `mcpServers` in
`~/.gemini/config/mcp_config.json`.

**Any other agent:** remove the entry that you pasted into its
configuration.

**Standing instructions.** Where the installer added its block of memory
instructions, delete that block from `~/.codex/AGENTS.md` (or
`~/.codex/AGENTS.override.md`, which the installer uses when it has text),
`~/.gemini/GEMINI.md`, `~/AGENTS.md` or `~/.claude/CLAUDE.md`. It starts at
the comment `<!-- Pseudolife's standing memory instructions, in full.` (up to
0.34.0: `<!-- The full standing memory-loop instructions.`), is a copy of
`examples/CLAUDE.memory.md`, and ends with the line `the repo installer
(...), which wires it.` Keep anything that you wrote after it.

### 4. Remove the containers

Run this outside the checkout's `ops` folder:

```bash
docker compose -p pseudolife-mcp down
```

It removes the containers and their network. It does not remove a volume.
One small container stays, `pseudolife-mcp-keep-volumes` (after an update
perhaps with a number behind the name): it keeps your memory safe from
`docker volume prune -a`. Leave it while you keep the volumes; step 9 removes
it.
If you chose another project name, use it after `-p` (`docker compose ls -a`
lists the names). If a stack manager deployed the bank, remove the stack
there instead and keep its volumes.

### 5. Remove the images

List them first:

```bash
docker image ls --format '{{.Repository}}:{{.Tag}}' | grep -E '^(ghcr\.io/pseudogiant-xr/)?pseudolife-(pg|daemon|daemon-rust|extractor):'
```

In PowerShell:

```powershell
docker image ls --format '{{.Repository}}:{{.Tag}}' | Select-String '^(ghcr\.io/pseudogiant-xr/)?pseudolife-(pg|daemon|daemon-rust|extractor):'
```

Then `docker image rm <name>` for each line. Docker refuses the
image that the container left in step 4 runs on (`pseudolife-pg`, or the
daemon's); leave that one until step 9. The list includes the copies
that an update or a rerun of the installer keeps for a rollback.

The build also left a build cache, which Docker does not label by project.
`docker builder prune` frees it, and with it the build cache of every other
project on the machine.

### 6. Remove the firewall rule (Linux, only if the installer added one)

```bash
sudo ufw status numbered      # the rule's comment is "pseudolife dream shim"
sudo ufw delete <number>
```

### 7. Remove the client

- **Linux and macOS:** delete the folders `bin`, `runtimes` and `compose` in
  `~/.local/share/pseudolife-mcp`, and the link `~/.local/bin/pseudolife-mcp`
  if it points there.
- **Windows:** delete the same three folders in
  `%LOCALAPPDATA%\pseudolife-mcp`, and remove
  `%LOCALAPPDATA%\pseudolife-mcp\bin` from your user `PATH`.

Delete only those three folders, not the folder that holds them: on a
machine that once ran the retired lite tier, the same folder holds that
bank.

### 8. Remove the working files and the logins

In `~/.pseudolife-mcp`, delete everything except `backups`, `documents`,
`moves` and `update-engine`. That removes the login tokens, the downloads
and the update files. `moves` holds a full copy of the bank from each
move between machines (step 9).

In the checkout, delete `ops/docker-compose.override.yml` if its first line
starts with `# pseudolife-mcp install: managed override`. The installer and
the client left a backup beside each configuration file that they changed
(`*.bak-pseudolife-*`, `*.bak-<date>`, `.client-native-backup-*`); delete
those when you no longer want them.

**Keep `ops/.env` and the folder `~/.pseudolife-mcp/update-engine` for as
long as you keep the volumes.** `ops/.env` holds the bank's password and
token, and nothing else records the password. The folder records which
daemon ran the bank. If you delete the checkout, move `ops/.env` to a
private place first.

**To come back later:** put `ops/.env` back into `ops` in a checkout of the
same or a newer release and run the installer there. It finds the volumes
and keeps your memory. Without `ops/.env` the installer stops before it
changes anything, with `Existing volume ... was not recorded by this
install`. This way back is for a bank that the installer or a release
update (`pseudolife-mcp update`) set up.

### 9. Only when you are sure: delete the memory

Delete only volumes that step 1 named. Leave every volume in place, and the
container that holds them, if:

- step 1 showed an error, or no line for the bank or for the state;
- step 1 showed a line for both bank paths;
- two lines showed the same volume;
- you are not sure about a line.

If the containers were already gone, step 1 cannot name the volumes. Leave
them in place: they cost only disk space.

See which containers hold volumes of the bank, and which ones:

```bash
docker ps -a --no-trunc --filter label=org.pseudolife.keeps-volumes --format '{{.Names}}: {{.Mounts}}'
```

Usually that is one line, with the bank volume and the state volume from
step 1. Leave a container that holds any other volume: that volume may be an
earlier bank. Then keep `ops/.env` too, and leave a volume that Docker refuses
to remove as in use.

```bash
docker rm -f <container from that list>
docker volume rm <bank volume from step 1> <state volume from step 1>
docker volume rm <models volume from step 1>      # about 2.5 GB, can be downloaded again
```

Then delete the image that step 5 left, and `ops/.env` and the folder
`~/.pseudolife-mcp/update-engine`: without the volumes they open nothing.

Backups also hold the memory: `~/.pseudolife-mcp/backups`, `data/backups`
in a checkout, the folder named in `PSEUDOLIFE_BACKUP_MIRROR`, and any
other folder that you gave a backup or a restore as an option.
So does `~/.pseudolife-mcp/moves`, on this
machine and on the other one, if you once moved the bank between
machines. They stay until you delete them too. If
`ops/migrate-pg18.ps1` once moved this bank to PostgreSQL 18, it kept the
PostgreSQL 16 volume with the bank as it was then. These steps leave that
volume in place, unless step 1 names it; `docker volume ls` lists it.

What a retired lite install or the retired host-process daemon left on a
machine: [An older install](older-installs.md#what-a-retired-install-left-behind).
