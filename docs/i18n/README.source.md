<!-- i18n-source: v21 (2026-12-28) — canonical English text for the translated
     front doors in this directory. Translators: keep every fenced code block
     byte-identical (commands are never translated); keep "Pseudolife-MCP",
     "Claude Code", "Codex", "MCP", "Cortex Console", and tool names like
     memory_search in English; translate everything else in a natural
     technical register. Each translation must carry the matching
     "i18n-sync" marker (guard: tests/test_i18n_readme.py). Volatile claims
     (versions, sizes, counts, defaults) deliberately live only in the
     English docs this file links to. -->

# Pseudolife-MCP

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
current facts. It calls this dreaming. The model that dreams is most of
the cost, and the installer asks which one you want:

- **A local model in Docker** (the default). Nothing leaves your computer,
  and it needs much more disk and memory.
- **A model of a provider**, through a CLI that you are already signed in
  to. The install is much lighter, and your stored notes go to that
  provider, which turns them into facts.

In every case your memory is stored on your own machine, in PostgreSQL in
Docker. Read the numbers for disk, memory and time before you install:
[What it costs](../../README.md#what-it-costs).

## Quickstart

You need Docker, git and at least one coding agent that speaks MCP. The
machine that runs the memory bank must have a 64-bit Intel, AMD or ARM
processor (on Windows, Intel or AMD):
[what it needs](../../README.md#what-it-needs). On Linux or macOS:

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

Run it as yourself, not with `sudo`. The installer asks where the memory
bank lives and which agents to connect, checks the machine, and then asks
which model dreams. Where something is missing, it stops and names the fix.
You can run it again at any time: it keeps your answers and your memory.

## Check that it works

Open a new terminal and run:

```bash
pseudolife-mcp doctor
```

It prints a report that should contain `"ok": true`. Then start a new
session in one agent and tell it *"remember that our staging server is
haze-02"*. Start another session, in a second agent if you connected two,
and ask *"which server is staging?"*. `pseudolife-mcp console` opens the
Cortex Console in your browser, where you see the note.

If a step fails: [Troubleshooting](../guide/troubleshooting.md).

## Removing it

Removal is by hand, and nothing in it deletes your memory unless you say
so. The order of the steps matters:
[Remove Pseudolife](../guide/install-and-move.md#remove-pseudolife).

## Documentation (English)

The canonical, always-current documentation is in English:

- [README](../../README.md): costs, install, checks, what else it does,
  measured results
- [Install and move](../guide/install-and-move.md) ·
  [Tools](../guide/tools.md) · [The Cortex Console](../guide/console.md) ·
  [Troubleshooting](../guide/troubleshooting.md)
- [Providers](../guide/providers.md) ·
  [Configuration](../guide/configuration.md) ·
  [Dreaming](../guide/dreaming.md) · [Retrieval](../guide/retrieval.md) ·
  [Episodes](../guide/episodes.md) ·
  [Memory model](../guide/memory-model.md) ·
  [Benchmarks](../guide/benchmarks.md)

This page is a translated introduction, synced to the English README at the
version noted above; where they disagree, the English documentation is
authoritative.
