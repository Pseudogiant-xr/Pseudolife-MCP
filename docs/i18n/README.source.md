<!-- i18n-source: v19 (2026-12-23) — canonical English text for the translated
     front doors in this directory. Translators: keep every fenced code block
     byte-identical (commands are never translated); keep "Pseudolife-MCP",
     "Claude Code", "Codex", "MCP", "Cortex Console", and tool names like
     memory_search in English; translate everything else in a natural
     technical register. Each translation must carry the matching
     "i18n-sync" marker (guard: tests/test_i18n_readme.py). Volatile claims
     (versions, sizes, counts, defaults) deliberately live only in the
     English docs this file links to. -->

# Pseudolife-MCP

**Persistent long-term memory for Claude Code, Codex, and other MCP clients.**

An MCP server that gives coding agents a long-term memory that persists
across sessions — surviving context compactions and fresh tasks. Your
coding agent is the intelligence; this server is its memory on disk.

What you get:

- **Associative memory with honest forgetting** — a flat similarity store
  ranked by hybrid dense-plus-lexical retrieval, with conflict detection
  that admits potential updates while preserving earlier source notes;
  whole-note replacement is explicit.
- **Canonical facts, not vibes** — one *current* value per
  `entity.attribute` slot (or a member set, for slots that hold many
  concurrent values); corrections supersede rather than silently
  overwrite, and the full version history survives.
- **Dreams** — while you're away, an extractor consolidates the memory
  stream into canonical facts and a knowledge graph.
- **Lessons from its own work** — successes, dead-ends, and your
  corrections become do/avoid guidance surfaced at the start of every
  session.
- **A web console to watch it think** — the Cortex Console: memory stream,
  fact history, knowledge-graph atlas, session episodes, and document RAG.

## Quickstart

The installer is the recommended route. It sets up a Docker bank with the
dream extractor you choose and wires your coding agents through the native
`pseudolife-mcp` client, which itself needs no host Python:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"   # Linux / macOS
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)   # Windows
ops/install.sh          # Linux / macOS
ops\install.ps1         # Windows (pwsh 7+)
```

What it asks and what it sets up are in the Durable tier section below.

Then, in your coding agent: *"remember that my staging box is
haze-02"* — and in a fresh session days later, *"which box is staging?"*
gets the answer back from memory. Browse everything in the Cortex Console
at `http://127.0.0.1:8765/ui/`.

The lite tier (the pip package with an embedded PostgreSQL bank and no
Docker) is retired, and the installer refuses a machine that still holds a
lite bank. Move that bank first, with
[Move a lite bank to Docker](../guide/configuration.md#move-a-lite-bank-to-docker):
it backs the stopped bank up and restores it into the new Docker bank.

### Durable tier — Docker

For a long-lived bank: the bundled extractor,
external volumes, health-checked services, and backup/rollback tooling.
Requires Docker and at least one MCP-capable coding agent. The installer
registers Claude Code, Claude Desktop, Codex, Gemini CLI and Google
Antigravity; anything else gets paste-ready config. One command from clone to
first memory:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"   # Linux / macOS
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)   # Windows
ops/install.sh          # Linux / macOS
ops\install.ps1         # Windows (pwsh 7+)
# Codex: add --client codex / -Client codex
# Both:  add --client both  / -Client both
# Gemini: add --client gemini — or several: --client claude,codex,gemini
# Other MCP agents (Cursor, Windsurf, Zed, ...): --client generic
```

The installer checks prerequisites (printing one exact fix line for anything
missing) and asks which dream extractor to use — a Claude model via your
Max plan (the lightest install), the Claude shim with the bundled local
model as automatic fallback, the same two shapes with an OpenAI model on a
ChatGPT plan (via the Codex CLI), the same two shapes with any
OpenAI-compatible server you name, or the bundled local model alone, which
needs no plan at all. It then brings the stack up, wires the selected
clients (session hooks where the client has a hook system, and the MCP
transport registration), and health-checks the daemon. It is idempotent:
re-run it any time; `--extractor <mode>` switches extractor setups.

When Claude Code is a selected client, the installer also adds the Claude
Code **plugin** (`--claude-plugin skip` / `-ClaudePlugin skip` opts out).
The plugin's memory session-start hook — the same one verified Codex hooks
run — serves a compact core of the memory-loop guidance and a bounded live
briefing; the plugin also adds per-prompt reminders and the `/dream` +
`/memory-status` commands. Without the plugin, the installer's Claude Code
`settings.json` hooks deliver a compact briefing at session start and a
per-turn note when the memory changed. By default neither serves the full
memory-loop guidance: for that, append `examples/CLAUDE.memory.md` to your
`CLAUDE.md` or `AGENTS.md`. The MCP server itself is registered by the
installer, so the plugin never doubles its tools. To add the plugin by
hand, inside Claude Code:

```
/plugin marketplace add https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
/plugin install pseudolife-memory@pseudolife-mcp
```

Codex — the installer's default (shim mode) wires the same stdio shim it
uses for Claude, keeping `PSEUDOLIFE_MCP_NO_SPAWN=1` set on the Docker
tier so a Codex session gets its own identity instead of inheriting a
concurrent Claude session's episode. Exact commands, the direct-HTTP
alternative, and non-default ports/tokens:
[README — Wire into your coding agent](../../README.md#wire-into-your-coding-agent).

## How it works

The agent stores one claim at a time as it works (`memory_store`,
`memory_fact_set`). Between
sessions, the **dream** distils the stream into canonical facts, graph
relations, and procedural lessons. Where session hooks are installed — the
Claude Code plugin, the installer's Claude Code `settings.json` hook, or
verified Codex hooks — a briefing at the start of a new session injects what
the memory is unsure about, lessons from past work, and where you left off
(the plugin's hook gives a resumed or compacted session a shorter pointer to
it instead). The installer sets up no such hooks for Gemini CLI or other MCP agents, so those
setups get no briefing; the MCP
server's own short instructions still ask the agent to search memory at
task start. Retrieval blends semantic search over the associative store
with the canonical fact store, so corrected answers win over stale ones.

## Documentation (English)

The canonical, always-current documentation is in English:

- [README](../../README.md) — full install, wiring, tools, troubleshooting
- [Updating](../../README.md#updating) — installer migration, client refresh, and restarting sessions
- [Configuration](../guide/configuration.md) · [Retrieval](../guide/retrieval.md)
  · [Dreaming](../guide/dreaming.md) · [Episodes](../guide/episodes.md)
  · [Memory model](../guide/memory-model.md) · [Benchmarks](../guide/benchmarks.md)

This page is a translated introduction, synced to the English README at the
version noted below; where they disagree, the English documentation is
authoritative.
