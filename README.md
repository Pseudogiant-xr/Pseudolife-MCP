# Pseudolife-MCP

<!-- mcp-name: io.github.Pseudogiant-xr/pseudolife-mcp -->

[![Release](https://img.shields.io/github/v/release/Pseudogiant-xr/Pseudolife-MCP)](https://github.com/Pseudogiant-xr/Pseudolife-MCP/releases/latest)
[![CI](https://github.com/Pseudogiant-xr/Pseudolife-MCP/actions/workflows/ci.yml/badge.svg)](https://github.com/Pseudogiant-xr/Pseudolife-MCP/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

[简体中文](docs/i18n/README.zh.md) ·
[日本語](docs/i18n/README.ja.md) ·
[한국어](docs/i18n/README.ko.md) ·
[Português (BR)](docs/i18n/README.pt-br.md) ·
[Español](docs/i18n/README.es.md)

**Persistent long-term memory for Claude Code, Codex, and other MCP clients.**

An MCP server that gives coding agents a long-term memory that persists across
sessions — surviving context compactions and fresh tasks. Your coding agent is
the intelligence; this server is its memory on disk.

![Cortex Console — Observatory view](https://raw.githubusercontent.com/Pseudogiant-xr/Pseudolife-MCP/master/docs/images/cortex-console-observatory.png)

What you get:

- **Associative memory with honest forgetting** — a flat similarity store
  ranked by hybrid dense-plus-lexical retrieval, with conflict detection
  that admits potential updates while preserving earlier source notes;
  whole-note replacement is explicit. (The measured verdict: a preregistered
  ablation campaign found the previous 8-band continuum tied a flat store
  on every gate, so the simpler structure ships. The multi-band presets
  were retired on 2026-11-02, and the daemon refuses them at startup.)
- **Canonical facts, not vibes** — one *current* value per `entity.attribute`
  slot (or a member set, for slots that hold many concurrent values);
  corrections supersede rather than silently overwrite, and the full
  version history survives.
- **Dreams** — a bundled local extractor, or any OpenAI-compatible endpoint
  (a Claude model on your Max plan, an OpenAI model via the Codex CLI on
  a ChatGPT plan, LM Studio, Ollama, vLLM), consolidates the memory stream
  into facts and a knowledge graph while you're not looking.
- **Lessons from its own work** — successes, dead-ends, and your corrections
  become do/avoid guidance surfaced at the start of every session.
- **A web console to watch it think** — the Cortex Console above, with
  cited world facts and session episodes.

These LongMemEval and BEAM numbers were measured on the Python engine.

Measured, with receipts — the **full 500-question LongMemEval sweep**, all
six question types, and every number ships with its committed run artifact:

| LongMemEval oracle, 500 questions | naive RAG | commit-gated cascade |
|---|---:|---:|
| accuracy, all six question types | 0.688 | 0.690 |
| context tokens per question | ~1210 | **~883** |
| knowledge-update slice (78 of the 500) | 0.859 | ~~0.936~~ (retired — see below) |

Equal accuracy to naive RAG across the whole benchmark on **~73% of the
context**, and better calibrated about what it does not know: on BEAM-100K's
abstention questions the fact spine scores **0.950** against naive RAG's
0.775, unchanged under two independent judges. Read that as calibration,
not recall — in the budget-matched five-arm run of 2026-09-02 (rag 0.725 there;
one replicate, local judge) an arm served no memory at all scores 1.000 on
the same questions, because refusing is the right answer there and an
empty context always refuses. The fact spine loses where an answer has to
be aggregated across sessions. The second claim to survive a judge swap is
a win rather than a wash: re-run on 2026-09-04 with the hybrid arm
**budget-matched** to the control at 6 turns, the same 500 questions give
hybrid **0.730** against naive RAG's 0.690 under the local judge and
**0.736** against 0.694 under `claude-opus-5` — paired **+0.040 / +0.042**,
p 0.015 / 0.013 — bought with *more* context, ~1229 tokens against the
control's ~1124, not less, and carried mostly by temporal-reasoning
questions. Graded by a local, byte-reproducible judge (the cross-judge check
names its second judge) — compare within rows, never against GPT-judged
leaderboards.

> **Retired 2026-08-25 (#188): the 0.936 knowledge-update headline.** It was
> measured on the 2026-07-30 bench stack (Qwen3.6-27B answerer and judge).
> Re-running the same 78 questions after the 2026-08-17 migration to
> Qwen3.8-27B puts the cascade at **0.846**, below the naive-RAG control —
> which lands on 0.859 on both stacks. The cascade serves the fact-spine
> answer unless that channel says "I don't know", so it measures the
> *answerer's* abstention behaviour as much as the memory: 32/78 abstentions
> at 46/46 commit precision on the old stack, 22/78 at 0.839 on the new one.
> The 500-question table above is on the older judge and has not been
> re-judged, so read its cascade row as an upper bound.

Full tables, the per-type breakdown, both stacks side by side, and every
artifact: [Benchmarks](docs/guide/benchmarks.md).

## Quickstart

The installer is the recommended route. It sets up a Docker bank with the
dream extractor you choose (the bundled local sidecar by default) and wires
your coding agents through the native `pseudolife-mcp` client, which needs no
host Python. Where the native client cannot serve the machine, the installer
refuses before it changes anything and names the fix.

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"   # Linux / macOS
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)   # Windows
ops/install.sh          # Linux / macOS
ops\install.ps1         # Windows (pwsh 7+)
```

What it asks and what it sets up: [Durable tier — Docker](#durable-tier--docker-recommended-for-a-long-lived-bank).

Then in your coding agent: *"remember that my staging box is haze-02"* →
the agent calls `memory_store`; next session, *"which box is staging?"* →
`memory_search` finds it. Browse everything at the Cortex Console:
<http://127.0.0.1:8765/ui/>.

### An existing lite bank

The lite tier (the pip package with an embedded PostgreSQL bank and no
Docker) is retired: there are no new lite installs, the installer refuses a
machine that still holds a lite bank, and the native client does not open
one. Move that bank to the Docker tier with [Move a lite bank to
Docker](docs/guide/configuration.md#move-a-lite-bank-to-docker), which backs
the stopped bank up with the pip release that still opens it and restores it
into the new Docker bank.

## Durable tier — Docker (recommended for a long-lived bank)

The bank with the bundled extractor, external volumes, health-checked
services, and backup/rollback tooling. It requires:

- Docker, with the compose v2 and buildx plugins;
- at least one MCP-capable coding agent. The installer registers Claude Code,
  Claude Desktop, Codex, Gemini CLI and Google Antigravity; anything else
  gets paste-ready config ([provider matrix](docs/guide/providers.md)).

For Portainer, Dockge, Komodo or a plain compose folder, use the
[supported external-stack path](docs/guide/install-and-move.md#running-under-portainer-or-another-stack-manager);
never hand-flatten the source compose.

One command from clone to first memory:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"   # Linux / macOS
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)   # Windows
ops/install.sh          # Linux / macOS
ops\install.ps1         # Windows (pwsh 7+)
# Codex: add --client codex / -Client codex
# Codex defaults to automatic hook-source detection and asks once for approval.
# Unattended hook approval: --codex-hook-trust yes / -CodexHookTrust yes
# Instructions only: --codex-hooks skip --instructions append
# PowerShell equivalent: -CodexHooks skip -Instructions append
# Both:  add --client both  / -Client both
# Gemini: add --client gemini — or several: --client claude,codex,gemini
# Other MCP agents (Cursor, Windsurf, Zed, ...): --client generic
```

### What the installer asks

The installer starts with three questions and a preflight, in this order:

1. **Where the memory bank lives:**
   - on this machine (the default, and everything below);
   - on another machine that already runs it: a client-only install that
     asks for the daemon's URL and a pairing code from
     `pseudolife-mcp invite`, or a token;
   - on this machine with other machines connecting to it (see
     [Sharing one bank across machines](docs/guide/remote-bank.md)).
2. **Which agents to wire.** A multi-select, with a capability matrix
   showing exactly what each one gets: session briefing, per-turn
   discipline, standing file.
3. **The preflight** runs next, with one exact fix line per missing
   prerequisite, Docker's compose v2 and buildx plugins included.
4. **Which dream extractor** should consolidate memories
   ([the modes](#dream-extractor-modes)).

### Dream extractor modes

The **dream extractor** consolidates memories into facts. The modes:

- **sidecar**: the bundled local CPU model (~11.8 GB image). No Claude plan
  is needed, and it keeps every memory on the box. It needs the memory for
  a local model: on a host whose Docker reports 4 GiB or less (rounded to
  the nearest GiB), an install that names no mode is refused rather than
  given the sidecar
  ([memory](docs/guide/install-and-move.md#daemon-engine)).
- **claude-only**: the lightest install. A Claude model runs through a CLI
  shim: `claude-opus-5-6` at high effort by default since 2026-12-23, not
  yet measured on the extraction ladder. The default before it,
  `claude-opus-5-5`, cleared that gate against `claude-opus-5`. It needs a
  logged-in Max-plan `claude` CLI. The sidecar image is **never built or pulled**
  (~11.8 GB lighter), and dreams pause while the shim is down.
- **claude-fallback**: the Claude shim primary, the bundled sidecar as
  automatic fallback (Max-plan CLI plus the ~11.8 GB image).
- **openai-only / openai-fallback**: the same two shapes with an OpenAI
  model via the Codex CLI shim on a signed-in ChatGPT plan: GPT-5.6, GPT-6,
  GPT-6.1, GPT-6.2 or GPT-6.3 (`gpt-6.1-terra` by default). It replaced
  `gpt-5.6-terra` on 2026-12-23, when OpenAI retires that model from Codex; a
  host still set to it is served by its successor. Historical single-run ceiling probes
  (2026-09-01) scored GPT-5.6 Terra and Luna level with the Claude ceiling
  rungs on the extraction bench, but no paired ladder run, the gate
  `claude-opus-5-5` passed, has measured any of them; see the
  [dreaming guide](docs/guide/dreaming.md).
- **endpoint / endpoint-fallback**: any OpenAI-compatible server you name
  (`--extractor-url`, `--model`: LM Studio, Ollama, vLLM, a hosted API),
  alone or with the sidecar as fallback.

The earlier names `sonnet-*` and `codex-*` still work as deprecated
spellings.

### What the installer sets up

After the questions, the installer:

1. brings the stack up;
2. installs the selected clients' session hooks, where the client has a
   hook system;
3. registers the MCP transport: the stdio shim by default, with a
   per-provider writer id. Direct HTTP via `--transport http` carries no
   token, so it does not work against the token-gated daemon an install
   sets up;
4. health-checks the daemon;
5. finishes with a per-agent ladder of what got wired and what that
   agent's platform cannot support;
6. opens the Console in your browser, signed in (`pseudolife-mcp console`,
   which an unattended install names instead of running).

The installer is idempotent: re-run it any time. `--extractor <mode>`
switches extractor setups. See [unattended installation](#unattended-install)
for explicit extractor, client and trust choices.

### Codex hooks and standing instructions

Codex setup offers one choice:

- enable automatic memory briefings, reminders, and session cleanup (plus,
  where the agent board is on, a board check-in at session start and a
  new-mail hint per prompt);
- use standing instructions only;
- skip.

Automatic setup reuses an enabled PseudoLife plugin or installs the three
lifecycle hooks, backs up configuration, approves only their exact current
definitions, and verifies execution. If verification fails, the same
approval allows the standing memory block as a fallback; setup reports the
remaining repair step.

The installer sets up no hooks for Gemini CLI and generic agents. It appends
the standing block to their global instructions file instead
(`--instructions skip` prevents that). Claude Desktop and Google Antigravity
get neither; the server's own short instructions guide them.

The related flags:

- `--instructions append` always writes the block from
  `examples/CLAUDE.memory.md` into `~/.claude/CLAUDE.md` /
  `~/.codex/AGENTS.md` / `~/.gemini/GEMINI.md` (useful for subagent
  visibility even with hooks).
- `--codex-hooks skip --instructions append` sets up instructions only.
- `--codex-hook-trust yes` / `-CodexHookTrust yes` approves the Codex
  hooks. Without that explicit approval, unattended setup does not grant
  trust.
- Explicit `--instructions skip` prevents fallback edits.

### Agent board and bearer token

The installer also turns the agent board on:

- it mints a bearer token in `ops/.env` (owner-only, never printed);
- it gives each shim client it wires an owner-only token file;
- re-running it on an existing install adds that file to the Claude Code
  registration in place.

The ladder's last line, and `pseudolife-mcp doctor`, say whether the board
is on or why it is off.

`--no-token` / `-NoToken` is refused, because an install needs a bearer
token. `--no-token=0` / `-NoToken:$false` clears a `--no-token` an earlier
run recorded
([Turning the board on](docs/guide/configuration.md#turning-the-board-on)).

Use `doctor --host codex` or `--host claude-code` for a compact coordination
snapshot: reachability, bearer admission, registration evidence, tool
inventory and configured wake are separate. Default doctor is read-only;
health and a configured wake path do not prove delivery. The
[coordination diagnostic quickstart](docs/guide/configuration.md#coordination-diagnostic-quickstart)
covers saved-instance checks and an explicitly disposable mail proof.

### Linux and Docker Engine notes

**The `docker` group.** On Linux (Docker Engine) your user must be in the
`docker` group: `sudo usermod -aG docker $USER`, then log out/in (the
preflight checks this).

> [!WARNING]
> Membership of the `docker` group is equivalent to root on that machine:
> that is how Docker works, not something Pseudolife adds. To avoid granting
> it, run the installer from an account that already uses Docker. Rootless
> Docker and Podman are not supported yet
> ([#1642](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/1642)).

**buildx.** Docker Engine also needs the buildx plugin, which Docker
Desktop bundles: the Dockerfiles' `RUN --mount` caches need BuildKit, and
without buildx the build dies with "the --mount option requires BuildKit".
The preflight fails without it and prints the install line for each distro:

- Arch: `sudo pacman -S docker-buildx`
- Debian/Ubuntu with Docker's repository, or Fedora: `docker-buildx-plugin`

**Host firewall.** In the Claude and Codex CLI shim extractor modes on
Linux, `ops/install.sh` also checks that the daemon's container reaches the
shim on the host. A host firewall such as ufw can drop that traffic, and
dreams then pause (or fall back to the sidecar) while the shim itself looks
healthy. The summary marks `[!] Extractor shim`, and a warning above it
names the cause.

When ufw is enabled with a dropping input policy, that warning names the
narrowest rule:

```text
sudo ufw allow from <the daemon's network> to <docker0 address> port <shim port> proto tcp
```

`--firewall-rule ask|yes|no` (default `ask`) decides whether to add it:

- `ask` offers it once at a terminal, defaulting to no, and probes again
  once the rule is added;
- an unattended run changes no firewall unless given `--firewall-rule yes`,
  and prints the command instead.

`ops/install.ps1` has no equivalent: the check and the flag are Linux-only.

### Unattended install

For an agent or script, select unattended mode explicitly:

```bash
ops/install.sh --yes
# Windows (pwsh 7+):
# ops/install.ps1 -Yes
```

**What selects it.** `--yes` / `-Yes`, `PSEUDOLIFE_UNATTENDED=1`, and no
terminal on stdin all select the same no-prompt behavior. A pseudo-terminal
does not identify an agent: set that environment variable or pass the flag
when no person can answer. The header says "Unattended install", and each
default choice is reported.

**What it does not grant.** These options take documented defaults; they do
not grant consent to optional firewall, exposure, hook trust or scheduled
jobs.

**The defaults, and what overrides each:**

| Choice | Unattended default | Override |
|---|---|---|
| Extractor | The CPU sidecar on a fresh local install. A client-only install has no extractor choice. | `--extractor` / `-Extractor` |
| Clients | Omitted `--client` / `-Client` selects installed Claude, Codex and Gemini CLIs, and Google Antigravity (`shim` transport only) when `~/.gemini/config` exists, or `generic` when none are found. A rerun of a local install starts from its saved list ([Antigravity](docs/guide/providers.md#gemini-cli)). | Explicit client flags. Bank on this computer: name every app you use, because the list replaces the saved one. Bank on another computer (client-only install): [one run for each app](docs/guide/remote-bank.md#with-the-installer-client-only-path) |
| Existing legacy hooks | Kept. | `--claude-legacy-hooks remove` / `-ClaudeLegacyHooks remove` |
| Codex hooks | They receive no trust. | `--codex-hook-trust yes` / `-CodexHookTrust yes`; or choose `--codex-hooks skip --instructions append` for standing instructions |
| Gemini and generic standing instructions | Their standing-instruction prompt's Enter default: append to `~/.gemini/GEMINI.md` or `~/AGENTS.md`. | `--instructions skip` / `-Instructions skip` skips that choice |
| An `ask` firewall rule | Skipped with the finishing command. | On Linux, `--firewall-rule yes` authorizes that rule |
| An `ask` client-update schedule | Skipped with the finishing command. | Client-only `--client-update-schedule yes\|HH:MM` opts into its timer |

The Console is not opened; the summary prints `pseudolife-mcp console`.
The tunnel was retired: `--tunnel` / `-Tunnel` is refused before the host
changes. See [Tunnels](docs/guide/tunnels.md) to remove one an earlier
release set up.

**Reruns:**

- Reruns reuse the installer choices recorded in `ops/.env`; explicit flags
  override them.
- They preserve unchanged managed files and shim runtimes, and skip Docker
  startup/build when the checkout, configuration and running images match
  the last healthy install. Stopped containers use existing images.
- Older endpoint and CLI-shim configurations are recovered from their
  managed settings and shim autostart records. If an older local endpoint
  named `extractor` has no record identifying its family, repeat its
  original extractor flags once; the installer preserves the configuration
  instead of guessing a CLI family from the port.
- Docker reruns also check stack ownership, recorded volumes, credentials
  and ports before changing anything; `--yes` does not bypass these
  refusals. Use the
  [installer recovery table](docs/guide/install-and-move.md#installer-refusals)
  when preflight stops.

**An existing remote bank.** Use `--client-only --daemon-url <url>` with
`--token-file <existing-path>` or `--pairing-code <code>` (PowerShell:
`-ClientOnly`, `-DaemonUrl`, `-TokenFile`, `-PairingCode`). To create a new
private token file, use `--token-file <new-path> --read-token` and supply
the token through stdin; PowerShell uses `-TokenFile <new-path> -ReadToken`
with the same stdin requirement. An unattended run refuses terminal token
input instead of waiting for it. Name one app with `--client` / `-Client`, and
use [one run for each app](docs/guide/remote-bank.md#with-the-installer-client-only-path):
a run gives its one token file to every app that it sets up.

Image sizes, the Windows WSL2 memory cap, and what the installer automates:
[the containerized install](#install--containerized-any-os) below.

<details>
<summary>Manual install (the steps the installer automates)</summary>

```bash
ops/preflight-native.sh --client codex    # or ops\preflight-native.ps1 -Client codex
# Start Postgres and the Rust daemon from the prebuilt images: follow the
# fresh-host steps of "Running under Portainer or another stack manager"
# (docs/guide/install-and-move.md). They create the two volumes, an .env
# with the bank password and the bearer token (client.token), and start
# the self-contained docker-compose.stack.yml.

# Verify, then wire the transport into one or both clients. The daemon
# requires that bearer, so each registration names the owner-only
# client.token file those steps wrote (PSEUDOLIFE_MCP_TOKEN_FILE), and the
# token itself stays off the command line and out of client configuration.
curl http://127.0.0.1:8765/health

# Stdio shim (per-session episode identity). `pseudolife-mcp` here is the
# native client, which the installer sets up (no host Python; a client-only
# install sets up just the client); there is no package to pip install.
# PSEUDOLIFE_MCP_NO_SPAWN=1 makes the shim wait for the container: it then
# starts no daemon, even one PSEUDOLIFE_MCP_SERVE_COMMAND names; set it on
# Docker-tier registrations like these.
claude mcp add --scope user pseudolife-memory \
  -e PSEUDOLIFE_WRITER_ID=claude-code -e PSEUDOLIFE_MCP_NO_SPAWN=1 \
  -e PSEUDOLIFE_MCP_TOKEN_FILE="$HOME/pseudolife-stack/client.token" \
  -e PSEUDOLIFE_MCP_DAEMON_URL=http://127.0.0.1:8765 -- pseudolife-mcp
codex mcp add pseudolife-memory \
  --env PSEUDOLIFE_WRITER_ID=codex --env PSEUDOLIFE_MCP_NO_SPAWN=1 \
  --env PSEUDOLIFE_MCP_TOKEN_FILE="$HOME/pseudolife-stack/client.token" \
  --env PSEUDOLIFE_MCP_DAEMON_URL=http://127.0.0.1:8765 -- pseudolife-mcp

# Direct HTTP has no token file, so a bare HTTP registration fails against
# this stack; for HTTP with the bearer see "Wire into your coding agent".

# Reinforce the protocol-level memory loop with a global standing instruction:
cat examples/CLAUDE.memory.md >> ~/.claude/CLAUDE.md
cat examples/CLAUDE.memory.md >> ~/.codex/AGENTS.md
# (PowerShell: Add-Content "$env:USERPROFILE\.claude\CLAUDE.md" (Get-Content examples\CLAUDE.memory.md -Raw))
```

Optional knobs live in `ops/.env` (`cp ops/.env.example ops/.env` — the
install/update scripts scaffold it too; every value is commented, a missing
file runs entirely on defaults).
</details>

## What this is

A memory engine exposed over MCP. There's no chat UI and no LLM doing the
thinking: your coding agent is the intelligence, and these are tools it
calls to store and recall what matters. Models *are* bundled as plumbing:
embedding weights for retrieval, downloaded once by the Rust daemon, and
the optional CPU extractor sidecar that consolidates memories into facts
while you sleep.

Where it sits among the common approaches to agent memory — each column
is a fair tool for what it's for; this table is about *what question each
one answers*, not who's wrong:

| | notes file (`CLAUDE.md`) | auto-journaling plugin | plain vector store | Pseudolife-MCP |
|---|---|---|---|---|
| Survives sessions and compactions | yes | yes | yes | yes |
| "What is X *now*?" has one current answer | if you curate it | no — replays what happened | no — every stored version competes at recall | yes — slot-keyed cortex |
| A canonical-fact correction replaces the old value | you edit the file | appended beside it | old and new both retrievable, unranked by recency of truth | cortex supersedes, with full version history kept |
| Facts know their age and go stale | no | no | no | dated, freshness-decayed, quarantined when stale |
| Distils do/avoid lessons from its own outcomes | no | no | no | yes |
| Benchmark numbers ship with their raw run artifacts | — | typically no | typically no | every published number, test-enforced |

Auto-journaling records what the agent *did*; Pseudolife curates what it
*learned*. Both are useful — they answer different questions. Named
alternatives — Mem0, Zep/Graphiti, Letta, Cognee, memU, Memori — and the
cases where one of them is the better pick:
[Comparison](docs/guide/comparison.md).

It layers several complementary stores:

- the **associative store**: a flat embedding store ranked by cosine
  similarity fused with a BM25 lexical pool (on by default), with
  conflict-aware admission and explicit source-note replacement. The
  earlier 8-tier banded layout was retired on 2026-11-02;
- the **cortex**: slot-keyed canonical facts (one *current* value per
  `entity.attribute`, or a member set for set-valued slots) with provenance
  tiers and contender parking instead of silent overwrites;
- a typed **knowledge graph** over those facts, with a closed relation
  vocabulary and on-read inference;
- the **world cortex**: durable *cited* facts about external reality, with
  age-decayed trust;
- **procedural lessons** learned from the agent's own work;
- a **reference bank** for document RAG, stored in the bank since schema
  v57.

The canonical layers in depth:
[the memory model](docs/guide/memory-model.md). The graph and multi-hop
recall: [retrieval](docs/guide/retrieval.md).

State lives in Postgres (the durable source of truth) behind a single
long-lived daemon; every session attaches through a thin stdio shim
(installer default — per-session identity) or directly over HTTP
(single-session setups). The result: Claude can pick up where it left
off, correct itself when facts change, and reason over relationships —
without you re-explaining context each session.

## Documentation

This README is the front door — install, wiring, and the basic loop. The
deep material lives in the user guide:

| Page | What's in it |
|---|---|
| [Install and move](docs/guide/install-and-move.md) | Installer setup, moving a bank (a lite bank included), and running under Portainer or another stack manager |
| [Configuration](docs/guide/configuration.md) | Env vars, tuned defaults, toolset tiers, stdio shim, LAN sharing, data layout, backups, schema history |
| [Providers](docs/guide/providers.md) | Capability matrix per coding agent, memory instruction layers, AGENTS.md standard, Codex hook setup and verification, writer ids |
| [Retrieval](docs/guide/retrieval.md) | Reranker, BM25 hybrid, abstention floors, ranking-trace debugging, `memory_recall`, the knowledge graph |
| [Dreaming](docs/guide/dreaming.md) | Extractor tiers, the bundled sidecar, upgrading the extractor, a Claude or OpenAI model with local fallback, cadence, deep dream, consolidation |
| [Episodes & sessions](docs/guide/episodes.md) | Daemon-owned session episodes, the briefing hook, nested sub-episodes, tags |
| [The memory model](docs/guide/memory-model.md) | Cortex slots, provenance contenders, world cortex, lessons, temporal/HLC stamps |
| [Benchmarks](docs/guide/benchmarks.md) | LongMemEval results; why extraction quality dominates |
| [Comparison](docs/guide/comparison.md) | Mem0, Zep/Graphiti, Letta, Cognee, memU, Memori — the axes, and when to use something else |
| [Security posture](docs/guide/security-posture.md) | Memory poisoning (ASI06): every shipped mitigation, and what is not defended |
| [Sharing one bank across machines](docs/guide/remote-bank.md) | Exposing the daemon over Tailscale, a LAN or a proxy; per-machine principals; client-only installs |
| [Secure MCP Tunnels (retired)](docs/guide/tunnels.md) | Removing a ChatGPT developer-app tunnel an earlier release set up: revoking its access, its autostart and its files |
| [Agent isolation](docs/guide/agent-isolation.md) | The test suite's own Postgres login, and running agent sessions under a separate account that cannot reach the bank's keys |
| [Coordination recovery](docs/guide/coordination-recovery.md) | Agent mailboxes, maintainer passkeys and the board's audit log after a database restore |

Plus [`evals/README.md`](evals/README.md) (full benchmark methodology) and
[CONTRIBUTING](CONTRIBUTING.md).

## Tools exposed

The surface was consolidated 2026-07-02 (55 → 32 tools; now 38 with
`memory_toolset`, the set-slot pair, coordination and `memory_reinstate`).
Lifecycle families became verb-dispatched tools (`memory_dream`,
`memory_forget`, `memory_graph_review`), and dump/introspection views moved
to the Cortex Console (REST). The manifest is agent context every session,
so it stays lean.

| Tool | Purpose |
|------|---------|
| `memory_store(text, source?, tags?, origin?, episode?, authority?, distortion_tolerance?)` | Remember one durable fact / decision / observation (canonical facts reach the cortex via the dream pass or `memory_fact_set`); `authority`/`distortion_tolerance` label the speech act and how exactly it must survive — `auto` (default) is a deterministic form heuristic, no model call, and both labels are inherited through supersession unless restated |
| `memory_search(query, top_k?, filters..., rerank?, bm25?, explain?, verbose?)` | Associative retrieval; canonical `cortex` facts surface ahead of recall hits, each dated (`asserted_at` / `last_confirmed` / human `age`, plus `stale` when it has rotted); `explain=True` attaches a ranking trace |
| `memory_recent(n?, sources?, episodes?, tags?, verbose?)` | Newest stores, timestamp-ordered (debug + session catch-up) |
| `memory_supersede(old_text?, new_text, entry_id?)` | Correct the selected entry by ID, or one unique exact-text match; ambiguous/missing targets fail closed. Keep the old entry as history; `derived_flagged` names canonical facts built on it (flagged, never rewritten) |
| `memory_reinstate(entry_id, operation_id, expected_..., evidence_packet_sha256, reviewer_ids, reason)` | Reinstate one independently reviewed retired entry under its durable ID; Postgres-only, named-principal, exact-preimage, append-only and idempotent. Refuses any trace invalidation and never confirms derived cortex facts |
| `memory_forget(scope, ...)` | Forget from one store: `memory` and `fact` hard-delete; `world` and `lesson` retire the slot with an audit row, reversibly (filters and the bulk-delete confirmation: details below the table) |
| `memory_stats()` | Store occupancy, hit rates, totals |
| `memory_agents(action?, project?, task?, status?, lease?, worktree?, repository_id?, path?, expect?, children?, park_reason?, park_needs?, park_clear_by?, park_resume?, park_expires?, name?)` | Experimental peer awareness or update of the caller's registered context, on by default for authenticated installs ([coordination](docs/guide/configuration.md#experimental-agent-coordination)): `list` peers, `update` your own row, `claim`/`release` an advisory lease or file claim (details below the table) |
| `memory_message(action, to?, text?, request_id?, reply_to?, after?, message_id?, clears?, urgent?, limit?, peer?, ack?)` | Experimental addressed mail: `send`, non-destructive `receive`, explicit recipient `ack` and read-only `history`; requires authenticated adapter binding, remains outside memory retrieval, and never grants user approval (addressing, receipts and the `wake` decision: details below the table) |
| `memory_get(entry_id)` / `memory_reinforce(entry_id)` | Dereference a memory id to its full episode (+ `consolidated_into`); reinforce it after finding it useful |
| `memory_fact_get(entity, attribute, verbose?)` | The one CURRENT canonical value at a slot (+ parked contenders); on an empty slot returns ranked `candidates` (same-entity, then similar slots); aged/contested facts carry a ready-made `correct_with` call (as do `memory_search` / `memory_world_search` hits) |
| `memory_fact_set(entity, attribute, value, origin?, confidence?, episode?, freshness_class?, authority?, distortion_tolerance?)` | Assert a canonical fact deliberately (insert / confirm / supersede / contest); `freshness_class` (`auto` default) says how fast the slot rots — `auto` infers it from the entity's kind; `authority`/`distortion_tolerance` (`auto` = deterministic form heuristic, no model call) inherit the slot's labels unless restated |
| `memory_fact_resolve(entity, attribute, accept)` | Settle a contested slot — adopt (`true`) or discard (`false`) the contender |
| `memory_set_add(entity, attribute, member)` / `memory_set_remove(entity, attribute, member)` | Add/confirm or retract one member of a set-valued slot (many concurrent values, e.g. tags — not one NOW value); a scalar there converts to a set one-way on first `memory_set_add`, except a number-led aggregate scalar ("32", "$1,500"), which is protected — the add parks as a contender instead. Read with `memory_fact_get`, which returns `{kind: "set", members, removed}` for these slots |
| `memory_history(entity, attribute?, as_of?)` | With `attribute`: version timeline at a slot, with writer/temporal stamps; `as_of` (ISO-8601 or epoch seconds) keeps only the versions written by then. Without: the entity's causal chain — dated fact/entry/edge/lesson events ("what led to X") |
| `memory_world_set(entity, attribute, value, source_url?, ...)` | Assert a cited WORLD fact (external knowledge; age-decayed trust by freshness class) |
| `memory_world_search(query, top_k?, verbose?)` | Search world facts — each carries `effective_confidence`, a `stale` flag, and its citation |
| `memory_outcome(task, outcome, about?, detail?, polarity?, episode?, used_ids?)` | Record a procedural outcome signal (`success`/`failure`/`correction`); the dream distils signals into lessons. `used_ids` names the search hits the work actually turned on — each credits every `retrieval_events` row in the session window that served it with a `retrieval_uses` label (`used_via=outcome`), the relevance signal a learned reranker trains on; same session, within `use_window_seconds`, or nothing is credited |
| `memory_lesson_search(query, top_k?, verbose?)` | Recall learned lessons for the task at hand — heed `polarity` `-` dead-ends; `re_verify` flags lessons whose subject facts changed since |
| `memory_dream(action, limit?, commit_token?, cursor?, apply?, snippets?, run_id?)` | Drive the dream: `status` / `pull` / `commit` / `run` / `runs` / `rollback` / `deep` (details below the table) |
| `memory_graph_review(action?, proposal_id?, proposal_ids?, proposals?, scope?, src?, dst?, relation?, store?)` | Work the review queue: `list` / `propose` / `relate` / `dismiss_pair` / `dismiss_slot_pair` / `restore_slot` / `accept_link` / `reject_link` / `accept_merge` / `accept_junk` / `reject_entity` (details below the table) |
| `memory_session_title(title, episode?)` | Name THIS session's auto-opened episode (default titles are generic); `episode` is your session handle from the briefing — concurrent sessions share one HTTP connection, so pass it to land the rename on your own episode |
| `memory_episode_start(title, hint?, episode?)` / `memory_episode_end(episode?)` | Open/close a nested sub-episode for a substantial task; entries stored while open carry its id; `episode` is your session handle so the nest/pop lands in your own tree when several sessions run concurrently |
| `memory_episode_summary(id)` | Stats + tag/source distribution + recent entries within an episode |
| `memory_consolidation_candidates(query?, episode?, ...)` | Cluster near-duplicate memories ripe for consolidation |
| `memory_consolidate(replaces?, new_text, source?, tags?, entry_ids?)` | Replace selected entries with one canonical note; validate every ID (or unique exact text) before any changes |
| `memory_graph_relate(src, relation, dst, ...)` | Assert a typed edge (closed relation vocabulary; re-assertion bumps confidence) |
| `memory_graph_unrelate(src, relation, dst)` | Retract an edge (superseded, kept for audit) |
| `memory_alias(entity, alias)` | Bind an alternative name — lookups resolve aliases first |
| `memory_graph(entity, depth?, include_facts?, to?, relation_filter?)` | Entity neighborhood (≤3 hops) with derived transitive/inverse edges and per-edge `EXTRACTED/INFERRED/AMBIGUOUS` provenance tags; `to` returns the shortest path between two entities |
| `memory_recall(query, hops?, top_k?, verbose?)` | Multi-hop retrieval for relational questions; `low_confidence: true` → fall back to `memory_search` |
| `memory_relation_define(name, description, ...)` | Grow the closed relation vocabulary (deliberate, rare act) |
| `document_ingest(path, source?)` | Index a file (txt/md/pdf/html) from the daemon's documents directory (Docker: `~/.pseudolife-mcp/documents`, passed as `/documents/<name>`) verbatim in the reference bank — the lossless complement to agent-side distillation ([division of labor](docs/guide/memory-model.md#background-documents--the-reference-bank)) |
| `document_search(query, top_k?)` | RAG search over the reference bank only |
| `memory_toolset(action)` | Check or change this principal's visibility tier: `status` / `expand` / `collapse` |

Five rows above are summaries. The rest of what those tools do:

**`memory_forget`**

- Scope `memory` selects by text/substring/source/episode/tag. Several
  filters narrow the match (AND across kinds, like `memory_search`).
- In scope `memory`, a match over `memory.delete_confirm_threshold` entries
  (default 20) is refused with `would_delete` until the call repeats with
  `confirm_bulk=true`.
- Scopes `memory` and `fact` hard-delete.
- Scopes `world` and `lesson` (by entity/attribute) retire the slot with an
  audit row, reversible via `memory_graph_review(action="restore_slot")`.

**`memory_agents`**

- It lists peers active within the hour (three hours while holding a
  lease), each status with its age and a stale flag past two hours, and
  counts the rest as `idle_omitted`.
- Each row is listed by its session's `name`: the title Claude Code or
  Codex shows, else one the agent set with `name`, else its
  `memory_session_title`, else its label and short id
  ([board names](docs/guide/configuration.md#board-names-and-finding-a-session)).
- `update` sets project, task, status, `expect` (seconds until the status
  is overdue), `children` and the park record.
  - `children` are the labels of subagents working under the caller's
    address, which only read the board. The Claude Code plugin's subagent
    hooks keep their own entries there, and a Codex subagent's own row
    carries its `parent_agent_id`.
  - The park record says why the session stopped, what clears it, who can,
    and what to do then. A plain status keeps a live park, `done`
    included; a new task or `park_reason` empty ends it, and every listed
    row carries it.
- `claim`/`release` take or free an advisory `lease`, or an advisory claim
  on one exact repository file: `worktree` + relative `path` through the
  stdio shim; a hashed `repository_id` + `path` over direct HTTP; no globs,
  directories or edit enforcement
  ([exact repository file claims](docs/guide/configuration.md#exact-repository-file-claims)).
- Unknown episode scope stays unknown, and activity is not a resource
  reservation.

**`memory_message`**

- `send` needs `to`, `text` and a new unique `request_id`; reuse the id
  only to retry the identical send after an uncertain result. It goes to
  one agent (its id, or a unique prefix of 8+ hex characters), to
  `project:<name>` or to `all` (every attached, non-idle peer, at most 50,
  one request id for the burst, per-recipient receipts).
- `receive` is non-destructive; with `ack=true` it also acknowledges the
  mail it returns, in a compact result.
- `ack` is the explicit recipient acknowledgement (one id or several
  comma-separated, ids or prefixes).
- `history` is a read-only view of this instance's own retained sent and
  received mail (`limit` ≤ 50, optional exact `peer` id; no delivery,
  acknowledgement or wake).
- A subagent's own address (a Codex subagent) does not send
  (`child_send_refused`): its parent does.
- Each receipt carries the daemon's `wake` decision (`hinted`,
  `not_needed`, `rung`, `pending` when a path holds the ring and the
  sender does nothing, `withheld` with the parked need, `no_path`,
  `capped`); only a T3 Code recipient's receipt also names its
  `wake.route` (`t3`, or `listener` once its T3 ring mode was withdrawn):
  - a signed maintainer message, mail from the project's verified conductor
    (`pseudolife-mcp lease conductor`) and the daemon's message that a lease
    was granted to it can ring a peer without `urgent`, whatever its park
    says;
  - other mail rings a parked peer only when it clears what the peer
    declared it needs, or is `urgent`;
  - other mail rings a peer parked `done` only when it is `urgent` and comes
    from a listed maintainer principal or the park's named clearer;
  - other mail rings an idle peer that has not parked only when it is
    `urgent`; plain mail waits for its next turn
    ([park records and wake](docs/guide/configuration.md#park-records-and-the-wake-decision)).

**`memory_dream`**

- `run` uses the server-side extractor.
- `runs` is the audit trail of recent passes.
- `rollback` reverts the latest committed pass from its pre-image journal.
- `deep` is the full-corpus graph consolidation. It is a dry run unless
  `apply`, which snapshots the graph tables first. `snippets=false` omits
  candidate evidence. Responses carry evidence-enriched `merge_proposals`
  for near-duplicate triage, with long lists capped and their full counts
  under `truncated`.

**`memory_graph_review`**

- `relate` links a pair *and* dismisses its duplicate proposal in one call.
- Merge/entity decisions are audit-stamped `decided_by=agent` over MCP,
  `human` via Console.
- `list` takes `scope=<memory source>` (the project scope of the Console's
  Graph and Review views) to keep only analyzer findings whose entities
  carry that source. Queued proposals (`proposed_link` / `merge_candidate`
  / `junk_candidate`) always list. Omit it or pass `"all"` for everything;
  it is not a finding-kind filter.
- `proposal_ids` settles many id-actions in one call.
- An entity merge moves the pending proposals that named the folded entity
  onto the survivor under new ids, without their votes (or closes them with
  an audit row), so an id-action answering `not_pending` means list again.
- `restore_slot` undoes a `memory_forget(scope="lesson"/"world")`
  retirement: `store` + the retired `entity|attribute` key in `src` (or a
  bare entity to restore every retired aspect).
- In the slot keys `restore_slot` and `dismiss_slot_pair` take, a literal
  `|` inside an entity or attribute is spelled `%7C`; the one bare `|`
  joins the two halves, and a key with more than one bare `|` is refused.

Each tool returns plain JSON. See the daemon's tool catalogue,
`rust/daemon/src/mcp/tools.jsonl`, for the descriptions: those are what
Claude reads to decide when to call which tool.

The five recall-path tools return **compact entries** by default, because
result payloads are agent context on every retrieval; search and recent
entries keep their write `date`. `memory_fact_get` likewise drops
bookkeeping keys from its record. Pass `verbose=true` for full metadata.
Full-table dumps and topology views live in the **Cortex Console**
(`/api/*`) and the `pseudolife-mcp briefing` CLI.

**Toolset tiers.** Three visibility tiers, `minimal` (10 tools), `core`
(24) and `full` (38), each including the one below, are filtered per
principal at `tools/list`. The filter hides tools without blocking calls,
but a client that calls only tools it discovered (Claude clients do) needs
its principal (the named bearer-token identity, or the writer id for
single-token installs) to step its tier up with `memory_toolset` before
calling a hidden tool; a direct caller can call an unlisted tool. Defaults,
per-client mapping, and weak-model deployments:
[Configuration — toolset tiers](docs/guide/configuration.md#toolset-tiers).

## Architecture

One **memory daemon** owns the bank and serves MCP over streamable HTTP
at `/mcp`; every Claude Code session (and any LAN agent) attaches to it.
**Postgres 18 + pgvector** (in Docker) is the durable source of truth. The
in-memory store is a write-through cache hydrated at startup (the CMS
counters live in the bank too, in `cms_counters` since schema v57; there
are no MLP weights).

The daemon runs in Docker. Claude Code attaches through a thin stdio
**shim** (the installer default — per-session identity, needed for
concurrent sessions) **or** directly over **HTTP** (simpler for a single
session):

```text
Claude session A ─┐  stdio shim (installer default) or HTTP
Claude session B ─┼───────────────────► pseudolife-mcp daemon ─► Postgres (Docker)
LAN agent ────────┘  or stdio shim         (single writer)        pgvector
                     (per session)         (Docker)
```

This kills two v0.1 hazards by construction: a single writer means
concurrent sessions can't clobber each other, and entries are transactional
so a crash can't wipe the bank.

- **The single writer is enforced.** The daemon holds a Postgres
  advisory-lock *writer lease* on its bank. A second daemon, or a script or
  eval that opens the live bank through the service, refuses to start and
  names the process that holds it. Stop the daemon before any offline
  maintenance that opens the bank.
- **A failed load serves nothing.** If the bank fails to load at startup,
  the daemon serves nothing rather than a partly loaded bank, and `/health`
  reports `degraded` with the reason until a retry succeeds.

On top of the associative store sit the canonical layers — cortex, world
facts, lessons, temporal/HLC stamps
([the memory model](docs/guide/memory-model.md)) — joined to a typed
knowledge graph walkable via `memory_graph` and multi-hop `memory_recall`
([retrieval & the graph](docs/guide/retrieval.md)).

## Install — containerized (any OS)

What [the durable tier](#durable-tier--docker-recommended-for-a-long-lived-bank)
installer above does, by hand. Keep an installer checkout's original
`ops/.env` and compose files available. Release-mode installs and supported
stack-manager installs need no checkout for updates, backup or restore;
they retain the original compose context and environment. Copying or
flattening YAML loses that context. For a stack manager, use the
[supported external-stack path](docs/guide/install-and-move.md#running-under-portainer-or-another-stack-manager).

The whole stack — Postgres **and** the memory daemon — runs in Docker.
The daemon runs identically on Windows / macOS / Linux and needs no host
Python or torch installation.

- **The client.** The installer installs the
  [native client](docs/guide/install-and-move.md#native-client), which needs
  no host Python either. It is the only client the installer installs:
  where the native client cannot serve the machine the installer refuses,
  naming the fix, and `PSEUDOLIFE_SHIM_ENGINE=python` is refused because
  the Python client is retired. The client is independent of the daemon
  engine.
- **The daemon.** A new install runs the Rust daemon, a small image that
  downloads its pinned models once into their own volume.
  The Python daemon is retired: the installer never installs it, refuses
  `--engine python` (Windows: `-Engine python`), and refuses a host still
  on it, naming `pseudolife-mcp update`, which moves it to Rust
  ([Daemon engine](docs/guide/install-and-move.md)).
- **Requirements.** Docker (with the compose v2 and buildx plugins,
  which Docker Desktop bundles), with more than 4 GiB of memory (as Docker
  reports it, rounded) for the default sidecar extractor
  ([memory](docs/guide/install-and-move.md#daemon-engine)), plus Git and
  the `claude`, `codex` or `gemini` CLI of each selected client, which the
  preflight also checks.

What it takes on disk:

| Component | Size |
|---|---|
| Rust daemon image | about 0.3 GB (measured 2026-11-10) |
| The daemon's pinned models, downloaded once into their own volume | about 2.4 GB |
| Postgres + extractor sidecar, built once | ~0.6 GB + ~11.8 GB (measured 2026-08-20 with the v3 multi-task bake) |

Skip the sidecar entirely with the installer's `claude-only` mode.

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"   # Linux / macOS
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)   # Windows

# Then run the installer (above). It creates the bank and state volumes and
# starts Postgres, the Rust daemon and, with an extractor mode that needs it,
# the extractor sidecar.
```

Without the installer, start the prebuilt Rust daemon and Postgres images
with the self-contained stack file: its fresh-host steps in
[Running under Portainer or another stack manager](docs/guide/install-and-move.md#running-under-portainer-or-another-stack-manager) create the
volumes, the `.env` and the bearer token. `ops/docker-compose.yml` is the
base the installers and update layer the Rust daemon overlay on; it builds
no daemon on its own. Update with `pseudolife-mcp update`
(backup, pinned image, rollback tag; see [Updating](#updating)), not a bare
`pull` + `up -d`.

> **Upgrading from a pre-rename install** (volumes `ops_pseudolife_pgdata` /
> `ops_pseudolife_data`)? Don't rename those volumes — keep pointing at them by
> creating `ops/.env` with `PSEUDOLIFE_BANK_VOLUME=ops_pseudolife_pgdata` and
> `PSEUDOLIFE_STATE_VOLUME=ops_pseudolife_data` before installing (with the stack
> file, put them in its `.env`). See the compose header.

> **Windows:** cap Docker Desktop's WSL2 VM, which otherwise claims up to
> ~50% of host RAM — how much the stack actually needs, the
> `ops/wslconfig.example` template, and the daemon container's own memory
> cap: [Configuration — Windows / WSL2 memory](docs/guide/configuration.md#windows--wsl2-memory-docker-tier).

The daemon serves MCP at `http://127.0.0.1:8765/mcp` and restarts with
Docker — no logon task needed. The models are fetched once, into the Rust
daemon's model volume before its first start; every container start after
that is offline and fast. Wire Claude Code in via the stdio shim (installer
default) or directly over HTTP (both below). Where the data actually lives,
and how to back it up:
[Configuration — data layout](docs/guide/configuration.md#data-layout).

**Other machines, one bank:** sessions on a laptop, a server or a container
can use this daemon too, through a client-only install that runs just the
shim. Exposing the daemon (Tailscale Serve, a LAN publish or a reverse
proxy), per-machine tokens and board admission:
[Sharing one bank across machines](docs/guide/remote-bank.md).

To relocate the bank itself, install the destination first, then run
[`pseudolife-mcp move`](docs/guide/remote-bank.md#moving-a-bank) on its current
host; start with `--dry-run` instead of manually copying volumes.

## Updating

`pseudolife-mcp update` moves an install to a release. A checkout deploys
with `ops/update.*`, and an older install may have a one-time step first:

- [Update from a release](#update-from-a-release)
- [Release notices and scheduled updates](#release-notices-and-scheduled-updates)
- [Update from a checkout](#update-from-a-checkout)
- [Runtimes and the launcher](#runtimes-and-the-launcher)
- [Version mismatch notices](#version-mismatch-notices)
- [One-time steps for older installs](#one-time-steps-for-older-installs)

### Update from a release

**One command, no checkout:** the installed shim updates the whole install
from a release:

```bash
pseudolife-mcp update            # the newest GitHub release
pseudolife-mcp update --tag <version>    # that release; an older one also needs --allow-downgrade
pseudolife-mcp update --check    # exit 0 when a newer release exists, 3 when current
```

On a Docker-tier install it:

1. pulls the pinned GHCR daemon image and, once per release (each release
   names its own `pseudolife-pg:18-<version>`), its PostgreSQL image; if
   that image's OS release, C or ICU library or PostgreSQL major differs
   from the running server's, PostgreSQL keeps its container, with one line
   saying why, and the daemon update goes on;
2. backs the bank up (the checkout's backup script when the compose project
   still has one, else its own `pg_dump` + state-volume tar into
   `~/.pseudolife-mcp/backups`);
3. tags the running images for rollback;
4. recreates PostgreSQL on the release's image, when step 1 pulled one, and
   waits until it is healthy on the same cluster (a failure restores the
   previous container and stops), then recreates the daemon container,
   each with `--no-deps`, from the compose files they were created with (or
   the release's Compose bundle when the checkout is gone);
5. waits for `/health` at the new version;
6. installs the release as a new shim runtime beside the running one and
   restarts a registered extractor shim onto it;
7. refreshes the plugin cache and handles the Codex hook step: it approves
   your hooks again for the release if you said yes to Codex hook trust,
   and otherwise prints the step.

The backup stays visible and deliberate: nothing here automates it away.

**One half only.** `--clients-only` / `--daemon-only` take one half. The
shim itself runs from wherever it was registered, so use its full path when
`pseudolife-mcp` is not on `PATH`.

**A client-only machine** (the daemon on another host): `update` and
`--clients-only` move this machine's clients to the daemon's release. If
that endpoint is silent or reports no version, retry with
`pseudolife-mcp update --daemon-url https://memory.example.com` for the
running daemon.

**What it refuses.** Docker update, backup and restore require at least
**8 GiB free** on the filesystems their preflight checks; a low-space
refusal leaves the bank unchanged. Update also refuses a Compose
configuration that would change the running daemon's bearer settings:
restore the original env file, or use the explicit
[auth handover recipe](docs/guide/configuration.md#changing-daemon-bearer-settings)
when the change is intentional.

### Release notices and scheduled updates

**Release notices.** With `updates.check_releases` enabled (the default),
the Rust daemon checks GitHub for a stable release with the complete native
asset set and `RELEASE-READY.json`. An eligible update appears in the
session briefing as `release X is available — run pseudolife-mcp update`.
The native updater uses the same readiness requirement when it discovers
the latest release.

Releases are published on GitHub only: PyPI and the MCP Registry stay at
0.27.0, the last Python release, so the retired Python daemon and updater,
which discover releases through PyPI, announce no later release. See
[Updating](docs/guide/configuration.md#updating-pseudolife-mcp-update) for
client-only and explicit-tag selection.

**Clients that follow the daemon.** With `updates.unattended_clients: true`
in `config.yaml` (off by default) a Docker-tier shim on the daemon's host
installs the daemon's release as its own new runtime and refreshes the
plugin cache by itself whenever the daemon is newer than it; the daemon
recreate stays a deliberate command.

**A daily scheduled update.** On a headless host,
`pseudolife-mcp update --schedule 03:30` installs a daily task or timer
that applies a new release only while `updates.unattended_daemon: true` is
set and no session is active on the agent board, with the same backup and
rollback tag, and posts a board notice either way. On a client-only machine
the same command installs a daily job that moves its shim and plugin cache
to the daemon's release, and the client-only installer offers to set that
job up.

### Codex hook approvals across updates

Codex keeps its approvals of manual hook copies across updates (they run
through a launcher whose commands never change), and an update from a
checkout refreshes those copies itself. Where Codex runs the plugin's hooks,
Codex 0.164.0 and later tie a plugin hook's approval to the whole plugin
copy, so they ask for one approval in `/hooks` after any change to it. The
installer (from a release checkout) and a release update therefore pin Codex's PseudoLife
marketplace to the release they installed, so that copy changes only at a
release instead of with every merge, and they leave a branch or fork you
chose alone
([Codex specifics](docs/guide/providers.md#plugin-hooks-what-an-update-refreshes)).
If you said yes to Codex hook trust (the installer's prompt or
`--codex-hook-trust yes`, or `pseudolife-mcp update --codex-hook-trust
yes`), a release update approves the handlers you had approved again for
the release it installed, after checking Codex's copy against its own
clone of that release; a yes trusts each later release's hook scripts, and
`--codex-hook-trust no` turns it off. Otherwise, after a move every update
path, `pseudolife-mcp doctor` and the Codex session itself say when an
approval is due, as they do for a changed `hooks.json`. See
[Updating](docs/guide/configuration.md#updating-pseudolife-mcp-update).

### Update from a checkout

**Docker tier from a checkout:** after a `git pull` on a branch (or a local
code change; a release-tag checkout updates with `pseudolife-mcp update`
above), redeploy the **daemon only** — safely, without touching Postgres or
the extractor:

```powershell
.\ops\update.ps1        # Windows
```
```bash
./ops/update.sh         # Linux / macOS
```

Both are thin wrappers over the installed native client's
`pseudolife-mcp update --checkout <this checkout>`, so there is one
implementation; without a native client that runs checkout deploys they
refuse, naming the installer, and change nothing. The deploy:

1. backs up the bank (`pg_dump` + a state-volume tar);
2. tags a rollback image (when a previous one exists — it says so loudly
   when there isn't);
3. rebuilds + recreates **only** the daemon;
4. waits for `/health`.

It never runs `down -v`. Build cache is pruned automatically after every
healthy deploy; see
[Docker disk retention](docs/runbooks/docker-disk-retention.md) for the
weekly Scheduled Task and the manual `.vhdx` compact.

> [!CAUTION]
> Never run `docker system prune --volumes`, which deletes volumes.

**A committed tree.** The image records the commit it was built from, and
`/health` reports it as `build` (`git_sha`, `dirty`, `built_at`, and
`source`: `checkout` or `release`). So the script refuses a tree with
uncommitted or untracked files, and lists them. It also refuses a tree git
cannot describe (no git, not a clone, or git's `safe.directory` refusal,
which it quotes). Commit or clean up first, or pass `-AllowDirty` /
`--allow-dirty` to deploy the tree as it is: stamped `dirty: true`, or
`unknown` when git cannot describe it. Each deploy builds a new image, so
the daemon container is recreated even when the commit has not changed.

**Everything at once:** the daemon is one of three installs. The **shim**
your clients launch and the **Claude Code plugin** are separate and do not
move with it. `-All` / `--all` moves them in the same run, after the daemon
is healthy:

```powershell
.\ops\update.ps1 -All   # Windows
```
```bash
./ops/update.sh --all   # Linux / macOS
```

No session has to be closed for the shim step
([runtimes and the launcher](#runtimes-and-the-launcher)). The step:

1. installs the checkout as a new runtime beside the old one;
2. moves any registration that still names a runtime, pipx or virtualenv
   path to the launcher in place (Claude Code, Codex, Claude Desktop and
   Gemini CLI; each file is backed up first as `<file>.bak-<stamp>`);
3. removes older runtimes once no process runs from them and no
   registration names them;
4. refreshes the plugin cache when its bytes differ from the marketplace
   clone (`claude plugin update` installs the new copy beside the one
   running sessions use; nothing is uninstalled);
5. reports whether Codex's hook copy matches the checkout (changed handlers
   need your approval in Codex's `/hooks`);
6. ends with a ladder of what moved and which clients need a restart; a
   client-side step that fails is reported, never a failed deploy.

Sessions already running keep the runtime they started with; the next
session start uses the new one. Custom registrations are preserved and
named.

`pseudolife-mcp update --clients-only` moves the clients alone to the
newest release (an unreleased plugin or shim change takes `-All` /
`--all`).

A daemon-side credential change with an old shim leaves the two out of
step: the Claude Desktop registrar refuses a shim that cannot read the
selected token file (exit 4), and names the upgrade.

### Runtimes and the launcher

Each shim version installs into its own **runtime**, and every client
registers one **launcher** path that starts the newest complete runtime:

| | Windows | Elsewhere |
|---|---|---|
| Runtime | `%LOCALAPPDATA%\pseudolife-mcp\runtimes\NNNNNN` | `~/.local/share/pseudolife-mcp/runtimes/NNNNNN` |
| Launcher | `%LOCALAPPDATA%\pseudolife-mcp\bin\pseudolife-mcp.exe` | `~/.local/share/pseudolife-mcp/bin/pseudolife-mcp` |

The installer also makes `pseudolife-mcp` typed in a terminal reach the
launcher:

- **Linux and macOS:** `~/.local/bin/pseudolife-mcp` becomes a link to it.
  The old Python client's entry there is moved aside as
  `pseudolife-mcp.python-<stamp>` (never deleted), and anything else there
  is left alone and named (the update step links only a free name). When
  `~/.local/bin` is not on `PATH`, the installer says to add it in your
  shell profile.
- **Windows:** the installer puts the launcher directory first on your user
  `PATH`, ahead of pipx's and pip's copies. Open a new terminal for the
  name to reach the launcher, because a terminal that was already open
  keeps its old `PATH`.

`pseudolife-mcp doctor` reports what the name resolves to
(`path_resolution`) and warns when that is not the launcher; the launcher's
full path always works.

The native client has no command to list or prune runtimes by hand: the
update's shim step removes unused ones.

### Version mismatch notices

The three installs tell on each other:

- `/health` reports the daemon's `version` and a digest of the hook scripts
  it shipped with.
- The session briefing opens with a one-line notice when the plugin's
  version differs from the daemon's (naming
  `/plugin marketplace update pseudolife-mcp` then
  `/plugin update pseudolife-memory@pseudolife-mcp`, or the daemon
  redeploy, whichever side is behind), or when the version matches but the
  hooks do not (naming the `--all` command above).
- The shim reports the mismatch on stderr and ahead of its instructions.
- `pseudolife-mcp doctor` reports `version_mismatch`.

### One-time steps for older installs

Each step applies only to an install that predates the change it names.

**Upgrading from before the agent board (no bearer token yet):** this
migration step applies to installer-managed Docker installations.

1. Rerun `ops/install.ps1` (Windows) or `ops/install.sh` (Linux / macOS)
   with the same client selection. Sessions can stay open: the shim
   installs as a new runtime beside the running one.
2. Refresh clients with the **Everything at once** recipe under
   [Update from a checkout](#update-from-a-checkout), and restart them.

The installer creates a bearer token for the default shim install and
migrates the environment of the installer-managed `pseudolife-memory` stdio
registration for Claude Code in place. Custom registrations are preserved;
follow the installer's printed credential warnings for Gemini or custom
registrations. `-All` / `--all` does not create the token or migrate the
registration environment.

**A plugin marketplace added as `Pseudogiant-xr/Pseudolife-MCP`**
(installers up to 0.16.1) is refreshed over SSH, which fails on a machine
with no GitHub SSH key. `pseudolife-mcp update` and the installers move it
to the HTTPS URL themselves, with backups. If that step reports a failure,
the manual fallback is:

1. In `settings.json` (`$CLAUDE_CONFIG_DIR`, else `~/.claude`), set the
   `pseudolife-mcp` entry's `source` under `extraKnownMarketplaces` to
   `{"source": "git", "url": "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git"}`.
2. Then run
   `claude plugin marketplace add https://github.com/Pseudogiant-xr/Pseudolife-MCP.git`
   (never `marketplace remove` it: that uninstalls the plugin).

**The first update from 0.15.0 or earlier** has no `pseudolife-mcp update`
command (that shim answers "unknown mode", and that daemon never announces
a release). Today's installer refuses a Docker host whose daemon is still the
Python one, and no way for such a host is tested yet
([#2667](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/2667)). On a
machine that only uses a bank:

1. From a checkout, `git pull`.
2. Rerun the installer as you installed it, which installs the native
   client (`ops/update.sh` / `ops/update.ps1` refuse until it is there).

A pipx or pip install of the Python client moves to the native client the
same way, by rerunning the installer. A lite install does not take this
path: the lite tier is retired, so move its bank with
[Move a lite bank to Docker](docs/guide/configuration.md#move-a-lite-bank-to-docker)
instead. Once the native client is installed, `pseudolife-mcp update`
exists.

**A Docker host still on the retired Python daemon** moves to the Rust
daemon on its next attended update, after the update has checked the
configuration, downloaded the models and backed the bank up. If anything
refuses before the backup, the update stops, says why, and leaves the
Python daemon running as it was.

- The scheduled `--unattended` update holds on such a host until one
  attended `pseudolife-mcp update` makes the move.
- An updater older than 0.26.0 does not move a host that chose the Python
  daemon: it stops at the pull of a Python image 0.26.0 does not publish,
  with nothing changed. Run
  `pseudolife-mcp update --clients-only && pseudolife-mcp update` there;
  the first command installs a 0.26.0 or later updater.
- A machine that keeps the Python client (and so its frozen updater) runs
  `pseudolife-mcp update --engine rust` instead
  ([Daemon engine](docs/guide/install-and-move.md)).

**A lite bank:** do not upgrade a lite install in place. The lite tier is
retired, so move its bank to the Docker tier with
[Move a lite bank to Docker](docs/guide/configuration.md#move-a-lite-bank-to-docker).

**Upgrading past 2026-09-28: board mail starts waking idle sessions.** Once
the plugin cache and the shim move (`-All`, then a client restart), a
Claude Code session and a Codex task with a `codex` CLI are woken when mail
arrives that clears the need they parked on; before this both wake paths
were opt-in. Nothing rings for chatter, and rings are capped. To keep the
old behaviour:

- set `PSEUDOLIFE_AGENT_WAKE_HOOK=0` in the `env` block of
  `~/.claude/settings.json`;
- set `PSEUDOLIFE_CODEX_DOORBELL = "0"` in the Codex server's `env` table.

`PSEUDOLIFE_AGENT_COORDINATION=0` in either place turns off the board for
that client. `pseudolife-mcp doctor` shows each client's wake path under
`wake`.

> [!IMPORTANT]
> **Two upgrades are not automatic**, because neither can be done safely
> in place. Both have a step-by-step runbook — backup, dry run, apply,
> verify, roll back — and a fresh install needs neither:
>
> - **A bank older than 0.11.0 (schema v25)**: every embedding column moved
>   from `vector(384)` to `vector(1024)`, so the daemon refuses to start
>   rather than half-migrate. Re-embed it offline with the v0.23.1 release —
>   [the v25 migration runbook](docs/runbooks/embedding-v25-migration.md).
> - **A Docker-tier bank created before 2026-08-14 (PostgreSQL 16 → 18)**:
>   a Postgres major bump cannot reuse the old data volume. Run
>   `pwsh ops/migrate-pg18.ps1` —
>   [the PostgreSQL 18 migration runbook](docs/runbooks/postgres-18-migration.md).

## Wire into your coding agent

**Plugin (hooks + commands).** The installer adds it whenever Claude Code
is a selected client (`--claude-plugin skip` / `-ClaudePlugin skip` opts
out; an installed plugin is left alone). It wires the session hooks
(briefing + episode identity), the memory-loop instructions, and the
`/dream` + `/memory-status` commands. By hand, the same two commands inside
Claude Code do it:

```text
/plugin marketplace add https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
/plugin install pseudolife-memory@pseudolife-mcp
```

What the plugin changes:

- **It replaces the settings.json hook**, and the daemon serves a compact
  memory core and a live briefing as session context. By default
  (`memory_policy.variant: compact`) the full CLAUDE.md block below is not
  served; append it if you want the complete guidance.
- **It deliberately does not bundle the MCP server.** Claude Code loads a
  plugin server alongside any user-registered one with no deduplication,
  which doubled every session's tool namespace next to the installer's
  registration. So the transport is registered exactly once, by
  `ops/install.*` (stdio shim by default — per-session episode identity) or
  the one-liner below.
- **Legacy hooks.** Hooks an earlier install wrote to
  `~/.claude/settings.json` would duplicate the plugin's; the installer
  offers to remove them once the plugin runs
  (`--claude-legacy-hooks remove` / `-ClaudeLegacyHooks remove`
  unattended).

Details, non-default ports/tokens, and migration:
[plugin/README.md](plugin/README.md).

**Manual transport registration.** The installer's default (shim mode)
registers a thin stdio shim — one shim process per session, so every
session carries its own tier-1 identity. The same wiring by hand, where
`pseudolife-mcp` is the native client the installer set up (it needs no
host Python, and there is no package to pip install) and `<token-file>` is
an owner-only file holding only the daemon's bearer token (the installer
writes `~/.pseudolife-mcp/claude-code.token`; a manual stack has its
`client.token`):

```bash
claude mcp add --scope user pseudolife-memory \
  -e PSEUDOLIFE_WRITER_ID=claude-code -e PSEUDOLIFE_MCP_NO_SPAWN=1 \
  -e PSEUDOLIFE_MCP_TOKEN_FILE=<token-file> \
  -e PSEUDOLIFE_MCP_DAEMON_URL=http://127.0.0.1:8765 -- pseudolife-mcp
```

`PSEUDOLIFE_MCP_NO_SPAWN=1` belongs on Docker-tier registrations: the
native shim starts a daemon only when `PSEUDOLIFE_MCP_SERVE_COMMAND` names
one, and this setting rules that out too, so the shim waits for the
container. The shim reads the token file on each call, so the token never
appears in the registration. With the plugin, also set
`PSEUDOLIFE_MCP_TOKEN_FILE` and `PSEUDOLIFE_MCP_DAEMON_URL` in the `env`
block of `~/.claude/settings.json`, because its hooks read Claude Code's
own environment, not the registration.

Direct HTTP works too — the daemon serves MCP over HTTP natively (no shim,
no host command, nothing OS-specific; concurrent sessions then share one
episode identity, so it fits single-session setups best). This bare form
works only against a daemon with no bearer token, which an install never
sets up:

```bash
claude mcp add --transport http --scope user pseudolife-memory http://127.0.0.1:8765/mcp
```

(`--scope user` registers it for every project; drop it to register for the
current project only.) Or write the equivalent JSON yourself — into
`~/.claude.json` under the top-level `mcpServers` key for user scope, or into
a `.mcp.json` at a project root for project scope:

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

For a token-protected daemon, add a `headers` key to that Claude JSON entry:
`"headers": { "Authorization": "Bearer <your-token>" }`. That stores the
token itself in the file, which the stdio shim's token file avoids.

**Claude Desktop** (the app, including its Cowork and Code sessions) — the
installer writes the entry for you. For a bank on another computer, use [one
run for each app](docs/guide/remote-bank.md#with-the-installer-client-only-path).
For a bank on this computer, name your other apps too, because the list replaces
the saved one. For example, with Claude Code:

```bash
ops/install.sh --client claude,claude-desktop      # Windows: ops\install.ps1 -Client "claude,claude-desktop"
```

Desktop has no `mcp add`; its servers live in `claude_desktop_config.json`
(macOS `~/Library/Application Support/Claude/`, Linux `~/.config/Claude/`,
Windows `%APPDATA%\Claude\` — except the Store/MSIX build, whose real file
is under `%LOCALAPPDATA%\Packages\Claude_*\LocalCache\Roaming\Claude\`; the
installer prefers that path when it exists). The equivalent entry by hand:

```json
{
  "mcpServers": {
    "pseudolife-desktop": {
      "command": "/absolute/path/to/pseudolife-mcp",
      "env": {
        "PSEUDOLIFE_WRITER_ID": "claude-desktop",
        "PSEUDOLIFE_MCP_NO_SPAWN": "1",
        "PSEUDOLIFE_MCP_DAEMON_URL": "http://127.0.0.1:8765"
      }
    }
  }
}
```

The entry is named `pseudolife-desktop` on purpose. Desktop's Code tab runs
Claude Code, which starts its own per-session `pseudolife-memory` server; when
an app-level entry has the same name, Desktop sends the session's
`mcp__pseudolife-memory__*` calls to the app-level entry and the session's own
server gets none. Re-running the installer renames an entry it wrote under the
old name (its `env` sets `PSEUDOLIFE_WRITER_ID` to `claude-desktop`), keeping
any `env` keys you added and backing the config up first. It leaves any other
`pseudolife-memory` entry alone and warns about it. Chat and Cowork then list
the tools as `mcp__pseudolife-desktop__*`.

Two things differ from the CLI clients, because Desktop launches MCP
servers with a **sanitized environment**: PATH plus a few system variables,
none of your shell's exports.

- `command` must be the shim's absolute path (`which pseudolife-mcp` /
  `Get-Command pseudolife-mcp`).
- A token-protected daemon needs
  `"PSEUDOLIFE_MCP_TOKEN_FILE": "/absolute/path/to/a/private/file"` in that
  `env` block: a bearer exported in your OS environment never reaches the
  shim.

The symptom of a missing token file entry is every session failing with
*"Couldn't start for Cowork and Code sessions. Error: unhandled errors in a
TaskGroup (1 sub-exception)"* — a 401 under the SDK's wrapper, which the
shim now names plainly on stderr at startup.

What the installer does about that token file:

- When the daemon is token-gated the installer writes that file
  (owner-only) from `PSEUDOLIFE_MCP_TOKEN` in its environment or
  `ops/.env`, or migrates a literal token already in the entry into it.
  With no token to write it says so and exits 3.
- The shim must also be able to *read* that file. Releases through 0.15.0
  only read the literal `PSEUDOLIFE_MCP_TOKEN`, so the registrar probes
  `<command> --help` for the file form first and refuses an older shim
  (exit 4, nothing written) rather than register an entry that would fail
  with the same TaskGroup error. Upgrade the shim (re-run the installer: it
  installs a new runtime beside the running one, so no session has to
  close) and re-run.

After any edit, fully quit Desktop from the tray or menu-bar icon and
relaunch — closing the window does not reload the config.

**Codex** — the installer's default (shim mode) wires the same stdio shim, so a
Codex session gets its own tier-1 identity instead of inheriting a
concurrent Claude session's episode. By hand, with the native client the
installer set up and an owner-only token file for Codex (the installer
writes one; with per-principal tokens, another client's file would make
Codex act as that client):

```bash
codex mcp add pseudolife-memory \
  --env PSEUDOLIFE_WRITER_ID=codex --env PSEUDOLIFE_MCP_NO_SPAWN=1 \
  --env PSEUDOLIFE_MCP_TOKEN_FILE=<token-file> \
  --env PSEUDOLIFE_MCP_DAEMON_URL=http://127.0.0.1:8765 -- pseudolife-mcp
```

(Same Docker-tier note as the Claude wiring above: keep
`PSEUDOLIFE_MCP_NO_SPAWN=1` when the daemon runs in Docker.)

Over HTTP (no client install needed), Codex sends the bearer from an
environment variable:

```bash
codex mcp add pseudolife-memory --url http://127.0.0.1:8765/mcp \
  --bearer-token-env-var PSEUDOLIFE_MCP_TOKEN
```

Without `--bearer-token-env-var` the registration works only against a
daemon with no bearer token.

Or add the equivalent user-level entry to `~/.codex/config.toml`:

```toml
[mcp_servers.pseudolife-memory]
url = "http://127.0.0.1:8765/mcp"
bearer_token_env_var = "PSEUDOLIFE_MCP_TOKEN"
```

For either Codex HTTP form, export `PSEUDOLIFE_MCP_TOKEN` in the
environment that launches Codex. The token stays out of `config.toml`, and
Codex reads it when connecting. This is unnecessary for the default stdio shim.

**Gemini CLI** — same shape (`-s user` matters: Gemini defaults to project
scope; the `-e` env gives Gemini sessions their own write attribution, and
the same Docker-tier `PSEUDOLIFE_MCP_NO_SPAWN=1` note as above applies). By
hand, with the native client the installer set up:

```bash
gemini mcp add -s user -e PSEUDOLIFE_WRITER_ID=gemini -e PSEUDOLIFE_MCP_NO_SPAWN=1 \
  -e PSEUDOLIFE_MCP_TOKEN_FILE=<token-file> \
  -e PSEUDOLIFE_MCP_DAEMON_URL=http://127.0.0.1:8765 pseudolife-memory pseudolife-mcp
```

Or HTTP, no client install needed, only against a daemon with no bearer
token:

```bash
gemini mcp add -s user -t http pseudolife-memory http://127.0.0.1:8765/mcp
```

Note: since 2026-06-18 Google no longer serves individual-tier accounts
(free, AI Pro, AI Ultra) through Gemini CLI — OAuth sign-in fails and
points at Antigravity. The wiring above stays correct, but individual
accounts need API-key auth (`GEMINI_API_KEY`) to actually run sessions —
or use Google Antigravity itself, which connects to the same bank via
`~/.gemini/config/mcp_config.json`; both are covered in
[the providers guide](docs/guide/providers.md#gemini-cli).

**Any other MCP-capable agent** (Cursor, Windsurf, Zed, Copilot CLI, …) —
add the generic `mcpServers` entry to that tool's MCP config. With `generic` in
its `--client` list, the installer prints a stdio and an HTTP shape. For a bank
on this computer, name your other apps in that list too, because it replaces the
saved one. Neither shape has the token-file line below, which a token-gated
daemon needs:

```json
{
  "mcpServers": {
    "pseudolife-memory": {
      "command": "pseudolife-mcp",
      "env": {
        "PSEUDOLIFE_WRITER_ID": "mcp-client",
        "PSEUDOLIFE_MCP_NO_SPAWN": "1",
        "PSEUDOLIFE_MCP_TOKEN_FILE": "/absolute/path/to/a/private/file"
      }
    }
  }
}
```

What each agent gets — and what its platform can't support (hooks,
per-turn discipline): [the provider matrix](docs/guide/providers.md).

**Verify:** run `claude mcp list`, `codex mcp list`, or `gemini mcp list`
(the server should report connected), then ask the agent to *"store a memory
that this install works"* and check it
appears in the Console's Stream view at <http://127.0.0.1:8765/ui/>.

Preferring stdio (this is what the installer wires by default, for
per-session identity)? A thin **shim** proxies stdio to the
daemon:
[stdio shim](docs/guide/configuration.md#stdio-shim-per-session-identity)
· [sharing one bank across machines](docs/guide/remote-bank.md)
· [backups & restore rehearsal](docs/guide/configuration.md#backups)
· [agent mailbox recovery](docs/guide/coordination-recovery.md).

## Recommended agent setup (CLAUDE.md / AGENTS.md)

The server's value depends on the agent using it. Guidance reaches the
agent in layers:

- **Protocol instructions.** The MCP server advertises the core loop
  through protocol-level `instructions`; the shim adds the messageboard
  check-in when its coordination adapter is up.
- **The memory SessionStart hook.** The plugin's memory SessionStart hook
  (also used by verified Codex hooks) delivers a short operating guide and
  a bounded briefing; without the plugin, the installer's Claude Code
  `settings.json` hook (`pseudolife-mcp briefing --hook-json`) delivers the
  same two.
- **A separate coordination hook** asks the agent to set its project, task
  and status, discover peers, and read pending messages, but only where the
  board is on for that credential (it is on by default behind bearer
  authentication, so an open install or a disabled board adds no check-in).
- **The standing block.** Detailed memory guidance remains in the bundled
  standing block.

Hooks add per-prompt reminders and session bookkeeping. Neither the hooks
nor the standing block guarantee that the model performs every requested
memory operation.

By default (`memory_policy.variant: compact`) hooks serve at most that
short guide, and the detailed block reaches an agent only as a standing copy
(the `full_separate_hook` variant serves it in a separate hook; see
[Startup memory policy](docs/guide/configuration.md#startup-memory-policy-memory_policy)).
For the complete guidance, for subagent visibility (subagents read
`CLAUDE.md` but not hook output), or in place of hooks, append it to
Claude's global `~/.claude/CLAUDE.md`, Codex's global `~/.codex/AGENTS.md`,
Gemini's global `~/.gemini/GEMINI.md`, or a per-project `CLAUDE.md` /
`AGENTS.md`:

```bash
cat examples/CLAUDE.memory.md >> ~/.claude/CLAUDE.md
cat examples/CLAUDE.memory.md >> ~/.codex/AGENTS.md
cat examples/CLAUDE.memory.md >> ~/.gemini/GEMINI.md
```

```powershell
Add-Content "$env:USERPROFILE\.claude\CLAUDE.md" (Get-Content examples\CLAUDE.memory.md -Raw)
Add-Content "$env:USERPROFILE\.codex\AGENTS.md" (Get-Content examples\CLAUDE.memory.md -Raw)
```

For hook-less providers this standing block supplies the full memory
policy, but it cannot provide a live briefing or run session cleanup.

`AGENTS.md` is the cross-vendor standard for standing agent instructions
(Linux Foundation-governed; read by Codex, Copilot, Cursor, Gemini CLI,
Zed, and 30+ others), so a per-project `AGENTS.md` carrying the block
reaches almost every agent at once. Claude Code is the holdout — it reads
`CLAUDE.md` — but a `CLAUDE.md` whose first line is `@AGENTS.md` imports
the shared file, so one copy serves every tool.

The block ([`examples/CLAUDE.memory.md`](examples/CLAUDE.memory.md)) teaches
the loop: **RECALL at the start** (`memory_search` / `memory_lesson_search` /
`memory_fact_get` / `memory_world_search`), **CAPTURE as you go**
(`memory_store` with an honest `origin`, `memory_fact_set` for canonical
facts, `memory_world_set` for cited external facts, `source="status"` for
verbose logs so they stay out of the dream), **REFLECT at the end**
(`memory_outcome`, with `used_ids` naming the hits you actually used — the
dream distils these signals into the lessons surfaced at your next session
start).

For an existing Codex installation, rerun the installer with
`--codex-hook-trust yes` (`-CodexHookTrust yes`): a rerun of a Docker
install does not ask, so it approves only with that flag. For a bank on this
computer, add `--client` only to add Codex, naming every app you use. For a bank
on another computer, name `codex` alone, [with its own token
file](docs/guide/remote-bank.md#with-the-installer-client-only-path). Or approve
the handlers yourself in Codex's `/hooks`.

The installer's step detects the hook source, backs up changed
configuration, persists scoped trust through Codex, and verifies startup
briefing, prompt reminder, and session cleanup, plus the agent-board
check-in where the board is on. A first install runs this step for you. See
[Codex setup options and fallback](docs/guide/providers.md#codex-specifics).

For Claude Code, use the [plugin](plugin/README.md), or the legacy
`ops/install-hook.ps1 -Client claude` / `ops/install-hook.sh --client claude`
for briefing and reminder hooks. The legacy `--client codex` path remains
available but only writes hook definitions; it does not complete trust and
verification. Session episodes also work without hooks through the daemon:
[Episodes & sessions](docs/guide/episodes.md).

**Current Codex runtimes enable hooks by default, including Windows.**
Availability depends on the application/runtime and policy, not the model.
If `[features] hooks = false` is intentional, keep it and use the standing
`AGENTS.md` block. Codex runs the plugin's Windows hooks as native
PowerShell 7 commands; Claude Code runs their Bash commands through Git
Bash, so it needs Git for Windows installed (see
[plugin/README.md](plugin/README.md#windows)).
See the [official hook protocol](https://learn.chatgpt.com/docs/hooks).

**Codex hook trust:** setup approval is limited to PseudoLife's current
hook definitions:

- the memory and coordination SessionStart and UserPromptSubmit handlers
  and SessionEnd;
- with the plugin, its `Stop` entry (Claude Code's wake hook, on by
  default; in Codex it runs only the park gate);
- with the plugin, its `SubagentStart` and two `SubagentStop` handlers
  (Claude Code's subagent board hooks, a no-op in Codex, plus the park
  gate);
- with the plugin, its `PreToolUse` guard;
- with the plugin, its `StopFailure` handler (Claude Code's wake hook after a
  failed turn, a no-op in Codex), if Codex lists it.

It does not approve other plugins or bypass future trust checks.

What else the approval covers, and when Codex asks again:

- The same consent sets `approval_mode = "approve"` for the
  `memory_message` tool on the `pseudolife-memory` server, unless you set
  another value yourself, so a Codex thread can then read and send board
  mail without asking.
- For manual copies, Codex approves the definitions, not the scripts they
  run, so the approval also covers the scripts later PseudoLife updates
  install (the update installs them itself, verified by content).
- With the plugin on Codex 0.164 and later, Codex binds an approval to a
  hash of the whole installed plugin copy, so every plugin update makes it
  stale until approved again. A release update does that for you only if
  you said yes to Codex hook trust, and then only for handlers you had
  approved, still enabled and with an unchanged definition.
- Changed definitions need approval again, and so does a handler a plugin
  update adds. Codex skips an unapproved one silently in the desktop app,
  which `pseudolife-mcp update` (from a checkout, `ops/update.ps1 -All` /
  `ops/update.sh --all`) reports as `needs-approval`, with the steps:
  approve in `/hooks`, then start a new session.

If automatic setup cannot use the installed runtime's trust interface, it
reports the problem and asks you to open `/hooks` to review and trust the
definitions. Approved standing instructions remain available as fallback.
Installed files alone do not establish that hooks are working.

## Usage patterns

**At session start** — loads what you've worked on before, persistent
across compactions:

```text
memory_search("project context for X")
```

**During work** — store real decisions; skip fleeting chatter (the shipped
store gate is permissive, so deliberate, durable claims only):

```text
memory_store("Decided to use stdio transport for the MCP because no port conflicts", source="pseudolife")
```

**When corrected** — marks the old fact superseded *and* stores the
correction; both surface in future retrieval, the new one ranked higher.
Select the entry by the `id` carried on the search or recent hit:

```text
memory_supersede(
  entry_id=417,
  new_text="Provider interface uses async calls — sync version was the v0.7 prototype only"
)
```

`old_text=` still selects by the full stored text when that text is exactly
unique among live entries; it is the legacy selector. Ambiguous or missing
targets change nothing.

**Hygiene** — `memory_forget` takes a scope:

- **`memory` and `fact` scopes hard-delete.**
  - At least one filter is required for scope `memory`, preventing
    accidental wholesale deletion.
  - Several filters narrow the match, so `text="probe", source="status"` is
    the probe entry in that source, not the whole source.
  - A match over `memory.delete_confirm_threshold` entries — default 20,
    `0` disables — is refused with `would_delete` until the call repeats
    with `confirm_bulk=true`.
  - Forgetting an entry also retires the dream edges and lessons it was
    the last surviving source of, and each current or contested fact whose
    every supplying note is forgotten or no longer current and nobody wrote
    or confirmed by hand
    (`memory_fact_set`, `memory_set_add`, `memory_fact_resolve`, the
    Console), keeping them as history and naming the facts under
    `facts_retired` (the first 20) with `facts_retired_count`; it queues
    affected session digests for regeneration.
  - A fact whose sources are not fully known (recorded before 0.30.0, or
    written or merged with a claim of unknown source, such as a dream
    claim or promotion made with `memory.traces.enabled` off) is never
    retired by a forget: the answer lists those it can tie to the
    note under `facts_kept_unattributed` (the first 20, with
    `facts_kept_unattributed_count` and a hint), and the list can include
    facts the note never supplied.
  - When cleaning up a poisoned note, treat `facts_kept_unattributed` as
    leads and check each slot you know the note fed with
    `memory_fact_get`, because a value or member written or confirmed by
    hand stays current unlisted; remove what remains with
    `memory_set_remove` for a list member, `memory_fact_set` for a value
    (check that the answer's `action` is `superseded`, not `confirmed`), or
    `memory_forget(scope="fact", entity, attribute)` for the slot.
- **`lesson` and `world` scopes retire the slot** with an audit row and are
  reversible with
  `memory_graph_review(action="restore_slot", store=..., src="entity|attribute")`.
- For "keep the history but mark it wrong" use `memory_supersede` instead.

```text
memory_forget(scope="memory", source="test-noise")              # refused past 20 matches
memory_forget(scope="memory", source="test-noise", confirm_bulk=True)
memory_forget(scope="fact", entity="test-entity")
```

**Discovering what's in the bank:** open the Cortex Console — sources, tags,
episodes, and full-table views all live there. Going deeper:
[reranking, BM25, abstention, and trace debugging](docs/guide/retrieval.md)
· [episodes + tags](docs/guide/episodes.md#episodes--tags)
· [canonical facts, contenders, world facts, lessons](docs/guide/memory-model.md)
· [the consolidation workflow](docs/guide/dreaming.md#consolidation-workflow-agent-driven-dedup).

## Dreaming — consolidating memories into facts

A **dream** distils the recent associative stream into canonical cortex
facts while you're not looking: pull unconsolidated memories → extract
`(entity, attribute, value)` → acknowledge those exact entries durably.
New entries remain pending regardless of their timestamps; failed acknowledgement
can replay claim application. Manual commits use the token returned by `pull`.
Extraction is pluggable:

| Tier | How it runs | Needs | Quality |
|------|-------------|-------|---------|
| **0 — none** | no extractor configured — the dream still runs, prunes, and acknowledges input batches, but writes no canonical facts | nothing | none (`memory_fact_set` is your only cortex writer) |
| **1 — agent-driven** | the **agent itself** is the gateway: the `/dream` judgment session (its manual-extraction branch fires only when no endpoint is configured) | the agent you already run | highest |
| **2 — shipped default** | daemon auto-sweep → the bundled CPU sidecar, or any OpenAI-compatible endpoint | nothing (sidecar) | high; free if local |

The stack ships tier 2 preconfigured (the bespoke Gemma 4 E4B extractor
fine-tune in a llama.cpp sidecar, internal-only). The sweep cadence,
pointing dreams at a bigger local model or at a Claude model with automatic
sidecar fallback, the full-corpus **deep dream** graph pass, and the
privacy/cost trade-offs: [Dreaming](docs/guide/dreaming.md).

## Benchmarks

The LongMemEval, BEAM and retrieval results below are historical measurements of the Python engine.

The headline is the **whole benchmark, not a slice**: all six
[LongMemEval](https://arxiv.org/abs/2410.10813) question types, 500
questions, oracle variant, run end to end through the memory (qwen-27b
extraction under the v25 embedding backbone, BM25-on turn retrieval).
Single pass, graded by the local Qwen3.6-27B bench judge (2026-08-03):

| arm | accuracy | context tokens/question |
|-----|----------|------------------------|
| naive RAG (top-6 turns) | 0.688 | ~1210 |
| cortex facts only | 0.416 | **~158** |
| hybrid (facts + top-3 turns) | 0.664 | ~842 |
| **commit-gated cascade** | **0.690** | ~883 |

The **cascade** is a serving policy, not a fourth pipeline: answer from
the consolidated facts when that channel *commits*, fall back to raw-turn
RAG when it abstains. Overall this is **a wash on accuracy at ~73% of the
context** — 0.690 vs 0.688 is one question in 500 on a single pass, and
nobody should read it as a win. The fact spine alone answers at ~13% of
RAG's token budget, at a large accuracy cost outside the types it is built
for. The structure is per type:

| question type | n | naive RAG | commit-gated cascade |
|---|---:|---:|---:|
| knowledge-update (facts change) | 78 | 0.859 | ~~0.936~~ (retired — [why](docs/guide/benchmarks.md#the-knowledge-update-slice-78-of-the-500)) |
| single-session-user | 70 | 0.929 | 0.943 |
| single-session-assistant | 56 | 0.911 | 0.929 |
| single-session-preference | 30 | 0.800 | 0.700 |
| temporal-reasoning | 133 | 0.526 | 0.526 |
| multi-session | 133 | 0.504 | 0.474 |

The consolidated spine helps where a fact changes and where the answer
sits inside one session; it loses where the answer must be aggregated
across sessions or ordered in time, because per-fact consolidation is
exactly what discards that structure. BEAM-100K reproduces the same shape
independently. Its abstention questions are where the spine looks best —
the fact-spine arm scores 0.950 against naive RAG's 0.775, identical under
the local judge and under an independent Opus-class judge — but the
2026-09-02 five-arm run bounds that reading: a no-memory arm scores 1.000
there, so the edge is calibration (a small fact context refuses where raw
turns confabulate), not evidence that the memory recalled anything. Setup, caveats,
both bench stacks side by side, and the evidence that extraction quality is
the dominant factor: [Benchmarks](docs/guide/benchmarks.md); full
methodology: [`evals/README.md`](evals/README.md).

Retrieval itself was re-measured on the same corpus before the v25 backbone
swap (150 questions, 74,183 haystack turns, 299 gold turns; pure recall — no
reader, no judge): `Qwen/Qwen3-Embedding-0.6B` reaches **R@10 0.809** against
`bge-base-en-v1.5`'s 0.742 and the previously-shipped `all-MiniLM-L6-v2`'s
0.572, and beats bge-base head-to-head **+32/−12 at k=10 (p=0.004)**.
Artifacts: [`embedder-recall-shootout-20260727.json`](evals/results/embedder-recall-shootout-20260727.json),
[`embedder-recall-qwen-vs-bge-20260728.json`](evals/results/embedder-recall-qwen-vs-bge-20260728.json).

## Cortex Console (web UI)

An operator dashboard served by the daemon itself — point a browser at
**`http://127.0.0.1:8765/ui/`** (the `/health` and `/mcp` endpoints are
unchanged; the console is additive). It's a read-mostly instrument panel for
seeing and steering the memory a human otherwise can't observe:

- **Observatory**: health, per-layer counts, the memory store's capacity
  meter, dream gauges, consolidation review.
- **Cortex**: canonical facts by entity with provenance, version-history
  ladders, Adopt/Discard for contested slots.
- **World / Lessons / Episodes**.
- **Stream**: live search with rerank/BM25 toggles and a ranking-trace
  panel.
- **Recall**: multi-hop walks and paths between two entities.
- **Graph**: a 3D galaxy of entities with an entity page per star, and a
  table view.
- **Review**: the graph review queue. Accept/Reject merges or — for a
  source file and its own bare concept, `band.py` ↔ `band` — record an
  `implements` edge instead of forcing merge-or-dismiss. Proposals a
  background dream has already judged carry a verdict chip
  (accept/reject/leave with confidence, the model's reason in the tooltip)
  as a lead, never a decision.
- **Insight**: hubs, communities and open questions from the graph digest.
- **Settings**: every safe `config.yaml` scalar with live-vs-restart
  badges, diff-preview, and atomic save.

Bookmarks into the pre-v3 console (`#/console`, `#/atlas`,
`#/coordination`) land on the matching view.

The sidebar shows the daemon's version and build commit under the health
card, so checking that an update took needs no CLI command.

The **Board** is the coordination view: active roster/status age, reported
children, park needs/resume, resource holders and FIFO queues. It is
read-only, except that a maintainer signed in with a passkey can also read
a role's thread, send or withdraw passkey-signed messages there, and give or
take the conductor and coordinator roles.

- Pending mail counts are visible only for the caller's principal; the
  latest 100 retained send/read/ack/wake/expiry events omit all message
  bodies.
- This view requires a configured bearer on
  `coordination.allowed_principals`, even on an otherwise open loopback
  installation.
- Refresh neither receives/acknowledges mail nor settles expired leases.
  Snapshots are marked stale after a minute; use Refresh for current state.
- The API is `GET /api/agents?view=coordination&limit=50` (roster limit
  1–50); the default `/api/agents` awareness response is unchanged.
- Incoming audit visibility uses current recipient ownership, so incoming
  events may no longer appear after the recipient address is pruned; audit
  retention also bounds the timeline.
- A cold durable tier reports unavailable rather than initializing the bank
  through this read.

**Auth** mirrors `/mcp`: `/ui` (static shell) and `/health` are open;
`/api/*` requires the same `PSEUDOLIFE_MCP_TOKEN` bearer when one is set, or a
browser that is signed in to the Console. The board's mailbox routes
(`/api/coordination/*`), the hook routes (`/api/hook/*`), `/api/daemon-notice`
and `/api/console/link` take the bearer only.
The Console then shows a sign-in dialog: `pseudolife-mcp console` opens it
signed in, and a token pasted under "Advanced" is stored in the browser.

**Body caps.** REST `POST` bodies are capped in wire bytes; a larger body
gets HTTP 413 `{"error": "request_too_large"}`:

| Route | Cap |
|---|---|
| The text-bearing writes (`/api/facts/set`, `/api/consolidate`, `/api/supersede`) | 4 MiB |
| `/api/coordination/*` | 32 KiB |
| The session-end hook | 16 KiB |
| `/api/pair` | 1 KiB |
| The Console's sign-in (`/api/console/session`, `/api/console/passkey-challenge`) | 1 KiB, or 8 KiB for a passkey sign-in |
| Everything else | 256 KiB |

**Offline build.** No CDN, fully offline: a Svelte build committed under
`frontend/dist/` with vendored OFL fonts and a vendored 3D engine, served
straight from the daemon, so the daemon image does not need Node. The
released daemon image ships the build. CI rebuilds the frontend and checks
it against the committed build.

**UI development.** `npm run dev` in `frontend/` serves the Console at
`http://localhost:5173/ui/` and proxies `/api` and `/health` to a disposable
local daemon on port 8770
([frontend/README.md](frontend/README.md#develop)).

## Capabilities at a glance

| Capability | Status |
|---|---|
| Transport | Streamable-HTTP MCP daemon (`/mcp`); stdio shim is the installer default (per-session identity) — HTTP remains for single-session setups |
| Storage | Postgres 18 + pgvector (source of truth, ingested documents included since v57) |
| Associative store | Flat similarity store (default since the 2026-08-15 measured verdict; the 8-tier banded presets were retired on 2026-11-02); hybrid dense + BM25 ranking (BM25 on by default); contradiction detection admits potential updates, including a deterministic slot-identity path regardless of embedding similarity, while retaining earlier source notes; whole-note supersession requires an explicit replacement operation |
| Canonical-fact cortex | Single-writer: LLM dream pass + `memory_fact_*` (regex auto-promote opt-in, default off) |
| Set-valued slots | `memory_set_add` / `memory_set_remove` for many-current-value slots; one-way scalar→set conversion, aggregate scalars guarded (park as contender); an `assistant`-origin add cannot convert or join another tier's set, and cannot retract another tier's member |
| Provenance contenders | Tier-rank guard `user > action > agent > assistant`; `memory_fact_resolve` |
| Fact currency | Every cortex fact is dated (`asserted_at` / `age`); `freshness_class` (`evergreen` / `slow` / `volatile`) decays `effective_confidence` and flags `stale`. Left `auto`, the class is inferred from the entity's kind (schema v24 `entity_kinds`) — only `system` entities can rot; artifacts and concepts stay evergreen |
| Write-time labels | `authority` (`directive` / `observation` / `quoted` — the speech act, orthogonal to the `origin` tier) and `distortion_tolerance` (`constraint` / `procedural` / `belief` / `preference` / `episodic`) on entries and facts, set at write time (explicit, or a deterministic heuristic under `auto`) and inherited through supersession unless restated. A `constraint` source is carried verbatim through the dream (with a post-dream guard) and pinned ahead of cosine in `memory_search`'s cortex block and `memory_recall` when the query names its entity; a `quoted` source is low-trust for the two-man rule (schema v35) |
| Knowledge graph | Typed entities/edges, closed relation vocab, on-read closure (Postgres, read model built in the daemon, no AGE/Cypher) |
| World cortex | `memory_world_*` — cited external facts + age-decayed freshness (manual ingest) |
| Procedural memory | `memory_outcome` (signals) → dream-synthesised lessons via `memory_lesson_search`; `prefers`/`avoids` graph edges; single-writer |
| Sense of time + multi-writer | Per-write stamp (tx/valid time, HLC ordering, writer/session); `memory_history`; relative `age` on reads; one serialised writer, with a dormant per-slot `version` column for optimistic concurrency (not selectable yet) |
| Episodes + tags | Session episodes daemon-owned, keyed by a resolved five-tier session identity; hook eager-open or lazy-open on first store + idle reaper + prune-empty + resume-after-reap; nested sub-episodes with subtree-expanded recall; multi-valued `tags=[...]` |
| Session briefing | SessionStart hook injects lessons + verified world facts + last-session recap once per conversation (resume/compact get the episode handle, a pointer to the briefing and the session's own handoff); the plugin's per-turn note speaks only when lessons or other sessions' status notes changed (`pseudolife-mcp briefing` adds the unsure-graph section) |
| Consolidation | `memory_consolidation_candidates` + `memory_consolidate` |
| Optional components | Cross-encoder reranker (`rerank=True`): the Rust daemon provisions its one pinned reranker with its models, and a configured reranker model other than that default makes a Python-daemon host's move to Rust refuse before the backup, naming the setting |
| Web console | Cortex Console at `/ui/` — health/stats, fact review + history, 3D graph and review queue, search/trace, coordination board, config editor (read-mostly, token-gated like `/mcp`) |
| Schema version | v62 (Postgres meta version) — additive `ADD COLUMN IF NOT EXISTS` migrations on daemon start, **except v25**: the `vector(384)`→`vector(1024)` move is not additive, so the daemon refuses to start against an older-dimensioned bank until you re-embed it with the v0.23.1 release ([runbook](docs/runbooks/embedding-v25-migration.md)); [full version history](docs/guide/configuration.md#schema-version-history) |

## Troubleshooting

Start with `curl http://127.0.0.1:8765/health` — it reports the daemon's
`version`, the schema version, storage backend, auth state, and
`persist_errors` (non-zero means writes are failing to reach Postgres;
check `docker logs pseudolife-mcp-daemon`).

- **The cortex stays empty** (canonical facts never appear on their own).
  `/health` reporting `"extractor": "none"` means no extractor is
  configured, so the dream writes no facts and `memory_fact_set` is the
  only cortex writer. Point the daemon at an OpenAI-compatible endpoint
  ([Dreaming](docs/guide/dreaming.md)) or use the Docker tier's bundled
  sidecar. `"extractor": "disabled"` instead
  means dreaming itself is switched off in config. `"extractor":
  "stalled"` means an extractor is configured but live dreams have stopped
  reaching it; the `stall` sub-object gives the reason, the times, the
  `cause` and a `line` that says what failed and the one fix (without the
  URL or user names, which `memory_dream(action="status")`'s `stall_line`
  adds). For `stall.reason` `login_expired`, the extractor CLI is signed
  out (or a hosted endpoint rejected its key): sign it in again on the
  machine running the CLI shim by running `claude auth login` (or
  `claude`, then `/login`; `codex login` for Codex). See
  [When dreaming stalls](docs/guide/dreaming.md#when-dreaming-stalls).
- **Lite daemon refuses to start**: the lite tier is retired; move its
  bank with [Move a lite bank to
  Docker](docs/guide/configuration.md#move-a-lite-bank-to-docker).
- **First build is slow / big.** The Rust daemon downloads about 2.4 GB of
  models once, before its first start; the extractor sidecar
  adds a ~5.3 GB model download on its first build. Every start after that is
  offline and fast — if a *rebuild* is re-downloading models, the Docker
  layer cache was pruned.
- **Daemon unreachable after `wsl --shutdown`** (Windows): the host port
  forward is gone — `docker restart pseudolife-mcp-daemon` re-establishes it.
- **Docker eating RAM** (Windows): the WSL2 VM (`Vmmem`) claims up to ~50% of
  host memory by default. Copy `ops/wslconfig.example` to
  `%USERPROFILE%\.wslconfig`, tune `memory=`, then `wsl --shutdown`.
- **Port already in use**: the stack binds `127.0.0.1:8765` (daemon) and
  `127.0.0.1:5433` (Postgres). Change the host side in
  `ops/docker-compose.yml` if either collides.
- **Console shows "offline" / asks you to sign in**: "offline" means the daemon
  isn't reachable (see above); a sign-in prompt means it runs with a token.
  Run `pseudolife-mcp console` on the daemon's machine, or on any machine that
  uses Pseudolife once `pseudolife-mcp maintainer setup` gave the Console an
  HTTPS address: it opens the Console signed in (or prints a link and a short
  code where there is no browser). Pasting the daemon's token under
  "Advanced" still works.
- **The coding agent doesn't see the tools**: `claude mcp list` or
  `codex mcp list` should show
  `pseudolife-memory` ✓ connected. If not, re-check the URL
  (`http://127.0.0.1:8765/mcp` — the `/mcp` path matters) and the bearer
  header when a token is set. The daemon preloads the embedder on a warmup
  thread at start (~5–10 s); a very early first call can race it and take a
  few seconds.
- **Tools vanish after an upgrade / the client log says "Connection
  closed"** with a registration that still runs the retired Python client:
  rerun the installer, which moves the registration to the native client.
- **Claude Desktop says "Couldn't start for Cowork and Code sessions. Error:
  unhandled errors in a TaskGroup (1 sub-exception)"**: the real exception
  is at the bottom of `mcp-server-pseudolife-desktop.log`
  (`mcp-server-pseudolife-memory.log` for an entry not yet renamed) in the app's log
  folder (`%LOCALAPPDATA%\Claude\Logs` on Windows, `~/Library/Logs/Claude`
  on macOS). If it is a 401, the daemon is token-gated and the
  Desktop-launched shim holds no credential: Desktop sanitizes the
  environment, so put `PSEUDOLIFE_MCP_TOKEN_FILE` in the entry's `env` (see
  Claude Desktop under [Wire into your coding
  agent](#wire-into-your-coding-agent)) or re-run the installer. For a bank on
  this computer, name `claude-desktop` and every other app you use in its
  `--client` list. For a bank on another computer, name `claude-desktop` alone,
  [with its own token file or pairing
  code](docs/guide/remote-bank.md#with-the-installer-client-only-path). Then
  fully quit and relaunch. On the Windows Store build the file lives under
  `%LOCALAPPDATA%\Packages\Claude_*\LocalCache\Roaming\Claude\`. If the
  entry already carries `PSEUDOLIFE_MCP_TOKEN_FILE` and still 401s, the
  shim predates token-file support (releases through 0.15.0 read only
  the literal token): `pseudolife-mcp --help` from a capable shim lists
  `PSEUDOLIFE_MCP_TOKEN_FILE`; re-run the installer, which installs the
  native client as a new runtime beside the running one (no session has
  to close) and refuses to register an older shim against a token file.
- **A harness "removed tools" notice is not an outage.** A resumed session
  can carry a larger tool roster in its transcript than the current
  [toolset tier](docs/guide/configuration.md#toolset-tiers) serves —
  that's a visibility filter, not a disconnect. Make one `memory_search`
  call before concluding the MCP is down.

## Uninstall

**A retired lite install:**

1. Remove the MCP registration (`claude mcp remove pseudolife-memory` /
   `codex mcp remove pseudolife-memory`).
2. Run `pip uninstall pseudolife-mcp`.
3. If you have installed Pseudolife again since then (the Docker tier, or only
   the client), stop here and leave the data directory in place: it can also
   hold the native client and backups.
   Otherwise, if you also want the bank gone, delete the per-user data directory:
   `%LOCALAPPDATA%\pseudolife-mcp` on Windows,
   `~/.local/share/pseudolife-mcp` on Linux,
   `~/Library/Application Support/pseudolife-mcp` on macOS, or wherever
   `PSEUDOLIFE_MCP_DATA_DIR` points. Back it up first with the pip release
   that
   [Move a lite bank to Docker](docs/guide/configuration.md#move-a-lite-bank-to-docker)
   names; the native client does not open a lite bank.

**Docker tier** — deletion is deliberate at every step:

```bash
# 1. Optional: take a final backup first: pseudolife-mcp backup
# 2. Print the names of your volumes and write them down. Read the notes below
#    before step 3, which removes the containers that know these names.
docker inspect -f '{{range .Mounts}}{{.Type}} {{.Name}} {{.Destination}}{{println}}{{end}}' pseudolife-mcp-postgres pseudolife-mcp-daemon
# 3. Stop and remove the containers (volumes survive this).
docker compose -p pseudolife-mcp down
# 4. Remove the MCP registrations. Claude Desktop and Google Antigravity have
#    no command for it: see below.
claude mcp remove pseudolife-memory
codex mcp remove pseudolife-memory
gemini mcp remove pseudolife-memory -s user
# 5. Only when you're sure: delete the data volumes (THIS is the memory).
docker volume rm <bank volume from step 2> <state volume from step 2>
# 6. Optional: delete the daemon's model cache (about 2.4 GB, re-downloadable).
docker volume rm <models volume from step 2>
```

Step 2 prints one line for each volume or folder: its type, its name and its
path in the container. The path says what it is:

- `/var/lib/postgresql` or `/var/lib/postgresql/data`: the bank;
- `/data`: the daemon's state;
- `/models`: the model cache.

Delete only volumes that step 2 named. Skip steps 5 and 6, and leave every
volume in place, if:

- step 2 shows an error, or no line for the bank or for the state;
- step 2 shows a line for both bank paths;
- two lines show the same volume;
- you are not sure about a line.

A line that starts with `bind` is a folder of your own. These steps leave it in
place.

If the containers are already gone, step 2 cannot name the volumes. Leave them
in place: they cost only disk space.

Step 3 removes the containers by the name of their Compose project. If you
chose another name, use it after `-p` (`docker compose ls -a` lists the names).
If a stack manager deployed the bank, remove the stack there instead and keep
its volumes.

For step 4, two apps need an edit of their own file:

- **Claude Desktop:** remove `pseudolife-desktop` from `mcpServers` in
  `claude_desktop_config.json` ([where it is](#wire-into-your-coding-agent)).
  Also remove `pseudolife-memory` there if its `env` sets
  `PSEUDOLIFE_WRITER_ID` to `claude-desktop`: older installers used that name.
  Then fully quit and relaunch the app.
- **Google Antigravity:** remove only `pseudolife-memory` from `mcpServers` in
  `~/.gemini/config/mcp_config.json`.

Backups also hold the memory: `~/.pseudolife-mcp/backups`, and `data/backups` in
a checkout. They stay until you delete them too. If `ops/migrate-pg18.ps1` once
moved this bank to PostgreSQL 18, it kept the PostgreSQL 16 volume with the
bank as it was then. These steps leave that volume in place, unless step 2
names it; `docker volume ls` lists it.

A machine that ran the retired host-process daemon also has its logon
task: remove it with
`Unregister-ScheduledTask -TaskName "Pseudolife-MCP Daemon"`.

Where an install wrote hooks into its clients' settings, also remove the
SessionStart briefing and board check-in hooks (`pseudolife-mcp briefing
--hook-json`, the second with `--coordination`) — plus the UserPromptSubmit
memory-change hook
(`pseudolife-mcp prompt-hook`; older installs: the discipline echo) — from
`~/.claude/settings.json` and/or `~/.codex/hooks.json` (a timestamped
`.bak-*` sits next to each edited file).

## Testing

`pip install -r rust/ci/requirements-tests.txt -r rust/ci/requirements-evals.txt`,
then `pytest tests/`
([CONTRIBUTING.md](CONTRIBUTING.md) has the setup). The Python suite covers
the installers, plugin hooks, ops scripts and doc guards; the daemon and
native client are tested in Rust (`cargo nextest run`, see
[rust/DEV.md](rust/DEV.md)).

- **Database.** The PG-backed suites each target a throwaway per-run
  `pseudolife_memory_test_<pid>` database on the bundled dev container
  (never your real bank; concurrent runs can't collide), dropped on exit,
  and skip cleanly without Postgres.
- **Login.** The suite logs in with its own test login, which cannot open
  the bank (`pseudolife-mcp test-login create` writes
  `~/.pseudolife-mcp/test-pg.env`; see
  [agent isolation](docs/guide/agent-isolation.md)), else the password in
  `ops/.env` (override with `PSEUDOLIFE_TEST_DATABASE_URL` or
  `PSEUDOLIFE_TEST_PG_PASSWORD`).
- **Rejected credentials.** A server that is reachable but rejects the
  credentials *errors* the PG-backed tests rather than skipping them, so a
  rotated password can never produce a green run by accident.

Full dev setup: [CONTRIBUTING](CONTRIBUTING.md).

## What's not built yet

- **Reflection via MCP sampling** — would let the dream borrow *Claude
  itself* as the extractor;
  [Claude Code doesn't yet support it](https://github.com/anthropics/claude-code/issues/1785).
- **Replication / offline copies** — one daemon owns one bank; other
  machines use it over the network
  ([remote bank](docs/guide/remote-bank.md)), but there is no replica or
  offline mode.
- **Automated world-knowledge ingestion** — populating the world cortex
  from the live web needs a web-fetch tool the standalone server doesn't
  ship; an agent with web access can automate the fetch+cite step today
  via `memory_world_set`.

## Support

**Solo-maintained, best-effort.** One person builds, tests, and runs this;
there is no support contract and no response-time commitment. That said,
issues are read and most get an answer.

- **Something is broken** → open a
  [bug report](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/new?template=bug_report.yml).
  The form asks for your `/health` output, schema version, install tier,
  and client, because those four answer most questions before any
  back-and-forth.
- **Something is missing** → open a
  [feature request](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/new?template=feature_request.yml).
  Say what you were trying to do, not only what to add.
- **A security problem** → do **not** open a public issue. Use GitHub's
  private vulnerability reporting — [SECURITY.md](SECURITY.md). Memory
  integrity specifically: [security posture](docs/guide/security-posture.md).
- **Sending a patch** → [CONTRIBUTING](CONTRIBUTING.md) and
  [CODE_OF_CONDUCT](CODE_OF_CONDUCT.md). The bar is "surgical, tested, and
  explained", not "big".

If you need someone to call, [Comparison — use something else
if](docs/guide/comparison.md#use-something-else-if) names vendors who sell
support.

## License

Apache-2.0 — see [LICENSE](LICENSE) and [NOTICE](NOTICE).
