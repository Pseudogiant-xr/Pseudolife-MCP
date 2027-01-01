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

**One long-term memory that all your coding agents share, on your own computer.**

Pseudolife-MCP gives Claude Code, Codex and other MCP clients a single
memory that each of them reads and writes. What one agent learns, another
knows later: in a new session, after a context compaction, after a restart.
It runs in Docker on your own machine, and it is for people who work with
coding agents every day and are tired of explaining the same project to
each of them again.

## An example

In Claude Code:

> remember that our staging server is haze-02 and that deploys go out on Tuesdays

Claude Code saves that note with the `memory_store` tool. Later, in Codex:

> which server is staging?

Codex calls `memory_search`, finds the note that Claude Code wrote, and
answers `haze-02`.

An agent stores and searches because it is told to: the installer gives
each agent that guidance through hooks, standing instructions or the
server's own short instructions, depending on what the agent supports. A
model can still skip a step, so the web console shows you what was really
stored.

## What it costs

Pseudolife-MCP is free and open source (Apache-2.0). It costs disk and
memory, and it asks you for one decision about privacy.

In the background, Pseudolife turns the notes that agents store into
current facts, such as "the staging server is haze-02". It calls this
dreaming. The model that dreams is most of the cost, and the installer asks
which one you want. The two most common answers:

| | `sidecar` (the default) | `claude-only` |
|---|---|---|
| What dreams | A local model, in Docker | A Claude model, through your signed-in `claude` CLI (a Max plan, or an API key) |
| What leaves the computer | Nothing | Your stored notes go to Anthropic, which turns them into facts |
| Free disk to have | 24 GB, of which it uses about 21 GB | 9 GB, of which it uses about 5 GB |
| Memory to give Docker | 10 GiB | 4 GiB; the daemon uses about 2 GB at rest |
| Time to install | More than 7 minutes | About 3 minutes |

The times and the 5 GB of `claude-only` come from one test install of each
mode, release 0.33.0 on Ubuntu 24.04 on 28 December 2026, and the time
depends on your connection. Neither install was complete. The `claude-only`
one set up the database, the daemon and the agents, but could not start the
helper that reaches the
`claude` CLI on the test machine, and the installer said so (exit 5); its
numbers cover everything else. The `sidecar` one ran out of space on a
disk with 24 GB free after about seven minutes, in its last step
([#2732](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/2732)),
so its time is the least it needs. Since then the build needs 5.3 GB less.
The 21 GB are calculated from an install with a smaller model, because no
test machine had room for the real one.

Before it pulls or builds an image, the installer compares what the mode
needs with the free space where Docker keeps its data. If a first install
does not fit, it stops with both numbers. Where it cannot measure that
space, as with Docker Desktop, it says what it needs and goes on. The
`sidecar` figures are for Docker 29; a host that was upgraded from an older
Docker stores images in another way and needs less
([what the installer asks for, part by part](docs/guide/install-and-move.md#daemon-engine)).

The memory sizes are the ones that were tested and held, in November 2026;
with `sidecar`, 4 GiB was too little, and sizes in between were not tested. On Linux, Docker's memory is the machine's; Docker Desktop
has a limit of its own
([Windows](docs/guide/configuration.md#windows--wsl2-memory-docker-tier)).
What each part keeps on disk after the build:
[the disk table](docs/guide/install-and-move.md#what-it-takes-on-disk).

The other answers: `openai-only` dreams through the Codex CLI on a ChatGPT
plan, `endpoint` uses any OpenAI-compatible server that you name, and each
has a `-fallback` form that keeps the local model as a backup
([extractor modes](docs/guide/dreaming.md#extractor-modes-and-dreamer-models)).

In every mode:

- **Your memory is stored on your machine**, in PostgreSQL in Docker.
  Whether stored notes are also sent to a model provider for dreaming is
  the choice in the table above. Search runs on models that the daemon
  downloads once from Hugging Face (about 2.5 GB, counted above).
- **The daemon and the database answer on this machine only**
  (`127.0.0.1`) unless you
  [open the bank to other machines](docs/guide/remote-bank.md), and the
  memory tools ask for a token that the installer creates. On Linux with
  Docker Engine, the modes that dream through your `claude` or Codex CLI
  add a helper that listens on Docker's bridge address, where the
  daemon's container reaches the CLI ([the Claude shim](docs/guide/dreaming.md#claude-primary-with-local-fallback)).
- **The daemon asks GitHub whether a newer release exists.** The request
  carries no credentials and no memory content, and
  [one setting](docs/guide/configuration.md#being-told-and-the-unattended-client-half-updates)
  turns it off.
- **What an agent reads from memory becomes part of its conversation**, so
  it goes wherever that agent's conversations go.
- **The bank is backed up every day** to `~/.pseudolife-mcp/backups`, by a
  job that the installer or the next update adds to your computer's scheduler
  ([the daily backup](docs/guide/configuration.md#the-daily-backup)). Those
  backups are on the same disk as the bank.
- **Updates and restores each need 8 GiB of free disk.**

### What it needs

- **A 64-bit machine for the bank.** Use Linux on x86_64 or arm64, or
  Docker Desktop with Linux containers on x64 Windows, an Intel Mac or an
  Apple silicon Mac. For ARM, choose a release that publishes both
  [server images for arm64](docs/guide/install-and-move.md#daemon-engine).
  You can also [share one bank across machines](docs/guide/remote-bank.md).
- **Docker** with the Compose v2 and buildx plugins (Docker Desktop has
  both), and **Git**.
- **At least one coding agent.** The installer connects Claude Code, Claude
  Desktop, Codex, Gemini CLI and Google Antigravity, and prints the
  configuration for any other MCP client
  ([what each agent gets](docs/guide/providers.md)).
- **On Linux:** glibc 2.35 or newer (Ubuntu 22.04, Debian 12), and your
  user in the `docker` group: `sudo usermod -aG docker $USER`, then log out
  and in again.
- **On Windows:** PowerShell 7.

> [!WARNING]
> Membership of the `docker` group is equivalent to root on that machine:
> that is how Docker works, not something Pseudolife adds. To avoid granting
> it, run the installer from an account that already uses Docker. Rootless
> Docker and Podman are not supported yet
> ([#1642](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/1642)).

## Quickstart

Read [What it costs](#what-it-costs) first: the default answer to one of the
installer's questions needs far more disk than the light one.

On Linux or macOS:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"
ops/install.sh
```

On Windows, in PowerShell 7:

```powershell
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)
ops\install.ps1
```

Run it as yourself, not with `sudo`. The installer asks:

1. **where the memory bank lives** (Enter: on this machine);
2. **which agents to connect**. Then it checks the machine and, where
   something is missing, stops and names the fix;
3. **which dream extractor to use** (Enter: `sidecar`; see
   [What it costs](#what-it-costs));
4. a few follow-up questions that depend on those answers. Where a
   question has a default, Enter takes it.

To take the light mode without being asked:

```bash
ops/install.sh --extractor claude-only      # Windows: ops\install.ps1 -Extractor claude-only
```

On macOS, a mode that dreams through the `claude` or Codex CLI has no
autostart for its helper: the installer prints the command that starts it.
Until it runs, an `-only` mode does not dream, and a `-fallback` mode
dreams with the local model.

You can run the installer again at any time: it keeps your answers and your
memory. Every question, flag and refusal:
[Install and move](docs/guide/install-and-move.md). For a script, or an
agent that installs it for you:
[unattended install](docs/guide/install-and-move.md#unattended-install).

### Check that it works

1. **The daemon and the client.** Open a new terminal and run:

   ```bash
   pseudolife-mcp doctor
   ```

   It prints a report that should contain `"ok": true`.
2. **Each agent that you connected.** For Claude Code, `claude mcp list`
   should show `pseudolife-memory` as connected. For Codex,
   `codex mcp list` should list `pseudolife-memory` as `enabled`; Codex
   does not test the connection there.
3. **The memory itself.** Start a new session in one agent and tell it
   *"remember that our staging server is haze-02"*. Then start another
   session, in a second agent if you connected two, and ask *"which server
   is staging?"*.
4. **The console.** `pseudolife-mcp console` opens the Cortex Console in
   your browser, signed in. The note from step 3 is in its Stream view.

If a step fails: [Troubleshooting](docs/guide/troubleshooting.md).

## Uninstall

On a computer that uses a bank elsewhere, `pseudolife-mcp uninstall` removes
everything: it shows what goes and what stays, and asks once. On the
computer that runs the bank, removal is by hand, and nothing in it deletes
your memory unless you say so. What an install leaves there:

- **Your memory:** two Docker volumes (`pseudolife-mcp-bank` and
  `pseudolife-mcp-state`), your backups in `~/.pseudolife-mcp/backups`, and
  the files you put in `~/.pseudolife-mcp/documents`. The file `ops/.env`
  in the checkout holds the bank's password: keep it while you keep the
  volumes.
- **In Docker:** the containers, their images, and a volume with the search
  models. One of the containers, `pseudolife-mcp-keep-volumes`, only keeps
  the bank's volumes safe from `docker volume prune -a`.
- **In each connected agent:** its MCP registration, the Claude Code plugin
  or the Codex hooks, and, where the installer added one, a block of
  standing instructions.
- **In your computer's scheduler:** the daily backup job, and a scheduled
  update if you set one up.
- **In your home folder:** the `pseudolife-mcp` client, and the folder
  `~/.pseudolife-mcp` with the login tokens.

The order matters, because an agent that still has a hook or a registration
for a program that is gone reports an error in every session. The steps, in
order, with the exact command for each:
[Remove Pseudolife](docs/guide/install-and-move.md#remove-pseudolife).

## What else it does

- **One current answer per fact.** A correction replaces the old value, and
  its recent earlier versions stay readable
  ([the memory model](docs/guide/memory-model.md)).
- **Dreaming.** In the background, stored notes become facts and a
  knowledge graph ([Dreaming](docs/guide/dreaming.md)).
- **Lessons from the agents' own work.** What worked, what failed and what
  you corrected become do and avoid guidance, shown at session start in
  Claude Code and Codex
  ([lessons](docs/guide/memory-model.md#procedural-memory--the-lessons-store-schema-v10)).
- **Search by meaning and by exact words**, in one ranking
  ([Retrieval](docs/guide/retrieval.md)).
- **Facts about the outside world, each with its source**
  ([the world cortex](docs/guide/memory-model.md#world-knowledge--the-world-cortex-schema-v9)).
- **Documents you add** (text, Markdown, HTML or PDF), searchable beside
  the memory
  ([the reference bank](docs/guide/memory-model.md#background-documents--the-reference-bank)).
- **A second computer on the same memory**
  ([Sharing one bank across machines](docs/guide/remote-bank.md)).
- **A backup every day**, and restore with one command
  ([Backups](docs/guide/configuration.md#backups)).
- **An agent board (experimental).** Sessions that work at the same time
  see each other and send each other messages. It does not lock files
  ([agent coordination](docs/guide/configuration.md#experimental-agent-coordination)).
- **A web console** that shows the facts with their history, a live
  search, the knowledge graph and what waits for your review
  ([The Cortex Console](docs/guide/console.md)):

![Cortex Console, Observatory view](https://raw.githubusercontent.com/Pseudogiant-xr/Pseudolife-MCP/master/docs/images/cortex-console-observatory.png)

Every tool that an agent sees: [Tools](docs/guide/tools.md). How it differs
from a notes file, a journaling plugin and a plain vector store, and when
something else fits better: [Comparison](docs/guide/comparison.md).

## Measured results

These numbers were measured on the earlier Python engine, on the full
500-question LongMemEval benchmark (oracle variant, all six question
types). A test ties each one to a run file in this repository.

| LongMemEval oracle, 500 questions | naive RAG | commit-gated cascade |
|---|---:|---:|
| accuracy, all six question types | 0.688 | 0.690 |
| context tokens per question | ~1210 | **~883** |
| knowledge-update slice (78 of the 500) | 0.859 | ~~0.936~~ (retired — see below) |

Naive RAG answers from the six most similar raw turns. The cascade answers
from the stored facts when they give an answer, and from raw turns when
they do not.

- **A tie on accuracy, on about 73% of the context.** 0.690 against 0.688
  is one question in 500 on a single pass, and nobody should read it as a
  win.
- **The memory loses** where an answer has to be put together across
  sessions.
- **The 0.936 is retired.** It was measured with the earlier answering and
  judging model. On the same 78 questions, its successor
  Qwen3.8-27B puts the cascade at **0.846**, below the naive-RAG control —
  which lands on 0.859 on both stacks. The table above is on the older
  judge and has not been judged again, so read its cascade row as an upper
  bound.
- **One win held under a second, independent judge.** Re-run on 2026-09-04
  with facts and raw turns together, at the control's budget of 6 turns,
  the same 500 questions give
  hybrid **0.730** against naive RAG's 0.690 under the local judge and
  **0.736** against 0.694 under `claude-opus-5` — paired **+0.040 / +0.042**,
  p 0.015 / 0.013 — bought with *more* context, ~1229 tokens against the
  control's ~1124, not less, and carried mostly by temporal-reasoning
  questions.

The judge is a local model: compare within a row, never against
leaderboards that another judge graded. The tables per question type, both
judge stacks side by side and every run file:
[Benchmarks](docs/guide/benchmarks.md).

## Documentation

| Page | What is in it |
|---|---|
| [Install and move](docs/guide/install-and-move.md) | What the installer asks and sets up, unattended installs, disk sizes, moving a bank, Portainer, removal |
| [Tools](docs/guide/tools.md) | Every tool an agent sees, the three toolset tiers, how to use them |
| [Providers](docs/guide/providers.md) | What each coding agent gets, registering an agent by hand, Codex hooks, the AGENTS.md standard |
| [The Cortex Console](docs/guide/console.md) | The web console: its views, the Board, access to its API |
| [Dreaming](docs/guide/dreaming.md) | Extractor modes and models, the local sidecar, a Claude or OpenAI model, cadence, deep dream |
| [The memory model](docs/guide/memory-model.md) | Facts and their history, contenders, the world cortex, lessons, documents |
| [Retrieval](docs/guide/retrieval.md) | Reranker, BM25 hybrid, abstention floors, debugging a miss, `memory_recall`, the knowledge graph |
| [Episodes and sessions](docs/guide/episodes.md) | Session episodes, the briefing hook, nested sub-episodes, tags |
| [Configuration](docs/guide/configuration.md) | Settings, the client, backups, updating, schema history |
| [Sharing one bank across machines](docs/guide/remote-bank.md) | Exposing the daemon over Tailscale, a LAN or a proxy; adding a machine; client-only installs |
| [Troubleshooting](docs/guide/troubleshooting.md) | The checks to run first, then each symptom and its fix |
| [An older install](docs/guide/older-installs.md) | A lite bank, the retired Python daemon, releases up to 0.15.0, upgrades that are not automatic |
| [Benchmarks](docs/guide/benchmarks.md) | LongMemEval results, and why extraction quality dominates |
| [Comparison](docs/guide/comparison.md) | Mem0, Zep/Graphiti, Letta, Cognee, memU, Memori: the axes, and when to use something else |
| [Security posture](docs/guide/security-posture.md) | Memory poisoning (ASI06): every shipped mitigation, and what is not defended |
| [Agent isolation](docs/guide/agent-isolation.md) | Running agent sessions under an account that cannot reach the bank's keys; the test suite's own database login |
| [Coordination recovery](docs/guide/coordination-recovery.md) | Agent mailboxes, maintainer passkeys and the board's audit log after a database restore |
| [Secure MCP Tunnels (retired)](docs/guide/tunnels.md) | Removing a ChatGPT developer-app tunnel that an earlier release set up |

Also: [`evals/README.md`](evals/README.md) (how the benchmarks are run),
[CHANGELOG](CHANGELOG.md) and [CONTRIBUTING](CONTRIBUTING.md).

## Updating

```bash
pseudolife-mcp update            # the newest release
pseudolife-mcp update --check    # exit 0 when a newer release exists, 3 when current
```

One command updates the daemon, the client and the agents' plugin files.
It backs the bank up before it replaces anything, and it needs 8 GiB of
free disk. When an update leaves Codex's hooks waiting for your approval,
it prints the step
([which installs, and why](docs/guide/providers.md#manual-copy-the-launcher)).
Every step,
scheduled updates and updating from a checkout:
[Updating](docs/guide/configuration.md#updating-pseudolife-mcp-update).

## Wire into your coding agent

The installer registers the memory server with each agent you choose and
gives the agent its guidance, so there is normally nothing to do by hand.
To change the list later, run the installer again and name every agent
that you use, for example `ops/install.sh --client claude,codex,gemini`
(`-Client` on Windows). For an MCP client that the installer does not know,
or to do it by hand:
[Registering an agent by hand](docs/guide/providers.md#registering-an-agent-by-hand).
What each agent supports: [Providers](docs/guide/providers.md).

## Troubleshooting

Run `pseudolife-mcp doctor` first: it checks the client, the daemon that
it reaches and each agent's registration. Then find the symptom in
[Troubleshooting](docs/guide/troubleshooting.md).

## An older install

A machine with a lite bank (the pip package, no Docker), a Docker host on
the retired Python daemon, or a release up to 0.15.0 has a step of its own
before the current release serves it:
[An older install](docs/guide/older-installs.md).

## What's not built yet

- **Dreaming through MCP sampling.** The dream cannot borrow the agent's
  own model over MCP: that is not built, and
  [Claude Code does not support sampling](https://github.com/anthropics/claude-code/issues/1785).
  A Claude model can run the dream through the `claude` CLI instead
  ([Dreaming](docs/guide/dreaming.md#claude-primary-with-local-fallback)).
- **Replication and offline copies.** One daemon owns one bank. Other
  machines use it over the network
  ([remote bank](docs/guide/remote-bank.md)), and there is no replica and
  no offline mode.
- **Automatic world-knowledge collection.** Pseudolife does not fetch from
  the web itself. An agent with web access can fetch a page and store a
  cited fact with `memory_world_set`.

## Support

One person builds, tests and runs this, and support is best-effort: there
is no support contract. Issues are read, and most get an answer.

- **Something is broken:** open a
  [bug report](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/new?template=bug_report.yml).
- **Something is missing:** open a
  [feature request](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/new?template=feature_request.yml),
  and say what you were trying to do.
- **A security problem:** do not open a public issue. Report it privately
  as [SECURITY.md](SECURITY.md) says; it promises an acknowledgement
  within 7 days. On the integrity of the memory itself:
  [security posture](docs/guide/security-posture.md).
- **A patch:** [CONTRIBUTING](CONTRIBUTING.md), which also says how to run
  the tests, and the [code of conduct](CODE_OF_CONDUCT.md).

If you need hosted memory or someone to call,
[Comparison](docs/guide/comparison.md#use-something-else-if) lists hosted
alternatives.

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
