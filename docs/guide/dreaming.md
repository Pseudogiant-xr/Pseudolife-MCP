# Dreaming — consolidating memories into facts

The dream pass, its extractor tiers (none / agent-driven / headless
auto-sweep), the bundled CPU sidecar, upgrading to a bigger model, the
Claude-primary fallback setup (default dreamer model `claude-opus-5-6`), an
OpenAI model via the Codex CLI, cadence, deep dream, and the deliberate consolidation workflow. Part of the
[user guide](../../README.md#documentation).

A **dream** distils the recent associative stream (MIRAS) into canonical
cortex facts: pull unconsolidated memories → extract
`(entity, attribute, value)` claims (a claim may also carry
`op: "add"|"remove"` to target a [set-valued
slot](memory-model.md#set-valued-slots-schema-v26) — solicited by the shipped prompt
since 2026-08-01, paired with a counts-are-never-members rule; see the
[memory model](memory-model.md#dream-extraction) for the measurement
story) → `memory_fact_set` → acknowledge the exact input entries.
Acknowledgement survives restart and does not depend on timestamp order:
a new entry remains pending even when it shares an older entry's timestamp
or arrives with a backdated timestamp. Returning to an old session adds
new pending entries; there is no "session finished" event to detect.

Claim application remains **at least once**. If claim writes succeed but
acknowledgement fails, a retry can apply those claims again. The numeric
**cursor** is monotonic display metadata, not the boundary that selects
pending entries. Relations and lesson synthesis run after the input batch
is acknowledged and are separate from this acknowledgement contract.

For manual extraction, retain the opaque `commit_token` returned by
`memory_dream(action="pull")`. After writing the extracted facts, call
`memory_dream(action="commit", commit_token=<that token>)`. It acknowledges
only that pull's entries. Repeating a successful commit is idempotent;
a token from another bank is rejected. A numeric
`cursor` cannot safely identify a batch and is no longer accepted for a
commit. Pull again to obtain a token. An empty pull has no token to commit.

An entry deleted between the pull and the commit does not fail the batch:
the surviving entries are acknowledged and the commit reports `missing: N`
for the ones that are gone, since a deleted entry can never be pulled
again. A pull likewise never stalls on an entry that failed to persist —
it re-persists what it can, excludes what it cannot, and reports
`skipped_unpersisted: N`; those entries stay pending for the next pass.

PostgreSQL schema v38 classifies old entries once using the previous cursor
and the configured source eligibility. Entries excluded by that policy stay
pending so a later policy change can include them. This migration
preserves the old boundary; it does not recover entries already
skipped before migration. Logical imports create a new bank token identity;
old source-bank tokens cannot commit against the imported bank.
If a file import fails validation before writing any imported content,
repairing those source files allows a retry, including after the daemon
has accepted new entries. Once any import writes begin, retries require
the original source files so two different imports cannot be mixed.

Extraction is pluggable; pick the tier that fits — the stack ships with
tier 2 preconfigured (the extractor sidecar), and **no self-hosted model is
required** if you'd rather not run one:

| Tier | How it runs | Needs | Quality |
|------|-------------|-------|---------|
| **0 — none** | no extractor configured — new memories wait and stay searchable, and no canonical facts are written | nothing | none (single-writer cortex: `memory_fact_set` is your only writer) |
| **1 — agent-driven** | the **agent itself** is the gateway: the `/dream` judgment session (its manual-extraction branch fires only when no endpoint is configured or reachable) | the agent you already run | highest |
| **2 — shipped default** | daemon auto-sweep calls an OpenAI-compatible endpoint — the bundled sidecar out of the box, or any endpoint you point it at | nothing (sidecar) / one base-URL + key + model | high; free if local |

**Tier 1 — `/dream` (agent-driven).** Copy `examples/commands/dream.md` to
`.claude/commands/dream.md` in any project, then run `/dream`. The command
is a **judgment session**: the agent reads `memory_dream(action="status")`
— including the `deep_dream: {recommended, ...}` nudge — runs the
mechanical graph pass if the tick hasn't, and works the review queues
(link candidates, merge proposals, junk, store curation). Its manual
extraction branch (`pull` → extract → `memory_fact_set` → `commit`) fires
ONLY when no extractor endpoint is configured or reachable — on such
deployments the agent is the sole cortex writer. To run it on a cadence
instead of by hand, point a scheduled agent/cron job at the same prompt.

**Tier 0 — no extractor.** With no endpoint configured the cortex has no
automatic writer. No dream takes a memory: new ones wait, however many, and
the first dreams after you set an extractor up read them.
`memory_dream(action="run")` says what to set and still prunes outcome
signals, `/health` reports `"extractor": "none"`, and `pseudolife-mcp doctor`
treats it as your choice. Populate the cortex with deliberate
`memory_fact_set` calls, or configure tier 1 or 2.

Where an address is set and the rest is not (the endpoint has no model name,
or the extractor mode needs the other endpoint), a setting is missing. No
dream takes a memory then either, and the
[stall record](#when-dreaming-stalls), `doctor` and the Console name the
setting. The next dream after you fill it in in the Console runs. A restart is
needed only where the panel asks for one.

## Tier 2 — headless auto-sweep

Point the daemon at any OpenAI-compatible endpoint and it dreams on its
own — no agent, no manual trigger. For the Docker stack, set these in
`ops/.env` and recreate the daemon
([the steps](#upgrading-the-extractor--bigger-local-models)):

```dotenv
# e.g. Ollama on this computer. The daemon runs in a container, where
# localhost is the container and host.docker.internal is this computer.
# With Docker Engine on Linux, Ollama must also listen beyond 127.0.0.1
# (OLLAMA_HOST).
PSEUDOLIFE_DREAM_BASE_URL=http://host.docker.internal:11434/v1
PSEUDOLIFE_DREAM_MODEL=qwen2.5:7b
# Hosted endpoints (Haiku, OpenRouter, ...):
# PSEUDOLIFE_DREAM_API_KEY=sk-...
# Raise for a slow CPU or a big model (the stack sets 480):
# PSEUDOLIFE_DREAM_TIMEOUT_SECONDS=900
# The extractor's output budget:
# PSEUDOLIFE_DREAM_MAX_TOKENS=2048
```

The daemon runs a background sweep every
`memory.dream.sweep_interval_seconds`; each tick it checks the same
backlog+quiescence trigger and, if it fires, runs a dream with the
configured extractor. Under the single-writer cortex a *successful* pass
that finds no canonical facts (an empty `claims` list) writes no facts and
acknowledges the input batch. If the extractor is unavailable, refuses a
login or model, times out or returns an unrecognisable response envelope, the
memories stay **pending**. The next automatic attempt waits one sweep interval
(normally 10 minutes). The delay doubles on consecutive service failures up to one
hour. If the dream learns between two service failures that a memory was at
fault, the second failure restarts the delay at one interval (normally 10
minutes).
The sweep and SessionEnd share that pause even when new notes arrive.
A successful extraction, changed dream settings, a restart or a manual run
clears it. A manual run can try straight away. The stall notice gives the
earliest retry time. A sweep still needs a due backlog.

An answer is unreadable when it holds no list of claims: no text, prose, a
refusal (also one that quotes an empty list mid-sentence), or JSON of another
form. It counts against the memory only if the
same service, with the same model and settings, has read another memory since
the daemon started or the dream settings last changed. Until then the model
may be one that never answers in the asked form, so the dream marks nothing
as read and pauses as for a service failure. Each later attempt then asks
about a single memory, the newest first, so the attempt costs one call
however many memories wait. Once the model reads one, the dream goes on with
all of them. A refusal the daemon recognises
as an input length error always counts against the memory. After
three such failures on a lone memory the dream sets it aside and moves on.
It reports the count in `quarantined` and the memory IDs in
`quarantined_ids`. The notes remain searchable.

With several memories, the third input failure on the same batch triggers
a separate try for each note. An unexplained HTTP 400 or 500 also counts
towards this check. On its own, a note that gets this response stays
pending. With vLLM 0.19's HTTP 400 message about the prompt's token count,
a lone overlong note can wait for another note to arrive and then for up
to three more refusals on the same batch before the dream tries each note
separately. During these individual tries the dream keeps going past
unexplained refusals to reach later notes. A definite service failure
stops the check immediately.

If no note works, the whole batch stays pending. The automatic delay
also applies when these individual calls get unexplained refusals or
unreadable answers.
With the default batch of 40 notes this can mean 41 extraction calls
in one attempt, then a pause before the next attempt. If at least one
note works and the check finishes, the dream sets aside the notes that
failed their individual tries. This lets a readable note through even
when several earlier notes fail.

There is no regex fallback either way. The extractor timeout defaults to
**240s** in code; the Docker stack ships **480s**
(`PSEUDOLIFE_DREAM_TIMEOUT_SECONDS` in the compose file) because the
default E4B sidecar generates at ~12–15 tok/s on CPU, so a full
`PSEUDOLIFE_DREAM_MAX_TOKENS` generation runs ~150–170s — raise it further
for slower hardware. The same env vars also upgrade
`memory_dream(action="run")`. A local model keeps all text on-box; a hosted
endpoint does not.

Every extractor request the daemon builds carries `cache_prompt: false`
(`memory.dream.extractor_cache_prompt`, default `false`): llama-server's
prompt cache measurably changes extraction output once populated, and the
pin's cost — ~7s of shared-prefix prefill per call on the shipped sidecar
(`evals/results/sidecar-cache-latency-sidecar-cache-0809.json`) — is noise
for a background sweep. Set the knob to `null` to restore the server
default if your deployment prefers the latency; non-llama.cpp endpoints
ignore the field.

## What the extractor captures

The tier-2 prompt (`SYSTEM_PROMPT` in `rust/daemon/src/dream/prompts.rs`,
shared by the bundled sidecar and any endpoint you point the daemon at)
asks for four things and deliberately skips the rest — narrative,
opinions, meta-chat about the conversation, and values a later note already
superseded:

- **Durable current-state facts**, one slot per real fact.
- **Updates, landed on the slot the fact already had.** When several notes
  state or update the same fact, only the *current* value is emitted, under
  the same entity and attribute — so the cortex supersedes rather than
  accumulating near-duplicate slots.
- **The source's epistemic stance, kept.** A hedged or negated claim
  ("probably X", "no longer Y") lands with a `stance` marker on the fact
  (schema v29; the live v12-based prompt carries the v10 update-anchored
  stance rule) instead of
  hardening into a flat assertion — see
  [memory-model — how current is this fact?](memory-model.md#how-current-is-this-fact).
- **What a document prescribes.** When a note quotes or summarizes a spec,
  policy, protocol, runbook, or guide, its prescription is itself a durable
  fact, stored under the *document's* subject — and kept separate from what
  was actually done. Paste your deploy runbook, then mention a deploy that
  skipped a step, and you get two facts (the documented rule, and the
  incident), not one blurred into the other.
- **What the ASSISTANT said, labelled as the assistant's** (since
  2026-09-05). What the assistant asserted, described or recommended is
  extractable on the same terms as what you said — keyed to the *thing
  described*, never to "the assistant". A claim carries a `speaker` field
  **where the note makes the speaker knowable**: the extractor reads it off
  an explicit role marker (a leading `user:` / `assistant:`) when the note
  carries one, infers `assistant` only where the content is unmistakably
  the assistant's, and omits the field when unsure. Nothing in the daemon
  writes a role prefix — the dream sends your notes as they were stored,
  and the `[date] role: content` rendering is an eval-harness convention —
  so on a bank whose notes carry no marker many claims are simply
  unlabelled, which writes exactly as it did before 2026-09-05. An
  assistant-stated fact is written at the floor `assistant` provenance
  tier: it fills an empty slot, but parks as a contender against a value
  of any other origin rather than overwriting it
  (`memory.dream.assistant_claims`, default `contender`). Before this, a
  session whose answer lived entirely in an assistant turn consolidated
  with *zero* claims — see
  [Benchmarks](benchmarks.md#longmemeval-v2--agent-trajectories-and-procedures)
  and the "Assistant-stated facts" section of `evals/README.md`.

That document class is deliberate, and it is the reason the prompt names its
content classes rather than merely forbidding noise: an extraction prompt
that enumerates what to extract makes an obedient model **silently discard
whatever it doesn't name** — no error, no partial result, just a class of
knowledge that never reaches the cortex. It cost a whole benchmark category
to find (see [Benchmarks](benchmarks.md#longmemeval-v2--agent-trajectories-and-procedures)),
and it is worth remembering before narrowing this prompt further.

The Sonnet override prompt (`evals/prompts/sonnet_extractor_v5.md`, used
when you run the shim below) carries all four. A shim launched with
`--system-prompt-file` **replaces** the shipped prompt with that file —
keeping only the appended vocab, known-facts and members hints — so a
prompt change made in the daemon's prompt alone never reaches an install
whose primary extractor is the shim. v4 closed that gap on 2026-09-05: it is the v2 body
plus the same assistant-facts blocks the shipped prompt carries, composed by
`evals/gen_shim_prompt.py` from the daemon's own prompt
(`rust/daemon/src/dream/prompts.rs`; until 3 December 2026 from `dream.py`'s
constants, which carried the same text) so the two paths cannot drift in
what they ask for. Gated on the ladder `opus-5` rung, v2 vs
v4, two replicates per arm, and **re-gated** after the speaker rule was
rewritten the same day — v4 is generated from that constant, so the file
changed and the first verdict
(`evals/results/ladder-shimprompt-paired-verdict-threshold.json`) is
superseded by
`evals/results/ladder-shimprompt-rule2-paired-verdict-threshold.json`
(`gate: PASS`, `no_regression_gate: PASS`, gold 1.0 and stale 0.0 on both
replicates). v5 (2026-09-07) re-cuts the v2 body's two worked examples on
invented names — the same re-cut the daemon's shipped prompt took with the
v12 base — so the shim path no longer names a benchmark answer; gated the
same way, v4 vs v5
(`evals/results/ladder-shimv5-paired-verdict-threshold.json`: `gate: PASS`,
`no_regression_gate: PASS`, gold 1.0 and stale 0.0 on all four runs). v2
and v4 stay in the tree as the gates' pre arms; `sonnet_extractor_v3.md` is
an unrelated, never-adopted 2026-08-02 lineage.

Existing installs pick v5 up when the shim is restarted on the new file:
set `PSEUDOLIFE_CLAUDE_SHIM_PROMPT_FILE` in the shim's settings file
(`ops/.env` for an autostart that an installer made; the task and unit read it
at every start), then restart the shim. For an autostart
the native client registered, that is `systemctl --user restart` on Linux
and, on Windows, a rerun of the `pseudolife-mcp extractor-shim
install-autostart` command the first line of that file's shim block names
(a block an earlier native release wrote still names the Python runner's
command; rerun `install-autostart` once to rewrite it). For one the Python
runner registered, run `python ops/shim_autostart.py restart claude` — no
re-registration, once the task or unit
runs the runner (an install registered before 2026-09-29 still carries
the prompt file on its command line: `show claude` says so, `restart`
refuses until then — `--force` restarts from `ops/.env` anyway, and the
task's own values come back at the next logon — and one more run of the
autostart installer switches it; on Windows that older task was registered
from an elevated PowerShell, so if the installer reports that
Administrators own it, run the one elevated line it prints, then the
installer again in a normal window).
Rebuilding the daemon image alone does **not** reach the shim path.
`pseudolife-mcp update` restarts a native autostart onto a new shim
runtime by itself (configuration guide, "Extractor shims after a new
runtime"); a settings or prompt-file edit still needs the restart above.
The Codex shim passes no prompt file at all, so it already runs the shipped
prompt.

**Members hint** (`memory.dream.known_members_window`, since 2026-12-12).
The setting is a line budget, default `0` (off), and while it is 0 the
extractor's prompt is unchanged. Above 0 the prompt also lists the current
items of the lists (set-valued slots) nearest each batch, up to that many
lines (at most 120 lines, six lists and 30 items per list), so the
extractor can name a listed item exactly instead of rewording it into a
second item. A list shown in part is marked partial, and an item longer
than 120 characters, or one holding a line break or other control
character, is left out rather than cut. It has not been measured, so leave it at 0 until the release notes say
otherwise.

**Literal-faithfulness gate.** After extraction, every claim's digit-bearing
tokens (dates exempt — format variance makes digit matching unsafe there)
are checked against the pull's source notes: a fabricated number or
identifier is dropped and counted under the default
`memory.dream.literal_gate = "enforce"` (since 2026-08-02), or merely
counted under `"log"`. Under `"enforce"`, and only while the members hint
above is on (`memory.dream.known_members_window` above 0), one claim is
exempt: an add to a list (op `add`) that names a current item
of that same list exactly, case and surrounding spaces aside, because
confirming it writes nothing the list does not hold ("Switch 2" from a note
saying "I still play my Switch"). It only confirms: if the item was removed
in the meantime, nothing is written and the claim counts as dropped. The
confirm itself records no trace, so it never makes that note the list's
source. Each such confirm is counted as `literal_exempt_confirmed` in the
dream result (when not 0) and in the status's `last_run`. With the hint off
the claim is dropped like any other. A removal is never exempt, so "sold my
Pixel" with "Pixel 8" and "Pixel 9" listed removes neither.
The corpus is the whole batch's note union by default — derived sums and
cross-note values are measured false-drop classes under per-note gating.
The matcher normalizes the re-formattings extractors legitimately produce:
spelled numbers back digits ("three week" backs "3-week"), hyphenated
ranges and unit compounds gate per digit part ("1-3" ↔ "1 to 3",
"66-acre" ↔ "66 acres"), `N+` minimums match their base number, and
`~`-marked approximations are exempt like dates — classes triaged from the
at-scale firing probe (`evals/results/gate-firing-verdict.json`, where 15
of 17 batch-scope flags were normalization gaps, not fabrications).
The post-matcher re-probe left the survivors dominated by genuinely
unbacked literals — derived aggregates and imported world knowledge — at
1.3–1.7% of gateable claims, which is what made enforcement the default
(`evals/results/gate-firing-normfix-verdict.json`;
`literal-fidelity-verdict.json` has the original opt-in decision).
A companion prompt rule mandating verbatim literals was built, measured,
and **held** — it significantly degraded the KU cascade (same verdict
artifact).

## The CPU extractor sidecar (batteries-included default)

The stack runs a llama.cpp sidecar with a model of its own (the bespoke
Gemma 4 E4B extractor fine-tune, ~5.3 GB — multi-task since v3:
one adapter serves both the claims pass and the chronicle events pass —
see [the sidecar's model](#the-sidecars-model) for the lighter E2B), and
`ops/docker-compose.yml` starts it by
default and routes dream consolidation to it. It's internal-only (never
published to the host). Single-writer cortex relies on it: with no
extractor configured, the cortex is populated only by `memory_fact_set` and
`/health` reports `"extractor": "none"`. Reasoning models work too — the
extractor disables their `<think>` trace so they return structured output
instead of an empty budget. The `evals/` extractor-ladder benchmark is how
the default was chosen (even the smallest bake, Gemma 4 E2B, beats
naive-RAG at ~40× fewer tokens/query); see
[`evals/README.md`](../../evals/README.md).

The sidecar **unloads its model when idle**: after 5 minutes without a
request (llama-server `--sleep-idle-seconds`, tunable via
`PSEUDOLIFE_EXTRACTOR_SLEEP_IDLE_SECONDS` in `ops/.env`, `-1` = always
resident) the server frees the ~7 GB of weights and drops to a few hundred
MB. This matters most on shim installs where the sidecar is only the
*fallback* dreamer and would otherwise hold that memory around the clock
against a rare failure path. Waking is transparent and needs no operator:
`/health` keeps answering while asleep, and the next dream call simply
blocks while the model reloads (seconds on an SSD) — comfortably inside
`PSEUDOLIFE_DREAM_TIMEOUT_SECONDS`, so an unattended sweep that falls back
mid-run waits instead of failing. The first fallback dream after a long
idle is a little slower; nothing else changes.

## Upgrading the extractor — bigger local models

The ladder and LongMemEval figures below are historical measurements from the Python engine.

If you have a GPU (or a beefier box on your LAN), any OpenAI-compatible
server can replace the sidecar — the ladder measured a Qwen3.6-27B on a
single RTX 4090 at the ladder ceiling (gold 1.0 / stale-leak 0.0) while
extracting ~5× faster than the CPU sidecar — a bar the shipped bakes now
also clear, so the ladder no longer separates them; the separation is in
the LongMemEval numbers below. The win is speed, not recall: in the
replicated LongMemEval-KU comparison
([`evals/README.md`](../../evals/README.md), 2026-07-18) the bundled
fine-tune outscores the generic 27B class end-to-end (hybrid 0.762 ± 0.027
vs the 27B ceiling's 0.710 ± 0.019 — a same-stack comparison on the
since-retired TurboQuant server; point estimates from separate runs, not a
paired test, and not comparable to the ceiling's re-based 0.731), so point
at a bigger *generic* model for faster
dreams, not better answers. Two ways to switch:

*From the Console (no restart, unless a provider key is set):* the **Extractor** group in the Cortex
Console's Settings view edits the endpoint, model, timeout, and token budget.
A saved change counts from the next dream; one that is already running
finishes with the settings it started with, and so does a judge. (The
**Dream** and **Deep dream** groups work the same way; [which other settings
need a restart](configuration.md#connection--deployment-env-vars) is in the
configuration guide.)

While the group's "Settings source" is `env`, the default, a
`PSEUDOLIFE_DREAM_*` variable that is set wins over the panel's value, and the
Docker stack always sets the endpoint, model, timeout, token budget and mode.
To use the panel's values, set the source to `config` and, in the same save,
fill in everything you rely on, because `config` ignores those variables: the
endpoint URL and the model, the fallback URL and model if you use a fallback,
and the timeout (240 seconds unless you set it; the Docker stack uses 480 for
the bundled CPU extractor). Do not leave the endpoint or the model empty:
without an extractor, no dream runs and new memories wait.

The API keys (primary and fallback) are not on the panel either way: each
comes from its env variable, else from `memory.dream.extractor_api_key` /
`memory.dream.fallback_api_key` in the daemon's config file. The daemon reads
its keys only when it starts, so while one is set, also a judge's, the panel
marks all settings of the three groups and the Dreamer card "restart required"
and a change there waits for a restart. If the new address has another key, or
none, change the key first, then recreate the container (the command is under
*Via env* below): one that is only started again keeps the key it was created
with. Where a stack manager runs the daemon, redeploy the stack there instead,
and change the key there first if the new address needs it.

The *model alone* needs no source flip: the **Dreamer** card at the top of the
same view writes a model-only override
(`memory.dream.extractor_model_override`) that wins over both owners while the
endpoint wiring keeps its owner. Without a provider key it needs no restart
either.

The optional `llm` driver of `memory_recall` (Recall group, off by default)
asks the dreams' primary extractor, with the same address, model and key, the
Dreamer card's model included. It never asks the fallback. While the primary
does not answer, and always in extractor mode `fallback`, `memory_recall`
returns only what its first search finds, with `low_confidence: true` and no
entities or connections. The default driver, `mechanical`, needs no model.

*Via env:* for the Docker stack, set the override in `ops/.env` (the
compose file interpolates it into the daemon) and recreate the daemon
(`pseudolife-mcp update --reinstall --daemon-only --tag <the running version>`
on a release install; a checkout deploy reruns `ops/update.sh` or
`ops/update.ps1`). An API key set in `ops/.env` is the one the daemon gets,
even if the shell you run this in exports another. An address exported with that
other key then goes unused too. Without one in the file, the address in the
Compose files (the bundled extractor, unless you changed them; none for the
fallback) or else in the daemon's settings counts, so put the address that your
key belongs to in the file as well. Any other exported variable can still win
over the file, and with a plain `docker compose` every one does, keys included:
unset them in that shell first.

```dotenv
# ops/.env — point dream consolidation at a local model server.
# From inside the container the host machine is host.docker.internal, NOT
# localhost (works on Linux too via the extra_hosts entry shipped in
# ops/docker-compose.yml).
PSEUDOLIFE_DREAM_BASE_URL=http://host.docker.internal:1234/v1
PSEUDOLIFE_DREAM_MODEL=qwen3.6-27b
```

Per-runtime defaults (all serve the same `/v1/chat/completions` shape):

| Runtime | Typical base URL (from the container) | `PSEUDOLIFE_DREAM_MODEL` |
|---------|----------------------------------------|--------------------------|
| **LM Studio** | `http://host.docker.internal:1234/v1` | the model's API identifier shown in LM Studio's server tab |
| **Ollama** | `http://host.docker.internal:11434/v1` | the tag, e.g. `qwen2.5:14b` |
| **llama.cpp** (`llama-server`) | `http://host.docker.internal:8080/v1` | anything (single-model server ignores it) |
| **vLLM** | `http://host.docker.internal:8000/v1` | the `--served-model-name` |
| LAN box | `http://192.168.x.x:PORT/v1` | per the runtime above |

The unused sidecar can be stopped (`docker compose -f ops/docker-compose.yml
stop pseudolife-extractor`) or left running as a fallback to switch back to.
A local or LAN model keeps all memory text on your network; the same
env triple pointed at a hosted endpoint does not.

## The sidecar's model

The default is the bespoke
[Pseudolife extractor fine-tune](https://huggingface.co/Pseudogiant-xr/pseudolife-extractor-gemma-4-e4b)
(Gemma 4 E4B QLoRA — v3 is multi-task, claims + dated events;
the v2 claims-only GGUF stays published on the same repo for rollback).
The sidecar downloads it once, checks its SHA-256 and keeps it in the Docker
volume `pseudolife-mcp_pseudolife_extractor_model`. A download that stops goes
on where it was. If the volume is gone, the next start downloads the model
again and the container's log says so (`docker logs pseudolife-mcp-extractor`);
notes are kept meanwhile, and dreams wait.

**Another model.** Put both lines into `ops/.env` and rerun the installer (or
recreate the `pseudolife-extractor` service). This is the lighter
**Gemma 4 E2B QAT** (2.4 GB, also ladder-verified), for constrained machines:

```
PSEUDOLIFE_EXTRACTOR_MODEL_URL=https://huggingface.co/unsloth/gemma-4-E2B-it-qat-GGUF/resolve/66a399f68ddd113b06dff02fca9523e55465d11d/gemma-4-E2B-it-qat-UD-Q4_K_XL.gguf
PSEUDOLIFE_EXTRACTOR_MODEL_SHA256=e531007218dfab990486a5de7676a6932d6ea8dea233d1f698d7c21cf8a16889
```

The earlier model's file stays in the volume, which makes switching back quick.
Or mount a GGUF file of your own over `/models/extractor.gguf` in a
machine-local `ops/docker-compose.override.yml` (gitignored; example in the
compose file): it is used as it is, and nothing is downloaded.

**From a release up to 0.35.0**, whose image was built on your computer with
the model inside: `pseudolife-mcp update` and the installer move the model into
the volume. They copy it out of the old image instead of downloading it again,
start the sidecar on the new image, ask it for one real extraction, and only
then remove the old image. The old sidecar works on until the new one starts.
Docker's build cache may still hold 10 GB or more from building the old image,
so the disk space comes back only when you clear it with
`docker builder prune -a`. Pseudolife leaves that to you, because Docker does
not say whose a cache entry is, and the command clears this computer's whole
unused build cache, also what other projects left there.

An image from a release up to 0.12.0 holds an earlier model; there the current
one is downloaded. Nothing moves, and the run says why, when the disk has no
room for a second copy (7.3 GB free), when the new sidecar does not answer (the
old one is started again), or when the image holds any other model, such as one
of your own. A `build:` for `pseudolife-extractor` in your override file keeps
working while the image it built is there.

**An image of your own.** For another model alone use the two lines above. To
run a recipe of your own, give the image a name beside the `build:`
(`image: my-extractor:1`), or name a finished one with `image:`. The Compose
file sets an `entrypoint:` for this service that starts `/app/llama-server`, as
the llama.cpp image has it. An image that starts in another way needs its own
`entrypoint:` in your override file too, or it does not start.

If another model cannot be downloaded while a sidecar works, that sidecar
stays as it is and the run says so. Once it runs on the new image, the installer
also stops there, before it starts or replaces anything.

## Extractor modes and dreamer models

The one-shot installers take the extractor as a mode
(`ops/install.sh --extractor <mode>`, `ops\install.ps1 -Extractor <mode>`);
re-running with another mode switches it.

<!-- >>> extractor catalogue: mode table >>> -->
| Mode | Primary extractor | Bundled sidecar |
|---|---|---|
| `sidecar` | the bundled CPU sidecar | downloaded and run |
| `claude-only` | a Claude model through the Claude CLI shim (Max plan) | not installed |
| `claude-fallback` | a Claude model through the Claude CLI shim (Max plan) | automatic fallback |
| `openai-only` | a GPT model through the Codex CLI shim (ChatGPT plan) | not installed |
| `openai-fallback` | a GPT model through the Codex CLI shim (ChatGPT plan) | automatic fallback |
| `endpoint` | any OpenAI-compatible server you name | not installed |
| `endpoint-fallback` | any OpenAI-compatible server you name | automatic fallback |
<!-- <<< extractor catalogue: mode table <<< -->

What each choice costs:

- **The sidecar** is a local CPU model: it takes 6.5 GB of disk
  ([What it takes on disk](install-and-move.md#what-it-takes-on-disk)), and
  it needs the memory for a local model
  ([memory](install-and-move.md#daemon-engine)). It keeps every note on the
  machine and needs no plan.
- **An `-only` mode** downloads no sidecar. Its dreams pause
  while the CLI shim or the endpoint is down.
- **A `-fallback` mode** installs the sidecar too and falls back to it.

The earlier mode names `sonnet-*` and `codex-*` still work as deprecated
spellings.

The endpoint modes take the server's base URL and one of its model names:
`--extractor endpoint --extractor-url http://127.0.0.1:1234/v1 --model
<name>` (Windows: `-ExtractorUrl`). The installer checks that
`<url>/models` answers (a server that lists no models, or wants a key, is
warned about, not refused), writes `PSEUDOLIFE_DREAM_BASE_URL` and
`PSEUDOLIFE_DREAM_MODEL` into its managed block of `ops/.env`, and writes a
server on this machine's loopback as `host.docker.internal`, the name the
daemon's container is given for this machine. Docker Desktop routes it to
this machine's loopback; Linux Docker Engine routes it to the docker bridge,
so there a server listening only on `127.0.0.1` is out of the container's
reach: bind it to the bridge address or all interfaces (`OLLAMA_HOST`,
`llama-server --host`, LM Studio's "Serve on Local Network"). Once the stack
is up the installer asks the server from inside the daemon container and
warns, marking the extractor endpoint `[!]` in its summary, when it cannot
reach it. A key the server needs goes in `PSEUDOLIFE_DREAM_API_KEY` by hand,
outside the managed block; the installer never takes one on its command
line. When you name another server, change or remove its key too. A model id
or URL is held to letters, digits and `. _ : / @ + -`, and
a URL carrying `user:password@` is refused.

The names used until 2026-09-28, `sonnet-only`, `sonnet-fallback`,
`codex-only` and `codex-fallback`, are still accepted as deprecated
spellings of `claude-only`, `claude-fallback`, `openai-only` and
`openai-fallback`.

The CLI shim modes offer these dreamer models (`--model`, or the installer's
menu):

<!-- >>> extractor catalogue: models >>> -->
- Claude:
  - `claude-opus-5-6`: the default since 2026-12-23, run at high reasoning effort.
    Not yet measured on the extraction ladder.
  - `claude-opus-5-5`: the previous default, from 2026-09-29 until 2026-12-23.
    It clears the extraction-ladder gate with no regression against Opus 5
    (`evals/results/ladder-opus55-paired-verdict-threshold.json`,
    2026-09-28).
  - `claude-opus-5`: an earlier default, until 2026-09-29. The 2026-08-02 judged
    comparison that chose Opus over Sonnet (best measured extraction quality) ran on it
    (`evals/results/dreamer-choice-verdict.json`).
  - `claude-sonnet-5-5`: the previous Sonnet.
  - `claude-sonnet-5`: an earlier Sonnet.
  - `claude-haiku-5-5`: fastest, lightest on plan usage.
  - `claude-haiku-4-5`: the earlier Haiku.
  - `claude-fable-5-1`: the previous Fable.
  - `claude-fable-5`: an earlier Fable.
  - `claude-sonnet-5-6`: balanced, extraction unmeasured.
  - `claude-fable-5-2`: the most capable tier, extraction unmeasured.
- OpenAI:
  - `gpt-6.1-terra`: the default since 2026-12-23, GPT-6.1 fast and efficient.
  - `gpt-5.6-luna`: GPT-5.6 fastest, lightest on plan usage.
  - `gpt-6-sol`: GPT-6 for everyday work.
  - `gpt-6-luna`: GPT-6 fastest, lightest.
  - `gpt-6.1-sol`: GPT-6.1 for everyday work.
  - `gpt-6.2-sol`: GPT-6.2 for everyday work.
  - `gpt-6.3-astra`: GPT-6.3 most capable tier.
<!-- <<< extractor catalogue: models <<< -->

Both defaults moved on 2026-12-23 without a paired ladder run, the gate
`claude-opus-5-5` passed before it became the default: `claude-opus-5-6`
by the maintainer's choice, `gpt-6.1-terra` because OpenAI retires
`gpt-5.6-terra` from Codex that day and names it as the replacement. Their
ladder runs are pending. No paired ladder run has measured any of the
OpenAI models' extraction: GPT-5.6 Terra and Luna have only historical
single-run ceiling probes (see
[OpenAI primary](#openai-primary--the-codex-cli-shim)), and the other ids
no extraction run at all. The GPT-6 ids were accepted by the Codex CLI on
2026-09-29, `gpt-6.1-sol` on 2026-11-08 (Codex CLI 0.165.0), and
`gpt-6.2-sol`, `gpt-6.1-terra` and `gpt-6.3-astra` on 2026-12-23 (Codex CLI
0.179.0). No ladder run has measured `claude-opus-5-6`, `claude-sonnet-5-6`
or `claude-fable-5-2` either; the Claude CLI accepted them on 2026-12-23
(Claude Code 2.1.355).

**Retired models.** OpenAI retires `gpt-5.6-terra` and `gpt-5.6-sol` from
Codex on 23 December 2026 at 20:00 UTC. `gpt-6.1-terra` and `gpt-6.2-sol`
serve in their place wherever one is still set (`--model`, `ops/.env`, the
systemd unit or scheduled task that reads it, the Console's override, a
judge's model). `pseudolife-mcp update` on the machine that runs the daemon
is all Pseudolife needs: no setting to edit and no shim to restart, except
where an API key is set (below). OpenAI asks for Codex CLI 0.159.0 or later
for `gpt-6.1-terra`; if it refuses the installed CLI a model, the dream-stall
line says so and names the update. If the line stays after the update, the
shim may [still run the old CLI](#after-an-update-of-the-codex-cli).

- The Codex CLI shim of this release serves the successor itself.
- A shim from an earlier release may keep running, whatever started it: its
  autostart, one under your own `--name`, the Python runner, or you by hand.
  The daemon recognises it by its `/models` list and asks it for the
  successor by name, also when the Console still holds another provider's
  model name, which such a shim answers with its own. In the
  `openai-fallback` mode such a shim's `/health` still tests the retired
  model, so the daemon asks the successor for one short reply before it
  would turn to the fallback.

When a retired model is the primary extractor's, the dream status
(`primary_model_note`, shown on the Console's **Dreamer** card) names both
models and the date; this release's shim also says it in `/health` (`note`)
and in its log at start. A model of the same name on a server of your own is
that server's and is left alone.

*With an API key set.* The daemon asks an endpoint with a key for exactly the
model that is set and does not look for an older shim there. This matters only
for a shim from an earlier release that keeps running. When dreams stall and
such a shim may be the cause, the [dream-stall line](#when-dreaming-stalls)
and `pseudolife-mcp doctor` name the key setting and the successor models.

- A Codex CLI shim needs no key. Take one left from an earlier endpoint out
  wherever it is set for the shim: for the primary `PSEUDOLIFE_DREAM_API_KEY`
  in the env file of your stack or `memory.dream.extractor_api_key` in the
  daemon's config file, for the fallback `PSEUDOLIFE_DREAM_FALLBACK_API_KEY`
  or `memory.dream.fallback_api_key`, for a judge with a URL of its own
  `PSEUDOLIFE_JUDGE_API_KEY`, `PSEUDOLIFE_JUDGE_SECOND_API_KEY` or
  `PSEUDOLIFE_JUDGE_THIRD_API_KEY`. Do it before the update. After it,
  recreate the daemon (the command is under *Via env* above), because it
  keeps the key it was started with.
- Where a gateway in front of the shim asks for the key, keep it and set the
  successor by name, which an older shim runs as named: `gpt-6.1-terra` in
  place of `gpt-5.6-terra`, `gpt-6.2-sol` in place of `gpt-5.6-sol`. The
  primary's model is on the Console's **Dreamer** card, a judge's under
  `memory.deep_dream`. In the `openai-fallback` mode the daemon's health
  check carries the key too, and dreams stay on the fallback while the
  shim's `/health` fails.

These lists are the menu, not a gate: a CLI shim mode takes a model id it
does not list, says so in one line, and passes it to the shim unchanged, so
a new release is usable the day it ships. The id must still be the mode's
family (`claude-*` for the claude modes, `gpt-*` or `codex-*` for the openai
modes), since a shim honours only its own family per request. An endpoint mode takes whatever
model name its server serves. `tests/test_extractor_model_lists.py` keeps
these lists, and the default, the same in both installers, the shims'
autostart scripts, this guide and the Console.

## Claude primary with local fallback

With a Claude Max plan, the dream pass can use a Claude model as its primary
extractor and keep the bundled local sidecar as an automatic fallback. The
installer does all of this in one go —
`ops/install.sh --extractor claude-fallback` (or `claude-only` to skip the
sidecar entirely; `ops\install.ps1 -Extractor ...` on Windows). The manual
steps are below.

Each extraction is one `claude -p` call kept apart from your own Claude Code
setup. The shim passes `--safe-mode`, so none of your own hooks, installed
plugins (the Pseudolife plugin's own included), `CLAUDE.md` files or skills
load into it, and `--no-session-persistence`, so the calls leave no session
transcripts; MCP servers and tools are off too. Settings an administrator
manages (policy settings and the hooks of organisation-managed plugins)
still apply, as Claude Code's safe mode keeps them. Sign-in works as usual: your
subscription login, `ANTHROPIC_API_KEY` or an `apiKeyHelper` in your
settings. A Claude CLI too old to know one of those flags still serves: the
shim drops the flag the CLI refused, logs one line saying what that costs,
and offers it again every health interval (`--health-ttl`, 5 minutes by
default), so `claude update` restores it without a restart.

The shim also runs each call with prompt caching off
(`DISABLE_PROMPT_CACHING=1`). Every extraction prompt ends in its own batch
of notes and known facts, so a cached prompt is almost never read back, and
on a Claude subscription the CLI writes each one at the one-hour cache rate,
twice the price of plain input. Five measured claims calls cost $0.165
with caching off against $0.243 with the default cache, and returned the
same kind of replies
(`evals/results/extractor-shim-prompt-cache-20261207.json`). Those are the
CLI's own API-price figures; how a subscription's usage limits weigh cache
writes was not measured. A Claude CLI that does not know the variable
ignores it and caches as before.

**Whom both CLI shims answer.** They answer programs: the daemon, under
whatever address you configured, and command-line tools such as `curl`. They
refuse browsers and web pages with HTTP 403, so look at `/health` with
`curl`. A client that sends an `Accept-Language` header, or any
`Accept-Encoding` other than plain `gzip`, as many HTTP libraries do, must
reach the shim by an IP address, `localhost` or the name in the shim's
`--host`; under any other name it gets HTTP 421 with that advice. The daemon
sends neither header, so it needs no change. The shim asks for no password,
so other accounts on the computer and other containers on the Docker bridge
can call it too. It passes the system prompt to the CLI in a temporary file
only your account can read, and keeps its log to your account as well.

1. Register the CLI shim to start automatically. This requires a logged-in
   `claude` CLI. On a machine without Python, both scripts below register
   through the installed native client (`pseudolife-mcp extractor-shim
   install-autostart claude`, as the installers do). Where Python is on
   `PATH` they keep the Python runner (`evals/claude_shim.py`) and print the
   `--native` / `-NativeExe` command that registers the native client
   instead.

   - **Windows:** `ops\install-shim-autostart.ps1` (Task Scheduler, at your
     logon, `127.0.0.1:8082`).
     - Run it from a normal PowerShell 7 window, no elevation: the task is
       registered for your user only, with a limited token, which Windows
       lets an unelevated user register, replace and remove.
     - A task of that name registered earlier from an elevated PowerShell
       is owned by Administrators and cannot be changed from a normal
       window, so the script refuses before it changes anything and prints
       the one command that removes it. Run that once in a PowerShell
       opened with Run as administrator from the Start menu, never from a
       terminal inside Claude Desktop or another Store-packaged app, or that
       app's next update fails to launch until a reboot — see
       [anthropics/claude-code#61635](https://github.com/anthropics/claude-code/issues/61635).
     - `-Model` picks the served default: `claude-opus-5-6`, run at high
       effort, since 2026-12-23 (not yet measured on the extraction ladder).
       `claude-opus-5-5` was the default from 2026-09-29, when it cleared the
       paired extraction-ladder gate against `claude-opus-5`, the default the
       2026-08-02 dreamer comparison chose.
       The one-shot installer prompts for this choice on Claude-shim
       installs.
     - Re-running the installer replaces a shim already serving the port:
       it stops that process tree first, then waits (`-StartupTimeoutSec`,
       default 90 s) for the new task instance to bind and echoes its
       startup log lines — and fails, rather than reporting success, if no
       listener appears.
   - **Linux:** `ops/install-shim-autostart.sh` (systemd `--user` unit, same
     `--model` choice). It binds the docker bridge IP so the daemon
     container can reach it: `host-gateway` routes container→host traffic
     to the bridge, where a loopback bind is invisible. The native
     registration binds loopback on a host without a `docker0` bridge.

   The shim also honors a concrete `claude-*` model named per request, so
   the Console's **Dreamer** card switches the dreamer for the next dream
   (one that is running keeps its model; [with a provider
   key](#upgrading-the-extractor--bigger-local-models) after a restart) — one click
   between `claude-opus-5-6` / `claude-opus-5-5` / `claude-opus-5` /
   `claude-sonnet-5-5` / `claude-sonnet-5` / `claude-haiku-5-5` /
   `claude-haiku-4-5` / `claude-fable-5-1` / `claude-fable-5` /
   `claude-sonnet-5-6` / `claude-fable-5-2` (or any `claude-*` name typed in),
   no shim restart and no settings-source flip; alias names like the compose
   default `extractor` keep the launch model.

   How the autostart runs the shim:

   - **Choosing the runner.** With neither `--native` nor `--python`
     (`-NativeExe` / `-PythonExe`), the scripts register through the
     installed native client when no Python is on `PATH`, and otherwise
     keep the Python runner and print the command that switches to the
     native one.
   - **Native client.** The task or unit runs
     `pseudolife-mcp extractor-shim claude --env-file <checkout>/ops/.env`,
     which reads its settings from `ops/.env` at every start; rerun the
     script with new flags to change them.
   - **Python runner.** Both scripts register
     `python ops/shim_autostart.py run claude` and nothing else: the model,
     prompt file, port, host, CLI path, interpreter and log file are read
     from `ops/.env` (`PSEUDOLIFE_CLAUDE_SHIM_MODEL`, `…_PROMPT_FILE`,
     `…_PORT`, `…_HOST`, `…_CLI`, `…_PYTHON`, `…_LOG`, in a block the
     installers write from their flags) at every start.
     - To change any of them later, edit that line and run
       `python ops/shim_autostart.py restart claude` — the task is
       registered only once.
     - On Windows `restart` stops every `claude_shim.py` on that port that
       your account may stop, by its command line, and starts the shim
       itself (the task still starts it at logon), while the installer
       stops only the shim the runner recorded and refuses when anything
       else holds the port; on Linux it is `systemctl --user restart`. Run
       the Windows restart from a plain terminal: the shim starts with that
       shell's environment (a Claude Code session's own `CLAUDE_CODE_*`
       variables are dropped, the rest is passed through).
     - `python ops/shim_autostart.py show claude` prints what the next
       start would run, and warns when the registered task or unit predates
       the runner and still carries the values on its command line (re-run
       the installer once to switch it; if it reports that Administrators
       own the task, run the one elevated line it prints first).
     - The shims import only the standard library, so the unit (or task)
       runs `--python <interpreter>` (Windows: `-PythonExe`), else the
       `python3`, then `python` (Windows: `python`, then `py -3`) on
       `PATH`, made absolute. The scripts check it runs and is Python 3.10
       or newer before anything is written, print the choice, and refuse
       rather than register a unit that cannot start: a bare `python3` once
       registered a unit that exited 1 in a restart loop on a Docker-tier
       Debian 13 host (2026-09-29).
   - **The Codex shim** is the same with `codex` and
     `PSEUDOLIFE_CODEX_SHIM_*` (`…_HEALTH_TTL` instead of a prompt file).
   - **CLI lookup.** When no `…_CLI` is set the shim's own lookup applies
     (`PSEUDOLIFE_SHIM_CLAUDE_CLI` / `PSEUDOLIFE_SHIM_CODEX_CLI`, then the
     bare `claude` / `codex`). The native shim looks a bare name up only in
     `PATH`'s absolute directories (on Windows, Codex also in its own
     install folder), never the working folder or the `--repo` checkout,
     and on Linux and macOS skips a file without its execute bit; pass
     `--cli` with a full path to name another.

   The one-shot installers register the autostart after their own shim
   install, and when a mode switch removes the other family's autostart
   they say which unit and why.
2. Set in `ops/.env` (both vars must flip together — pointing only one at
   the shim leaves dreams silently on the sidecar):

   ```dotenv
   PSEUDOLIFE_DREAM_BASE_URL=http://host.docker.internal:8082/v1
   PSEUDOLIFE_DREAM_MODEL=extractor
   PSEUDOLIFE_DREAM_FALLBACK_BASE_URL=http://pseudolife-extractor:8081/v1
   PSEUDOLIFE_DREAM_FALLBACK_MODEL=extractor
   PSEUDOLIFE_DREAM_EXTRACTOR_MODE=auto
   ```

   `PSEUDOLIFE_DREAM_EXTRACTOR_MODE` also takes `primary` / `fallback` to
   force a side. While the "Settings source" of the Console's Extractor panel
   is `env`, the default, this variable wins. With `config` the panel's mode
   counts, from the next dream on (after a restart while a provider key is
   set), and the endpoints it uses have to be filled in there too.
3. Recreate the daemon (`pseudolife-mcp update --reinstall --daemon-only
   --tag <the running version>` on a release install; `ops/update.ps1` /
   `ops/update.sh` from a checkout), then **verify**:
   `memory_dream(action="status")` should show `fallback_url` populated
   and, with the shim up, `primary_healthy: true`; after the next dream,
   `last_dream_extractor.which` should read `primary` against the `:8082`
   URL. The daemon does not check these settings at startup, so this
   status check is how a half-configuration shows. When the fallback's
   host does not resolve from the daemon, `fallback_warning` is a fixed
   sentence saying so, with what the mode does with it and the fix (the
   URL itself is in `fallback_url`), and the daemon logs one line the
   first time a dream skips such a fallback.

When the shim is unreachable or the CLI is logged out, dreams automatically
use the fallback; the Console's Observatory shows which extractor is
active. Leave `PSEUDOLIFE_DREAM_FALLBACK_BASE_URL` unset to keep the
existing single-extractor behavior.

**API keys are per endpoint.** `PSEUDOLIFE_DREAM_API_KEY` authenticates the
primary only and is never sent to the fallback. The fallback sends its own
key, `PSEUDOLIFE_DREAM_FALLBACK_API_KEY`, or none at all — right for the
bundled sidecar and both CLI shims, none of which checks one, so the pairs on
this page set neither. When you point an endpoint at another server, in the
environment or in the Console's Extractor panel, change or remove its key
too, before the restart that a change waits for while a key is set. A
fallback that needs the primary's credential, such
as a second model on the same hosted provider, needs the key set again under
the fallback name.

**Redirects are refused.** The primary and the fallback never follow an
HTTP redirect, so a key cannot be forwarded to a host you did not
configure. A redirect fails the call with `redirect to <url> refused --
configure the final URL directly`: set `PSEUDOLIFE_DREAM_BASE_URL` and
`PSEUDOLIFE_DREAM_FALLBACK_BASE_URL` to the endpoint's final URL (for
example `https` rather than an `http` address that redirects to it).

## OpenAI primary — the Codex CLI shim

The same pattern works on an OpenAI subscription: the Codex CLI shim
(`pseudolife-mcp extractor-shim codex`, which the installers register;
`evals/codex_shim.py` is its Python runner in a checkout) is the
ChatGPT-plan twin of the Claude shim. It wraps headless `codex exec`
(the signed-in Codex CLI's included usage — no API key) as an
OpenAI-compatible endpoint on `127.0.0.1:8086`, serving `gpt-6.1-terra` by
default. The one-shot installer wires the whole mode:

```bash
ops/install.sh --extractor openai-fallback     # or openai-only; Windows: ops\install.ps1 -Extractor openai-fallback
```

The installer does three things:

1. It prompts for the GPT dreamer (GPT-6.1 Terra / Sol, GPT-5.6 Luna,
   GPT-6 Sol / Luna, GPT-6.2 Sol, GPT-6.3 Astra).
2. It registers the shim to start automatically:
   - Windows: `ops/install-codex-shim-autostart.ps1` — Task Scheduler, a
     normal pwsh window, a task for your user only, and the same note as the
     Claude shim above for a task registered earlier from an elevated
     PowerShell.
   - Linux: `ops/install-codex-shim-autostart.sh` — systemd `--user`,
     docker-bridge bind.

   Both register through the native client or, with the Python runner, pick
   and verify the unit's interpreter exactly as the Claude shim's autostart
   does, `--python` / `-PythonExe` naming one.
3. It writes the env triple for you.

With the Python runner, like the Claude shim's installer, the Windows Codex
installer stops the shim its runner recorded before it starts the new task,
refuses when anything else holds the port, and waits for a `codex_shim.py`
to listen before it reports success, so a re-run with new flags restarts the
shim on them.

The autostart raises the shim's health-probe interval to 1800 s
(`--health-ttl`) because every `/health` refresh is a real CLI call —
metered spend on a free ChatGPT tier; a stale-ok window only costs one
failed primary attempt before the dream falls back. To run it by hand
instead:

```bash
pseudolife-mcp extractor-shim codex --repo .    # --model gpt-5.6-luna / gpt-6-sol / gpt-6-luna / gpt-6.1-sol / gpt-6.2-sol / gpt-6.3-astra to change the default
```

Then point the env triple at it exactly as in step 2 above, with
`PSEUDOLIFE_DREAM_BASE_URL=http://host.docker.internal:8086/v1` (and, on
Linux, the same docker-bridge bind note as the Claude shim — pass `--host`
accordingly).

Either way the shim honours a concrete `gpt-*` or `codex-*` name per
request, so the Console's **Dreamer** card switches between `gpt-6.1-terra` /
`gpt-5.6-luna` / `gpt-6-sol` / `gpt-6-luna` / `gpt-6.1-sol` /
`gpt-6.2-sol` / `gpt-6.3-astra` live, from the next dream on
(with a provider key after a restart), exactly like the Claude presets.

Extraction quality: the `terra` and `luna` ladder rungs
(`evals/_python_ladder_sweep.py --rung terra` / `--rung luna` on the frozen
Python ladder, since deleted; first measured 2026-09-01) score GPT-5.6 Terra
and Luna at parity with the Claude ceiling rungs on the extraction bench —
see the ceiling-probe table in `evals/README.md` for the numbers and the
single-run caveats. Those are single-run probes, not the paired gate that
chose `claude-opus-5-5`, and no other OpenAI model's extraction has been
measured, the default `gpt-6.1-terra` included. (The shim is also live-verified — smoke-tested
2026-08-31 against codex-cli 0.151.0-alpha on a free ChatGPT tier: health
warm-up, a production-prompt extraction, and a per-request model switch all
pass.)

No shim is required for any endpoint that already speaks
`/v1/chat/completions`: a hosted OpenAI API key or any local runtime works
directly via the env triple in the previous sections.

### After an update of the Codex CLI

The shim looks for the Codex CLI once, when it starts, and keeps that path. An
update that replaces the program in place needs nothing more. When the update
put it in another folder, start the shim again; an autostart does that when
you restart the computer and sign in. At its start the shim takes the first of
these:

1. the path it was given: `--cli`, then `PSEUDOLIFE_CODEX_SHIM_CLI` in its
   settings file (`ops/.env` for an autostart that an installer made), then
   `PSEUDOLIFE_SHIM_CODEX_CLI` in its environment. A Linux autostart writes the
   path into the settings file. If the CLI has moved since, correct it there:
   the shim does not start while the path names a missing program;
2. a `codex` on `PATH`, even when a newer one is installed elsewhere;
3. on Windows, the newest `codex.exe` under
   `%LOCALAPPDATA%\OpenAI\Codex\bin\`, where the official installer puts each
   version in a folder of its own.

## Reasoning effort — the dreamer's thinking budget

The Claude CLI shim runs its default model, `claude-opus-5-6`, at `high`
effort when nothing else was chosen (since 2026-12-23). For every other
model neither CLI shim sets a reasoning effort: the Claude shim runs
at the `claude` CLI's per-model default, and the Codex shim runs each call
with `--ignore-user-config` (so a `model_reasoning_effort` in the host's
`~/.codex/config.toml` does not apply) at the `codex` CLI's per-model
default, so what the dreamer spends there is decided outside this repo. To
pin the effort for whichever model serves, set
`memory.dream.extractor_reasoning_effort` (Console → Extractor panel, or
the **Effort** row on the Dreamer card; no restart unless a provider key is
set). A set value rides every primary
extractor request as `reasoning_effort`:

- the Claude CLI shim maps it to `claude --effort`
  (`low`/`medium`/`high`/`xhigh`/`max`),
- the Codex CLI shim maps it to `-c model_reasoning_effort=`
  (`minimal`/`low`/`medium`/`high`/`xhigh`),
- OpenAI-compatible servers read the field natively; most local runtimes
  ignore the unknown field, though a hosted API may reject an unsupported
  value with a clear 400 — the failure is loud, never silent.

Empty (the default) means the field is never sent, and the shim decides as
above. The fallback sidecar never receives it, same rule as the
model-only override. Both shims also take a `--reasoning-effort` launch
flag for a pinned default without touching daemon config. A native
autostart also reads it from its settings file
(`PSEUDOLIFE_CLAUDE_SHIM_REASONING_EFFORT` or
`PSEUDOLIFE_CODEX_SHIM_REASONING_EFFORT`); the Python runner does not. That
file is `ops/.env` for an autostart that an installer made. One you made with
`install-autostart` reads the `--env-file` you gave, else the `ops/.env` of its
`--repo`, else `~/.pseudolife-mcp/extractor-shims.env`. A
request's value wins over the launch flag, and the launch flag over the
default model's `high`.

## Cadence — quiescence-gated, daemon-only

What gets consolidated and when is configurable under `memory.dream`
(`eligible_sources` / `exclude_sources`, and the `min_batch` /
`idle_seconds` backlog+quiescence thresholds that
`memory_dream(action="status")` reports).

Dream runs are single-flight: a `memory_dream(action="run")` (or a
Console or REST `POST /api/dream/run`) that lands while another run holds
the guard returns `{"skipped": "dream_in_progress"}` instead of racing it.
Scripted callers should treat that as a normal outcome, not an error. The
refused request did not run and was not queued. The reply also names the
dream holding the guard: `running` (the same record the status shows,
below) and `detail`, a sentence saying who started it, where it has got
to, that its result shows as `last_run` in the status when it finishes,
and to run again after that if memories are still waiting. The guard is
taken before the extractor is chosen, so a refused request answers at
once, probes no endpoint, carries no `extractor` key and leaves the status's
`last_dream_extractor` alone. For the few
seconds a run spends choosing its extractor (in `auto` mode with a fallback
it probes the primary first), the status already shows it as running, in
the phase "pulling the backlog". A rollback
([below](#dream-runs--audit-and-rollback-schema-v27)) holds the same guard:
a dream that lands on one returns `{"skipped": "undo_in_progress"}` with a
`detail`, and the status shows no running dream for it.

### Is a dream running?

`memory_dream(action="status")`, `GET /api/dream/status` and the `dream`
block of `GET /api/overview` carry two records, both process-local (a
daemon restart forgets them):

- `running`: `null` when no dream runs; otherwise
  `{trigger, started_at, phase, pulled, extracted, done, claims,
  claims_done}`.
  - `trigger` is what started it: `sweep` (the background sweep),
    `session_end` (the SessionEnd hook), `rest` (the Console's "Run a dream
    now" or any REST client; the daemon cannot tell them apart) or `mcp`
    (an agent through `memory_dream`).
  - `phase` is `pull`, `extract` (one extractor call for the whole batch),
    `extract_each` (the per-memory retry after repeated batch failures),
    `write`, `events`, `commit` or `follow_up` (relations, outcome
    inference, lessons, digests and the graph refresh).
  - `pulled` is `null` until the pull returns. The extractor answers for
    the whole batch in one call, so no memory counter moves during
    `extract`; `extracted` advances one memory at a time only in
    `extract_each`, counting each memory the extractor has been through,
    including one it failed on and set aside. `done` counts the memories
    whose claims have all been through the write step, as the `write`
    phase goes (a memory nothing came from counts from the start of that
    phase); the events pass follows. `claims_done` of `claims` counts the
    claims through that step: written, confirmed or dropped by a gate, so
    not all of them are stored, and `last_run.claims` may differ.
- `last_run`: `null` until a dream has run since the daemon started;
  otherwise `{trigger, started_at, finished_at, outcome, pulled, claims,
  quarantined, member_added_with_contained, literal_exempt_confirmed,
  hold_phase, error, detail}`, where
  `outcome` is `finished`, `held` (the cursor was held: nothing
  consolidated, a later sweep retries), `failed`, or `abandoned` (the pass stopped without a result,
  which only a daemon error does; the daemon log has the cause). A
  `finished` run with `quarantined` equal to `pulled` set every memory
  aside for retry. `detail` is the cause in words when there is one (the
  extractor's error on a hold, a failure's detail), `null` for an internal
  error, whose cause stays in the daemon log. `member_added_with_contained`
  counts the members the run added beside a current member whose words
  contain or are contained in theirs ("visits parents weekly" beside
  "visits parents"): possible duplicates to look at. It is reported
  whenever `claims` is, a failed run whose writes stayed included: 0 when
  there were none, `null` when the run ended without counting its claims.
  `literal_exempt_confirmed` counts the adds the literal gate let through
  because they named a current list item exactly (only while
  `known_members_window` is above 0), reported the same way.
  When a run could not store a claim or an event, its own result also has
  `claims_not_stored`, how many, and `not_stored`, which names the field of
  each one, and its note's id when it is known.

The record is cleared by the guard that holds the flight, however the pass
ends, so `running` never outlives the run. The Console's Observatory shows
"Dreaming now", who started it and its progress while one runs, and
disables "Run a dream now". While the page is visible it re-reads the
dream status (not the whole overview) every 10 seconds during a run and
every 30 seconds otherwise, to notice one starting, and shows how a run it
saw, or one a press raced into, ended.

The auto-sweep (Tier 2) fires when:

```text
backlog ≥ min_batch (8)
  OR  (backlog ≥ 1 AND idle ≥ idle_seconds (600s))
  OR  an episode is awaiting outcome inference
  OR  (an episode is awaiting a session digest AND backlog = 0)
```

The digest condition is gated on an empty backlog because the digest
stage runs only on the empty-pull (idle) branch of the dream cycle: with
entries still pending, firing on digest backlog alone would consolidate a
partial batch every sweep tick without making digest progress. The normal
cadence drains the entries first; the digest backlog then fires the quiet
ticks.

`idle` is time since the newest band entry, not since the last request — a
session that only *reads* stays quiescent. Polled every
`sweep_interval_seconds` (600s). It runs in the daemon. There is **no
turn-based
trigger** (the cortex does not "dream every N turns"), by design:
consolidating mid-session would distil half-formed, still-changing state
into canonical facts and burn the CPU extractor during your foreground
work. So during an active session, prose-stored facts stay in the
searchable bands and reach the cortex once you go quiet (~10 min idle) or a
backlog of 8 accumulates.

**Want a fact canonical *now*, mid-session?** Two on-demand paths bypass
the wait: `memory_fact_set` writes a canonical fact instantly, and
`memory_dream(action="run")` runs one dream now, over at most
`memory.dream.max_batch` (40) memories; repeat it for a longer backlog (the
`/dream` command wraps it). `memory_search` finds the original prose
the entire time regardless.

**Privacy & cost.** Tier 0 is on-box and free. Tier 1 spends the agent
tokens you already pay for (a scheduled daily dream is small but non-zero).
Tier 2 with a *cloud* endpoint sends memory text off-box — a local model
(e.g. Ollama) keeps it on-machine.

## When dreaming stalls

A dream that cannot reach its extractor holds its cursor and retries
after the pause described above. The notes stay pending. The daemon keeps a
stall record and reports it:

- **When it opens.** On the second consecutive failed extraction (one is
  noise; a run whose per-memory retry set aside every memory it pulled
  counts as a failure too), at the first dream that finds the address or the
  model name of its endpoint missing, or when the backlog is due (`backlog ≥
  min_batch` and the sweep would fire) and no dream has succeeded for three
  sweep intervals. That rule is checked at each sweep, so it fires at the
  first sweep past three intervals: 30 to about 40 minutes at the default
  600 s. A claim write that fails holds the cursor too, but it is the
  database, not the extractor, and never opens a stall.
- **When it closes.** A stall over a missing setting closes with the save that
  fills it in, and every stall with one that leaves no extractor set up, as
  `recovered_by: "settings"`. Any other closes at the next dream the primary serves that pulled at least one memory and extracted any of them, which records `recovered_at`
  and `recovered_by: "dream"`. An empty pull says nothing about the
  extractor and closes nothing. The primary answering its health check
  (HTTP 200 from `/health`, or from `/models` where `/health` is a 404)
  closes it too, as `recovered_by: "probe"`, leaving `last_success_at` at
  the last dream. A close by the check shows only that the primary answers
  its health check, not that an extraction works: the next dream is the
  proof. It closes:
  - always while the fallback is serving (`served_by_fallback`);
  - for a stall that stops dreams, only when no pass is due (a due pass
    runs next and is the better witness), the stall names the primary's
    URL, and the check disproves its cause: one the primary's own probe
    recorded (`signed_out`, `probe_refused`, its own `auth_refused`,
    `cli_error`, `codex_refused_shim_model`, or the probe's own HTTP or
    transport failure, also when the fallback then failed too), or the
    extract call not reaching the endpoint
    (`connection_refused` and `unresolved` always; `timeout` and
    `unreachable` only when the failure struck while connecting, which the
    dream result's `extractor_error` marks by leaving out `connected:
    true`). A timeout the request's own timer reports (the whole request
    ran out, not the connection attempt) counts as after connecting, so it
    never closes on a check. A timeout or reset after connecting, what the
    endpoint answered a dream's call (`model_not_served`, `codex_refused_model`,
    `http_error`, `bad_reply`, `bad_output`, `auth_refused`) and `overdue` wait for the next dream,
    and so does a stall about the fallback alone (`extractor_mode`
    `fallback`, `endpoint_role: "fallback"`), whatever its URL.
  - A stall the overdue rule opened waits for a dream too, the fallback's
    included, whatever cause it carries from an earlier failure, until a
    later pass records its own cause; from then on the rules above apply.
  - A failed check neither opens nor closes anything, and the answer to a
    check that began before the latest failure is ignored. No check closes
    anything while a dream pass runs, the fallback's stall included, so
    while a pass runs (each model call up to 240 s by default)
    `memory_dream(action="status")` can show `primary_healthy: true` beside
    the open stall. A memory stored, or
    one reinstated with `memory_reinstate`, after the status began reading
    whether a pass is due counts as a pass due.
  - The check is the one `memory_dream(action="status")` already makes
    beside a fallback; with no fallback, each sweep tick makes one while a
    stall it could close is open and no pass is due. Each request has a 3 s
    timeout, and a check can make two (`/health`, then `/models` where
    `/health` is a 404). One that is redirected after carrying the key is
    made again without it, inside the same 3 s. Session start never checks.
  - So once the primary answers, the stall closes at the next sweep tick
    (or, beside a fallback, the next status read): within one sweep
    interval (600 s by default), plus the
    shim's cache cycle (**Recovery**, below). A recovery notice is posted
    to the board only for an incident it announced, once: "The primary
    dream extractor answers its health check again at <time> (was <reason>
    since <time>); no dream has run on it yet." after the fallback served,
    and "The dream extractor answers its health check again at <time> (was
    <reason> since <time>); no dream has run on it yet." after a stall that
    stopped dreams. An incident that closes while its first notice is on
    the way still gets it.
  - The check sends the primary's own API key, as its extract calls do, when
    the primary has a model name, and does not send it to the fallback. A
    redirect of that request is not followed: the check is made again
    without the key, as for a server that has none. In mode `fallback`, where
    no dream goes to the primary, the check carries no key, so a primary that
    wants one for `/health` shows `primary_healthy: false` there.

  The record lives in the daemon process: a restart forgets it, and two
  failed sweeps open it again; a reopened stall is not announced again
  within `stall_repeat_hours` of the last notice unless it escalates from
  the fallback serving to a hard stall.
- **Why.** `login_expired` (the endpoint answered 401/403, or its error
  named a failed login, as the CLI shims do when `claude -p` or `codex exec`
  loses its session), `extractor_unreachable` (refused, timed out),
  `extractor_error` (any other failure), or `served_by_fallback` (auto mode
  found the primary down and the fallback served: a warning, not a stall,
  since dreams still land). `last_error` is an HTTP status or an exception
  type, never the endpoint's answer.
- **What it was.** The record's `cause` says what the probe or the extract
  call saw: `signed_out` (a shim's `/health` said its CLI is signed out,
  naming the CLI or not), `auth_refused` (an extract call's 401/403 or a
  sign-in error in its answer, or the primary probe's 401/403 for the key it
  sent; a server that takes the key for its model and refuses it on `/health`
  serves dreams with the extractor mode set to `primary` and the daemon
  recreated, since that mode makes no check before a dream),
  `probe_refused` (the primary probe's 401/403 when no key went with it: set
  the key the server expects in `PSEUDOLIFE_DREAM_API_KEY`; if one is set,
  the server redirected the check. If it redirects every request, set
  `PSEUDOLIFE_DREAM_BASE_URL` to the API address on the server it redirects
  to, keeping the path and not `/health`: `http://host/v1` becomes
  `https://host/v1`. Do that only if that server is yours or your provider's.
  If it redirects nothing but the health check, set the extractor mode to
  `primary` instead; dreams follow no redirect, so that mode helps only
  there. Recreate the daemon after either change), `connection_refused`,
  `timeout`, `unresolved` (the host name does not resolve from the daemon), `unreachable` (any other transport failure),
  `cli_error` (a shim's `/health` says its CLI fails), `codex_refused_model`
  (OpenAI refused the shim's Codex CLI the model a call named: the CLI is too
  old for it, or the plan has no such model), `codex_refused_shim_model` (the
  same for the shim's own model, which its `/health` tests), `model_not_served` (a
  400 or 404 whose answer names the requested model as not served; `model`
  names it; the lines name it only when it is not a file path (one that
  starts with a slash, a tilde, `./`, `../`, a drive letter or a `file:`
  scheme, holds a backslash, or ends in `.gguf`, `.bin` or `.safetensors`;
  an `org/model` id is named), and `/health` never), `http_error` (any other error
  answer), `bad_reply` (an answer that is not a chat-completion reply),
  `bad_output` (a reply whose content is not the JSON the dream asked for:
  the model, not the endpoint; a bare JSON list of items, or the asked-for object
  beginning its line with other text after it, is read as the answer unless
  that text may hold another one), `missing_url` and `missing_model` (the
  settings name no address, or no model, for the endpoint that the extractor
  mode uses), `overdue` (the overdue rule, when no pass recorded
  a failure) or `unknown`. `endpoint` is the URL the daemon dialled, without
  userinfo or query; with `extractor_mode` `fallback`, `endpoint_role:
  "fallback"` says it is the fallback, and the fixes name its settings
  (`PSEUDOLIFE_DREAM_FALLBACK_BASE_URL`, `_FALLBACK_API_KEY`,
  `_FALLBACK_MODEL`). The lines print `last_error` with a `/health` status
  token only when it is one the daemon knows (`login_required`,
  `cli_error`); any other token stays in the record. `upstream_said` is the
  endpoint's own error line (a shim's CLI output, an API's error message),
  in its words, not the daemon's: its first line, with bidi, zero-width and
  Unicode tag characters dropped and line separators made spaces, cut to
  120 characters plus an ellipsis (121 in all). The scrub guarantees four
  things:
  1. The daemon's own extractor keys (primary and fallback, from the
     environment or the config file, trimmed of surrounding whitespace)
     are redacted wherever they appear, inside a longer word too, before
     the cut; a key shorter than 8 characters (a placeholder such as
     `EMPTY`) is not searched for.
  2. Every `name:value` or `name=value` pair whose name is a credential
     name (`token`, `api_key`, `x-api-key`, `password`, `"apiKey"`,
     `refreshToken`, `APIToken`, `DBPassword`, `PGPASSWORD`,
     `user[password]`), attached or spaced, anywhere in JSON or a query
     string, is redacted with the rest of the line after it.
  3. The value after `Bearer` or `Basic` (the rest of its word, or the
     next word, quoted too), URL userinfo, and token-shaped words, also
     inside JSON, are redacted. After a scheme written in lowercase, a
     plain lowercase next word is prose, not a value (`Missing bearer or
     basic authentication in header`).
  4. Ordinary error lines come through whole: `OAuth token has expired`,
     `OAuth session expired`, `Invalid OAuth token`, `Invalid API key`,
     `Invalid API key · Please run /login`, `Missing bearer or basic
     authentication in header`, `api_key is missing`, `x-api-key header
     is required` and `max_tokens: 32000` are kept as written.

  Paths (not one name after a slash, such as `/login`), URLs' paths and
  e-mail addresses are replaced as well; beyond the four guarantees the
  scrub is best effort. A value with no separator
  before it (`password is hunter2`) is kept: it can only echo text the
  extractor was given, and every caller that can read the status can read
  that memory text already (the daemon serves one bank, and each
  authenticated caller of the status can search it). Only
  `memory_dream(action="status")` shows it, in `stall` and `last_stall`:
  the session-start line, the briefing, `stall_line` and the board notice
  never quote it, since they reach an agent's context or the maintainer's
  mail unasked, and say instead that the status shows it.
- **The primary's own cause.** In `auto` mode the failed health probe that
  sent a dream to the fallback is kept with it. The probe reads the
  shim's `/health` status (`login_required` is `login_expired`). If the
  fallback then fails too, the reason is still the primary's, and
  `last_error` names both, for example
  `primary /health HTTP 503 (login_required); fallback unreachable (gaierror)`.
  A fallback that served names the primary's cause in `last_error`.
- **A fallback that does not resolve** (DNS answers "not found", say for a
  sidecar this stack does not run) is a misconfiguration, not a network
  fault. In `auto` mode with a usable primary it is never dialled: the
  dream runs on the primary, and `last_error` ends `fallback does not
  resolve`. With no usable primary, or in `fallback` mode, it is still
  dialled, so the dream fails and holds its batch. A temporary DNS failure,
  or a fallback that the daemon asks through a proxy (`http_proxy`,
  `https_proxy`, `all_proxy`, unless `no_proxy` excludes it), is never judged.
  The daemon uses no proxy for a model server on its own computer:
  `127.0.0.1`, `localhost`, `host.docker.internal` and the stack's own
  `pseudolife-extractor`. `memory_dream(action="status")` carries
  it as `fallback_warning`, saying what the mode does with it and the fix:
  remove the fallback, or start the extractor it names. The daemon also
  logs it once, the first time a dream skips it.
- **Where it shows.** `memory_dream(action="status")` carries `stall` (null
  while dreams are served) and `last_stall`; `/health` reports
  `extractor: "stalled"` with a `stall` sub-object while `status` stays
  `ok` (the fallback warning keeps `configured`); the session-start block
  and `pseudolife-mcp briefing` open with one line that names the cause,
  the URL the daemon tried and the one fix, the same text as
  `memory_dream(action="status")`'s `stall_line`, for example:

  ```text
  Pseudolife-MCP: dream primary extractor down since 2026-12-06 18:58+11:00 (served_by_fallback): the primary extractor at http://host.docker.internal:8082/v1 refused the connection (nothing listens there), so the fallback is serving; start it, or point its URL at where it listens (`PSEUDOLIFE_DREAM_BASE_URL`, or the Console's Extractor panel when its settings source is `config`).
  ```

  A cause the daemon cannot tell is said to be unknown, with where to look
  (`memory_dream(action="status")` and the daemon's log).
- **On the board.** The daemon posts, as the reserved sender `daemon`, one
  message to every attached, non-idle session when a stall begins and one
  when it clears. A begin or repeat goes out at most once every
  `memory.dream.stall_repeat_hours` (6), counted across incidents, so an
  extractor that fails and recovers every few dreams is announced once per
  window rather than every cycle; an incident that was never announced
  gets no recovery notice. A fallback warning that turns into a hard stall
  (the fallback fails too) is announced at once. A notice that reached
  nobody stays owed and is retried at the next sweep. The notices are
  context (wake decision `hinted`): they never ring a parked session. No
  client can send as `daemon` or take the label `daemon`, and the per-turn
  digest names a sender "daemon" only for the daemon's own mail. Set
  `memory.dream.stall_notice: false` to turn them off; with the board off
  or without Postgres they are skipped.

On a headless daemon host, an expired CLI login is the expected cause. The
sign-in lives on the machine running the CLI shim, which in the stock Docker
setup is the machine running the Pseudolife daemon, not necessarily the one
you work on.

- **The shim.** Its own `/health` answers 503 with `"status":
  "login_required"`. The body carries the CLI's message in `detail`, the
  `provider` (`claude` or `codex`), the shim's OS `user` (left out when it is
  not a plain user name), and the command in `fix`. That endpoint has no
  authentication, so the user name is visible to anything that can reach the
  shim: loopback, or the Docker bridge, by default. Any other CLI failure is
  `"status": "cli_error"`, with the CLI's own output from stdout and stderr
  in `detail`.
- **The stall record.** The daemon carries the provider and user into the
  record (`provider`, `shim_user`), plus `shim_host` (taken from the
  configured primary URL, never from the answer) when the primary shim
  runs on another machine. The user name is the one value from an
  endpoint's answer the pushed lines print, because the account to sign in
  as is what makes the fix one a person can act on: one name of at most 32
  characters with no space, of letters, digits, `.`, `_`, `-` and `\`
  (`DOMAIN\user`), or it is left out. In `primary` mode, where no
  auto-mode probe runs, a dream that fails with `login_expired` asks the
  shim's `/health` once.
- **Every surface names the sign-in.** That means the session-start line,
  `pseudolife-mcp briefing`, the board notice, the Console (the Observatory
  and the Dreamer card), `pseudolife-mcp doctor` and `memory_dream(action=
  "status")`'s `stall_line`. Each says which CLI is signed out, where, as
  which user, and the one command, for example:

  ```text
  Pseudolife-MCP: dream primary extractor down since 2026-12-06 18:58+11:00 (served_by_fallback): the Claude Code CLI is signed out on the machine running the Pseudolife daemon, so the fallback is serving; sign it in there as root: run `claude auth login` (or `claude`, then `/login`); `claude auth status` confirms it.
  ```

  `claude auth login` signs in without the interactive screen, so it works
  over SSH on a headless machine.
- **Which machine the line names.**
  - A shim on another machine than the daemon is named by its own host:
    "the machine running the CLI shim (<host>)".
  - Otherwise every surface says "the machine running the Pseudolife
    daemon".
  - `/health` is unauthenticated, so its `stall` object carries the reason,
    the times, the `cause` and a `line` without the URL, OS user, host,
    error or upstream text ("the machine running the CLI shim" for a shim
    elsewhere). `pseudolife-mcp doctor` prints that line.
  - A stall opens only after dreams failed, so `doctor` also has the daemon
    ask the extractor once (`GET /api/dream/status?extractor=check`, which
    needs the login that `doctor` has). An extractor that cannot be reached
    makes its report `"ok": false`; one whose health check gives an unclear
    answer is only named, because some servers serve the model and refuse
    the check. A stall stays on record until the next dream. If its cause was
    that the extractor could not be reached or was signed out, and the
    extractor answers again, `doctor` says so and the report is ok.
- **Recovery.** The shim answers `/health` from its last check and starts a
  new check in the background: while that verdict is a sign-in failure, the
  first read 30 seconds or more after the check starts one (5 minutes for
  other failures), and the reads after it finishes see the result. The next
  sweep tick's health check, or its dream, then closes the stall.

## Session digests (opt-in) — one prose memory per closed session

With `memory.dream.digest_enabled` on, the idle dream cycle writes one
narrative prose digest per closed session episode — a mid-density layer
between raw turns and atomic facts, aimed at arc-shaped questions ("how
did the deadline change and why") that no single entry answers. Each
digest is a normal `source="digest"` band entry stamped to the episode it
summarizes: it competes in ordinary dense retrieval, is filterable like
any source, and is never re-mined for facts (`digest` is in
`exclude_sources`). The session briefing's recap renders the digest body
for the most recently closed session.

Mechanics mirror outcome inference: a cursor advances monotonically per
closed episode, transport failures hold the cursor, malformed or
unwritable digests get two attempts before the cursor advances past the
episode. Long sessions are split on line boundaries at
`digest_context_chars` (default 24,000) and map-reduce merged; the prose
length target is `digest_target_chars` (default 1,200 — re-targeted from
800 to the length the extractor naturally writes, measured in the
2026-08-27 sidecar probe). When first enabled, the
zero-start cursor backfills all history, `digest_max_per_cycle` (default
4) episodes per dream pass. Default-off: enablement gates on a human
review of what the configured extractor actually writes —
`evals/digest_sidecar_probe.py` generated that evidence on the frozen Python
engine; it was deleted on 29 November 2026 with the other frozen Python evals.

## Dream runs — audit and rollback (schema v27)

Before it reads any notes, a dream saves the fact edits that the database
refused earlier and that still wait in memory. If the database refuses them
again, the dream does not start: it answers `pending_save_failed` with the
database's own words and reads no note. Run it again once the database
accepts writes. If the answer is `earlier_save_unconfirmed`, run the dream again
at once: the daemon first reads what was saved.

A dream opens a **run row** when it has claims or events to process.
Each fact change and each new chronicle event commits together with
the record that a dream keeps for its undo. For a fact, the undo record
includes the previous value and the value the dream wrote. If the database
refuses the undo record, the change does not go through. An outage before
extraction can leave no run row.

- `memory_dream(action="runs")` lists recent passes: id, cursor movement,
  tallies (including the literal-gate counters and, since 0.30.0,
  `source_forgotten` for a claim whose note was forgotten while the pass
  ran, and `older_note` for one that somebody's later correction keeps out;
  both write nothing), and lifecycle status
  (`running | committed | failed | rolled_back`). A `failed` run means a
  claim write or acknowledgement failed — partial claim writes are
  recorded for undo. A lost acknowledgement response may require a retry
  to discover whether the database committed it.
  If a pulled note disappears during a pass, the pass skips remaining
  claims and events without a valid citation when it tries to write them.
  Look in the run's tallies for `source_forgotten` (claims) and
  `events_source_forgotten` (events). This does not make the pass reread
  the other notes or detect a claim that cites the wrong live note.
- `memory_dream(action="rollback")` undoes the **newest remaining run**,
  including a failed run or one interrupted by a restart. It restores replaced
  values, retires inserted facts, reverses list changes and removes events the
  run inserted. The undo record and fact history remain.
  A question that a dream had left open, and that a claim of this run
  replaced with its own, is not opened again.
  Use `run_id` to name the run you intend to undo. If you get `stale_run_id`,
  check `latest` and undo that run first. A failed or interrupted run proven
  to have saved nothing is listed in `empty_runs` and skipped in the same call.
  Naming that empty run explicitly ends the call there.
  If a retry only confirmed or skipped a value saved before a failure,
  the first undo leaves it in place. Check `memory_dream(action="runs")`
  for earlier failed or interrupted runs. Increase `limit` to see older runs.
  **Older banks.** A failed or interrupted run from before these writes were
  saved together may have one unrecorded change. Rollback warns you even
  when the undo record is empty and stops at that run. It cannot identify the
  missing change. Check `memory_history` for any fact that looks wrong.
  If compaction removed the record needed to check the previous value's
  sources, rollback leaves that slot alone (`skipped:history_gone`).
  **What came after the dream stays.** A slot the user or an agent has
  written since is left alone, and the answer's `details` name it with a
  `why`: `skipped:superseded_by_later` (another value is there now),
  `skipped:also_written_elsewhere` (the same value was said again, or parked
  before the dream), `skipped:deleted_later`, or `skipped:already_gone` (what
  the dream wrote is not there any more). If you have set the old value
  again yourself, your write stays as it is and gets the sources and tiers
  the value had before the dream. Where the bank cannot tell a later write of
  the same value from a dream's confirm of it, the value stays too.
  **A slot is undone whole or not at all.** If the database fails part way,
  the answer has `finished: false`, a `next` sentence and
  `outcome: "partial:..."` for what is still to do. The run keeps its
  original status and is protected from pruning. Repeat the rollback with
  its `run_id` to finish. An earlier edit that the database refused is saved
  first here too; while that fails, the slot is not undone. If only the answer to its last step was lost, that
  call says `already_undone`, or `run_not_on_record` after pruning.
  Undo newer runs first, even if they failed.
  **One at a time.** A rollback is refused with
  `{"error": "dream_in_progress"}` while a dream runs and with
  `{"error": "undo_in_progress"}` while another rollback does; ordinary
  writes and searches go on meanwhile.
  **After you forget a note**, undo leaves out a value, member or
  contender whose sources were all forgotten and which no direct write
  backs. If undo takes back the dream's change but cannot put the earlier
  value back, look for `partial:source_forgotten` in `details`. If the
  missing value prevents undoing the change, look for
  `skipped:source_forgotten`. A declined contender has
  `contender_not_restored_reason: "source_forgotten"` without its text.
  Rollback leaves relations, lessons, the graph and source traces alone.
  It keeps the display cursor and input acknowledgement where they are.
  The next dream may read unacknowledged notes again. Both actions are
  full-tier tools. Expand with
  `memory_toolset(action="expand")` from a core-tier session.
- `memory_history(entity, attribute, as_of=...)` answers "what did this slot
  say on date X?" from the version chain (ISO or epoch). Compaction keeps
  only the newest few non-live versions past ~30 days, so a very old
  `as_of` may return an incomplete chain. Since 0.30.0 it also keeps
  every version a rollback could still restore (one replaced during a run
  that is running, committed or failed), because only that version records which notes supplied it.
  While a note waits for a dream, it also keeps the last removal by hand of
  each list entry since that note was saved, so the note cannot put the
  entry back.

Forgetting a note checks the undo records for slots linked to that note.
For example, if a dream wrote Perth and a later one replaced it with
Adelaide, forgetting the only note backing Perth clears Perth from both
records. A matching fact in that slot can keep a value when another note
or a direct write backs it. A fact of unknown origin can stay in the bank
even when its undo record loses the value. Check `memory_history` for
retained fact history.

Copies left by earlier forgets can remain until their runs are pruned,
normally after `memory.dream.runs_keep` newer runs (50 by default). The
sweep spares runs in progress and unfinished rollbacks. After going back
to an older release, undoing a dream whose record was cleared can write
an empty value.

## Consolidation quarantine — the two-man rule (opt-in)

`memory.dream.quarantine_low_trust` (ships **off**) closes the dream's
poisoning-amplifier path with a defense keyed on *who wrote*, never on
what the text says (the MAFIA result in `SECURITY.md` closes the argument
that content inspection can defend this path). When on, a **scalar** claim
whose backing entry is agent-tier — its `source` maps to origin `agent`,
or it cites a user-stated note that fails the citation check — and outside
`memory.dream.trusted_sources` never takes `current` directly:

- it **parks** via the ordinary contender machinery (visible as
  `contested` in `memory_fact_get`, `quarantine:low_trust` in its
  provenance), including at a brand-new slot (a currentless contender);
- it **promotes** on exactly two routes: an explicit
  `memory_fact_resolve(accept=true)`, or an **independent second
  witness** — a later matching claim backed by a different witness token
  (the entry's episode, else its source) or by a non-agent origin —
  **and only when the witness's tier is not below the standing current's
  origin**: the two-man rule is never weaker than the provenance guard
  it reinforces, so two agent witnesses cannot supersede a user-stated
  fact, and no promotion replaces a value a direct (non-dream) user or
  action write set. The witness's tier here is the tier a direct write of
  the same claim would get: its note's `source` tag, kept only when the
  note passes the citation check ("Provenance contenders" in
  [memory-model.md](memory-model.md)), and lowered to `assistant` for an
  assistant-stated claim. The same witness restating merely re-confirms
  the parked value; an automated promotion adds that same tier to the
  value's support (never the claim's own origin field), so a value a
  user-sourced note confirms is as protected as one it wrote directly.

Run results carry `quarantine_parked` / `quarantine_held` /
`quarantine_promoted`; the undo record includes parks and promotions (a promotion
under its own action) and `memory_dream(rollback)` reverses both. Nothing
is dropped or hidden — quarantined claims stay stored, searchable, and
auditable through their engram links. Honest scope: episodic search still
surfaces a poisoned *entry*; the quarantine only denies it silent
*canonical* authority. Member ops are outside v1 (members are never
contested by design; the aggregate guard already parks the dangerous
member-over-scalar case). Preregistration:
`docs/superpowers/specs/2026-08-09-consolidation-quarantine-design.md`.

## Constraint entries survive verbatim — TypeCompact + guard (schema v35)

The dream is a compression step, and the compaction cliff (arXiv
2608.22752) is what compression does to a rule: a safety rule and an
episodic log are summarised at the same rate, but only the rule needs
its exact wording to stay enforceable. An entry whose
`distortion_tolerance` is `constraint` (set explicitly on `memory_store`,
or inferred by the `auto` heuristic for rule-sized deontic text — see
[memory-model](memory-model.md#who-said-it-and-how-exactly-must-it-survive-schema-v35))
is therefore treated as zero-distortion by the dream:

- **The carrier (TypeCompact).** Among the claims the extractor cites
  the entry for, at least one scalar claim must contain the entry's text
  verbatim (whitespace-collapsed, case-preserving). If none does, ONE
  claim's *value* is replaced with the entry text: the claim whose
  content tokens overlap the rule most (at least one must), and only if
  its target slot is empty or already holds a constraint — a standing
  non-constraint fact is never overwritten and a claim about something
  else is never hijacked, whatever position it has in extractor output.
  The extractor's entity and attribute are kept (slotting is what it is
  good at; wording is not), sibling claims are left alone, member (`op`)
  claims are never carriers, and with no eligible claim the carrier
  refuses and leaves the miss to the guard. Only the carrier earns
  `distortion_tolerance: constraint` (and the pin in recall); a
  paraphrased sibling is an observation and inherits its slot's label.
- **The guard verifier.** After the claims loop, every constraint entry
  in the processed window must have a derived item carrying its text
  verbatim (a parked contender counts; so does a slot the same entry
  formed on an earlier pass). Misses are reported on the run result as
  `constraint_misses` (entry id + text) beside `constraint_verbatim`, on
  the run row's tallies as `constraint_missed`, and logged at WARNING.
  This is a **flag, not a hard fail**: the paper fails a compaction whose
  input is still there to retry, but here the raw entry is never
  discarded (it stays in the associative store and is served by
  `memory_search`), and withholding acknowledgement would hold every other
  claim in the batch to one rule the extractor could not slot. The
  typical miss is an extractor that emitted no scalar claim for the
  entry at all — inventing a slot is not the dream's business.

**Authority rides along.** Every derived fact takes the *source entry's*
`authority` (`quoted` / `directive` / observation) and inherits the slot's
label when the source is unlabelled — never anything the extractor wrote,
which is model output and steerable by note text (the same trust class
as claim `origin`). Under the two-man rule above, a `quoted` source is
low-trust whoever relayed it: a third party's remark parks as a contender
instead of taking `current` on the relayer's tier. The label only ever
*demotes*; promotion stays keyed on entry metadata, so dressing a note up
as a quote gains nothing but a park. Rollback restores the previous
version's labels along with its value.

## Chronicle events (schema v28) — dated occurrences beside facts

Facts answer "what is current"; they systematically lose *occurrences* —
things that happened at a time ("adopted the kitten on May 13") rather
than states that hold. `memory.dream.chronicle` (**on by default**; needs
Postgres) makes the dream
pass extract those too, into `chronicle_events`, via a **separate
extractor call per batch** — a dedicated events pass with its own pinned
prompt artifact (`evals/prompts/events_pass_v1.txt`), run after the
claims call. The events pass failing is non-fatal by design: claims
commit regardless and the result carries `events_pass_failed: true`. The
bundled sidecar model is fine-tuned for both passes (see the sidecar
section above).

- **Event time vs record time.** `occurred_at` is when it happened;
  `recorded_at` is when the dream stored it. A date is accepted only as
  an exact `YYYY-MM-DD` *and* only when the batch actually contained
  date information — otherwise the event stores undated with the
  source's verbatim `occurred_phrase` ("a while back") and sorts behind
  dated rows. A date is never fabricated.
- **Corrections and deletions.** An exact restatement reuses the live
  event. Superseding or consolidating its recorded source sets
  `invalidated_at` on the event. It stays in the bank for audit and
  disappears from date searches. Forgetting the source deletes the event,
  even if it was already invalidated, and clears its actor and description
  from the dream's undo record. A dream still processing the source skips the
  event if the note is gone or superseded when it comes to write it.
  These rules depend on the event having a recorded source entry.
- **Gated like claims.** The literal gate applies to event descriptions
  (batch scope, same `enforce`/`log`/`off` modes and counters).
- **Undoing events.** Each new event has an undo record (kind `event`),
  so `memory_dream(action="rollback")`
  deletes the events that pass created and skips any already gone.
- **Serving.** A temporally-cued `memory_search` (when/first/before…, or
  an explicit year-first calendar date like `2026-08-08`) adds an
  `events` block: matching live events, oldest first, each with
  `date` (or `null` plus the verbatim `phrase`), capped at 6. An
  **aggregation cue** (how many/count/total…) widens the cap to 30 and
  adds `events_total` — a computed property of the served list, so the
  answerer can do arithmetic over a long enumeration without recounting
  lines (a count over a capped prefix would be wrong by construction).
  No serving knob — an empty table serves nothing.

Extraction is **on by default** (and surfaced as a Console knob) since
the 2026-08-12 soak review: the pipeline passed its preregistered gates
(separate-pass events, and the multi-task sidecar fine-tune that serves
it — see the CHANGELOG's measured entries), then ran a 2026-08-05..08-12
production soak (188 events, 0 incorrect dates, historical backdating
correct, dedup and literal gates load-bearing, ~160 kB/week volume).
Set `memory.dream.chronicle: false` to opt out. (Lineage: the Phase 1
retrieval-side knobs of
`docs/superpowers/specs/2026-08-03-aggregation-aware-recall-design.md`
measurably failed, which is what made extraction-time event capture the
live hypothesis.)

## Deep dream — full-corpus graph consolidation

The incremental dream (tiers above) is window-local: it distils only the
recent MIRAS tail into cortex facts. `memory_dream(action="deep")` is a
separate full-corpus GRAPH pass (Phase-2 'C').

### The mechanical tick (Steps A and B)

Its MECHANICAL half also runs itself. A need-based tick on the sweep timer
applies Steps A/B — rescore, guard-passing junk auto-delete, scope stamping,
proposal filing, snapshot-first — once either of these holds:

- the bank has grown by `memory.deep_dream.auto_min_new_entities` (default
  150) since the last apply;
- `auto_interval_days` (default 7) have passed.

Every apply, manual or tick, resets that clock (`auto_tick: false`
disables).

### The merge judge (Step C)

Step C (judgment) is autonomous too, in measured stages. Each sweep also
sends a bounded batch of pending merge proposals to the configured model.
The batch carries the same evidence pack the review surfaces show, plus a
caution line on pairs stamped `low_differential` (whose snippets cannot tell
the sides apart).

The judge runs under `memory.deep_dream.judge_mode` (default `shadow`). Its
model is the dream extractor, or a dedicated `judge_url` serving
`judge_model` — both Console knobs, with an env-only bearer key
`PSEUDOLIFE_JUDGE_API_KEY` sent to that endpoint alone. While that or any
other provider key is set, a change of a judge's settings waits for a daemon
restart. That model must
answer with JSON only: a reply with text around its JSON is refused, in
every mode, and the rows stay pending (see
[Judge replies must be wholly JSON](#judge-replies-must-be-wholly-json)).

The sweep records the verdict + confidence + note on the proposal row
(schema v30), shown beside the evidence in every review surface. In
`auto-reject` mode, reject verdicts at/above `judge_reject_min_confidence`
are applied (`decided_by='dream-judge'`, pair dismissed).

### Merge rejects that name a relation

A merge reject may also name a relation from the link judge's vocabulary
(since 2026-09-30) that holds from FROM to INTO as the judge was shown them
(a file and the concept it implements, a component and its parent). The
relation never changes the verdict or its confidence, which stays about
whether the two are different things; such a reject is recorded as
**relate**.

- For the merge, relate counts as a reject in every gate, and a reject
  beside a relate is agreement, not a `split`.
- The relation rides on the row's note (`relate:<relation> | …`, and
  `2nd (<model>): relate:<relation> …` for a second opinion); the review
  payloads' `judge` / `judge2` blocks carry it as `relation`.

When an automatic reject applies and a relate vote was one of its votes, the
sweep also files that relation (the more confident typed vote's, if both
related) as a link proposal with source `merge-judge-relate`, through the
ordinary filing gate. It files nothing when:

- the relation is not a registered one;
- the relation is the untyped `related-to` (since 2026-10-17);
- an edge or link proposal already joins the pair (so a reject reopened by a
  new link's evidence change never files a second one).

A filing that fails is logged and never undoes the reject. The link judge
then settles the proposal at its own gates; the merge judge never writes an
edge, and a shadow verdict files nothing. Untyped `related-to` proposals
filed before 2026-10-17 stay in the Review queue until someone rejects them.

### Second opinion

A row still pending after its first verdict, because the gate in
[The merge judge](#the-merge-judge-step-c) did not apply it, gets a
**second opinion**
on a later sweep (`judge_second_opinion`, optionally `judge_second_model` —
both Console knobs) — a fresh batch, so an independent sample.

The second opinion is asked on the first opinion's endpoint unless
`judge_second_url` (a Console knob) points it at an OpenAI-compatible
endpoint of its own, serving `judge_second_model`, so the two opinions can
come from different providers; that endpoint's bearer key is env-only
(`PSEUDOLIFE_JUDGE_SECOND_API_KEY`) and goes nowhere else.

What the two votes decide:

- **Two rejects** at mean >= `judge_reject_min_confidence_2` apply only when
  the two votes came from different models (since 2026-09-30; the same model
  asked twice is one opinion; reject and relate are both rejects here).
- **Any other disagreement** (an accept or a leave against a reject or
  relate, or an accept against a leave) stamps `split` on the note and
  leaves the row for a human.
- **Two accepts.** `judge_mode: auto` goes one step further and folds a pair
  when two independent accepts from different models agree on a row that is
  not `low_differential` at mean >= `judge_accept_min_confidence` — with the
  tiebreak's 2-of-3 accept below, the only paths that ever auto-apply an
  accept.

### Third opinion: the tiebreak

A `split` row gets a **third opinion** (schema v56, `judge_tiebreak_mode`,
default `shadow`) on a later sweep, in a fresh batch, from
`judge_third_model` — on the first opinion's endpoint unless
`judge_third_url` points it at its own, whose bearer key is env-only
(`PSEUDOLIFE_JUDGE_THIRD_API_KEY`).

It is asked only when a third model is set (else the result counts
`third_opinion_skipped_unconfigured`) and that name is neither the first's
nor the second's (else `third_opinion_skipped_same_model`, no call). The
note gains a
`| 3rd (<model>): <verdict> <conf> [2-1 reject | 2-1 accept | no majority]`
tail and the review payloads a `judge3` block.

In `auto` a 2-of-3 majority applies through the two-vote gates:

- two reject-class votes at mean >= `judge_reject_min_confidence_2` reject
  (filing a relate vote's link as above, under `auto-reject` or `auto`);
- two accepts at mean >= `judge_accept_min_confidence` fold only under
  `judge_mode: auto` on a row that is not `low_differential`, behind the
  same guards as the two-vote accept (dismissed pairs, analyzer rows, name
  vetoes, snapshot first).

Both need the third vote served by a model other than both earlier ones
(`tiebreak_refused_same_model` counts the refusals), and the second vote's
served model known: a second endpoint that named no model leaves only the
configured name, so the tiebreak is refused with the vote kept
(`tiebreak_refused_unknown_second`; split rows recorded before v56 carry no
served model and need a `review_rejudge`).

Each later vote keeps the endpoint it came from on the row
(`judgeN_served_model`, `judgeN_policy`), and a tiebreak decision records
both, so reconsideration reopens it when either endpoint later reports
serving another model. `tiebreak_applied` counts what it applied (also
inside `auto_rejected` / `auto_accepted`). No ladder has measured the third
vote yet, which is why it ships in shadow.

**Promoting a mode keeps the votes.** `judge_tiebreak_mode` and
`link_judge_two_vote` decide what applies, not what a judge says, so they
are not part of the judging policy: switching either from `shadow` to
`auto` keeps every recorded vote, and the next tick applies the gates to
those votes with no model call.

- A row the gate refused for a lasting reason (no distinct model, an unknown
  second served model, a name veto, a variant conflict, an analyzer-filed
  or `same-words` row) is left for a human.
- A graph-snapshot failure instead sends the row back to its first opinion
  next tick.
- A recorded second or third vote whose endpoint has since reported serving
  another model is cleared and asked again, never applied (a cleared second
  vote takes the merge third with it).

Switching back to `shadow` reopens none of the decisions `auto` took.
Setting `judge_third_model` or `judge_third_url`, or changing
`link_two_vote_min_confidence`, does change the policy: every queue's
recorded verdicts are re-judged once and automatic decisions reconsidered.

### Which model actually answered

"Different" is decided on what the endpoints *served*, not the names they
were asked for: a CLI shim answers a name outside its own family (a
`claude-*` name on the Codex shim) with its launch default, which on
2026-09-03 turned a configured `claude-fable-5` second opinion into the
first opinion's model.

- A judge set to an alias (`extractor`, `bench` or `judge`) is identified by
  the endpoint's `/models` list only where no API key is set. With a key, the
  model that its reply names counts, because a gateway can list one model and
  answer with another.
- Each merge-judge result counts a served-vs-requested mismatch
  (`served_model_mismatch`, with the names in `served_model_mismatches`) and
  logs a warning, and counts same-model reject pairs it refused
  (`auto_reject_refused_same_model`).
- A second endpoint that fails (down, or refusing its key) is reported as
  `second_opinion_error` and never stops that tick's first opinions; a
  third endpoint of its own likewise reports `third_opinion_error`. This
  includes a reply refused for text around its JSON, while a second or
  third opinion on the first opinion's endpoint that fails or is refused
  stops that tick's merge judging.
- When the configuration itself makes the second opinion the first model
  again (no `judge_second_url`, and `judge_second_model` empty or equal to
  the first endpoint's model name) the pass is skipped in every mode, shadow
  included: that vote could authorize nothing, so no model call is spent on
  it, the rows keep waiting, and the result counts them
  (`second_opinion_skipped_same_model`). Reviewers then see no same-model
  `judge2` block or `split` tag on those rows; a same-model re-ask flipped
  2 of 129 verdicts on the 2026-08-16 ladder, so little is lost.

The sweep logs the merge judge's result whenever a tick judged,
reconsidered, took second opinions, refused a same-model reject, saw a
served-model mismatch or lost its second endpoint, and (v56) whenever it
took third opinions, refused one or lost the third endpoint.

### Judges for the other queues

Since 2026-09-02 the other queues have judges too, each riding the same
sweep as a bounded batch, all but one defaulting to `shadow`.

**The link judge** (`link_judge_mode`). `auto` promotes accept verdicts to
live edges and applies rejects, each at its own gate. A *retype* is only
recorded, with its corrected relation on the row, for a reviewer to apply,
because the first ladder scored the judge's relation choice at 0/1. Edges
are reversible, which is why this queue may run auto.

Since schema v56 a link row whose first accept or reject sat below its 0.8
gate (none of the 435 pending link rows on the live bank reached it on
2026-10-17) also gets a **second opinion** in a fresh batch from the merge
judge's second model and endpoint (`link_judge_two_vote`, default `shadow`;
asked only while `judge_second_opinion` is on, and skipped with no call when
the configuration makes it the first model again). In `auto`, and only while
`link_judge_mode` is `auto`, two agreeing accepts or rejects from different
models at mean >= `link_two_vote_min_confidence` (0.7) apply; a retype never
does.

Rescoring the 2026-09-29 ladder's 37 link rows at that gate gave 7/7
and 8/8 correct accepts and 6/6 and 7/7 correct rejects per replicate
(`evals/results/queue-judge-ladder-20260929-{opus55,sonnet55}.json`), against
3 accepts and 5 rejects at the single 0.8 gate; the panel is small and
predates the current inflow, hence shadow.

The row's `judge2` block (with `relation` for a retype) and a
`| 2nd (<model>): … [agree|split]` note tail show it; the result counts
`second_opinions`, `two_vote_applied` and `two_vote_refused_same_model`.
While first opinions wait, these second opinions take at most half of each
batch.

**The junk judge** (`junk_judge_mode`). `auto` deletes only under an
evidence bar, and it leaves an entity with an alias alone. Like the merge and store-curation judges, it reads only a
reply that is wholly JSON
([below](#judge-replies-must-be-wholly-json)).

**The store-curation judge** (`curation_judge_mode`). `auto-distinct`
applies the reversible dismissal; `auto` also retires — never deletes — a
losing duplicate slot only when conservative content and metadata checks
pass:

- Lessons must have matching guidance categories and case-sensitive text,
  ignoring outer whitespace.
- Substring containment is not enough because a condition, negation or
  correction can change the meaning.
- Model-invented rewrites stay in review.

The survivor stays unchanged; the loser's support and provenance remain in
its retired row and audit, so an undo restores the exact pair. Both records
are checked again after inference; the retirement and audit commit
atomically before the resident state changes. A batch whose reply is
refused for text around its JSON
([below](#judge-replies-must-be-wholly-json)) also holds back that tick's
applying of saved verdicts still waiting to apply, as any curation judge
error does.

**The Step-C candidate judge** (`candidate_judge_mode`, defaulting to `off`)
works through a deep apply's candidates one `judge_batch` slice per sweep
tick — `propose` files an edge proposal and `dismiss` marks the pair
distinct, and every judged pair is memoised for `candidate_rejudge_days`.

Two mechanical additions stop the queues refilling:

- **Analyzer duplicates.** Ordinary sweeps file a bounded slice of the
  Console's analyzer duplicate findings into the merge and link queues
  (`analyzer_file_duplicates`, on by default); a deep apply still performs
  its full pass, without the `same-words` pairs it leaves for a later apply. Settling an analyzer link also closes its duplicate
  finding, with bounded reconciliation for earlier terminal decisions.
  `judges_enabled=false` also stops this ordinary-sweep filing and
  reconciliation; explicit deep apply retains its separate switches.
- **Orphan sweep.** The optional orphan sweep, once enabled, deletes
  week-old entities that carry no evidence and no mention at all
  (`orphan_sweep`, off by default, at most `orphan_max_per_apply` per pass:
  it is the one destructive switch that would fire on the first apply after
  an upgrade).

### Judge replies must be wholly JSON

Since 2026-12-12 the merge, junk and store-curation (slot) judges, whose
verdicts can fold, delete or retire data, read a model's reply only when
the whole reply is its JSON answer, because text around it may be an
example the model echoed, which these judges once acted on as a verdict.
The answer may be the verdicts object, a bare list of verdicts, or a list
holding only that object, with nothing around it but whitespace or one code
fence: three backticks with an optional one-word tag (`json`), the JSON on
the lines after it and the closing fence on a line of its own.

- **Refused:** any other text or mark around the JSON, for example an
  introduction or closing remark, a `<think>` block, a `~~~` or
  four-backtick fence, or a trailing full stop. Nothing is applied, and the
  rows stay pending and are asked again on a later tick, less and less
  often while it goes on (`retry_at` in the dream status).
- **In every mode:** the reading does not depend on the judge's mode, so
  `shadow` (the default for all three) refuses the same replies and records
  no verdicts.
- **Where it shows:** in the dream status (`judge_failures`, with the fix as
  `next_step`; after three sweeps in a row also as a reason for attention
  and at session start), in the daemon log and in the queues, whose rows
  stay unjudged (for merges, `oldest_unjudged_merge_age_days` keeps
  growing). Each tick that asks logs `deep-dream judge failed:`, `deep-dream junk
  judge failed:` or `deep-dream curation judge failed:`, followed by an
  error holding `the reply has text around its JSON`, and the judge's
  result carries `"judged": 0` with that error. A second or third merge
  opinion on an endpoint of its own logs `deep-dream judge: second opinion
  failed, first opinions continue:` (or `third opinion failed`) instead, as
  [Which model actually answered](#which-model-actually-answered)
  describes.
- **The fix:** use a judge model that answers with JSON only
  (`memory.deep_dream.judge_url` with `judge_model`; without `judge_url`
  the judges use the dream extractor's model; for merges also
  `judge_second_model` and `judge_third_model`), or set that judge's mode
  (`judge_mode`, `junk_judge_mode` or `curation_judge_mode`) to `off`.

Before 2026-12-12 a list of verdicts inside prose was read as no verdicts,
which stamped every row a zero-confidence leave and marked it judged; such
a reply now leaves the rows pending instead. The link and candidate judges,
which only add, keep the broader reading, as do the extraction passes,
lesson synthesis, outcome inference and session digests; since 2026-12-11
these judges and stages also read a bare JSON list, or a fenced answer
followed by prose, as the extraction passes already did, and nothing needs
changing for them. A reply whose JSON fails to decode keeps its decode
error at every judge.

### How the judges were measured

Which models judge reliably is measured, not assumed:
`evals/judge_ladder.py` scored the merge judge against ratified triage
verdicts
(`evals/results/judge-ladder-20260816.json`) and `evals/queue_judge_ladder.py`
scored every queue's judge against the 2026-09-02 blind-panel set
(`evals/results/queue-judge-panel-20260902.json`), simulating each auto gate.
Both ran the frozen Python judge path and were deleted with the other frozen
Python evals on 29 November 2026; their artifacts stay as the evidence.

The measured merge-judge configuration (2026-09-29) is `judge_url` pointing
at a Claude CLI shim, `judge_model: claude-opus-5-5`,
`judge_second_model: claude-sonnet-5-5` and `judge_mode: auto-reject`: on
that panel the pair's two-vote rejects supported `auto-reject`, its two-vote
accepts did not support `auto`, and GPT-6 models as the second opinion let
false rejects through the two-vote gate
(`evals/results/queue-judge-ladder-20260929-*.json`,
`evals/results/queue-judge-cross-20260929.json`). It is applied by
configuration; the shipped default stays `shadow`.

### Reconsideration and re-evaluation

Pending judgments are bound to the evidence and policy that produced them.
Changing the model, prompt, mode or supplied evidence invalidates an old opinion;
an in-flight reply cannot authorize an action on changed evidence. This does not
reopen a completed human decision. The Console's **Re-evaluate pending opinions**
button queues up to 32 opinions for the next sweep. Operators can use
`POST /api/graph/rejudge` with `{"queue":"all","limit":32}`; supported queues
are `merge`, `link`, `junk`, `curation` and `candidate`, with a total limit of
1–100. It queues work without changing automation modes or immediately calling
a model.

`GET /api/graph/proposal-evidence` is retired under
[D9 / Proposal A / B2r](../../rust/CUTOVER.md) (2026-10-23): the daemon
answers it with `501`. It had no caller and has no replacement.

New automatic rejections and pair dismissals also retain the evidence and policy
behind the decision. A bounded sweep can reopen them when those inputs change;
candidate dismissals follow their endpoint evidence, so unrelated memory traffic
does not refill the queue. A human confirmation keeps the decision closed.
Legacy decisions without this provenance remain closed, and completed merges or
deletions are never undone automatically. The Console shows the latest 20
graph automatic decisions and reconsiderations; older records remain in the durable
audit. Judge results include reconsideration counts even when no new model call
is needed. An unverified model identity defers a candidate or curation action
without repeatedly calling the model; explicit re-evaluation can retry it.

A duplicate retirement can be undone through the existing lesson/world restore
action. If an entity has both curated and other retired slots, restore a specific
attribute so each curated undo can validate and commit its complete pre-image.

Each graph finding reports whether it is unfiled, pending, already decided,
gated or requires manual review. These counts are mutually exclusive. A weak
connection, a test-like name or low edge confidence is not
by itself authorization to remove information. Those cases retain their reason
for review unless an existing, separately guarded maintenance path applies.

### Status blocks: need signal and queue health

The same need signal rides `memory_dream(action="status")` as the
`deep_dream: {recommended, reason, ...}` block — a harness-agnostic
nudge any MCP client can surface to its user when a triage session is
worth scheduling.

Beside it rides a `review_queue` block, the health of the queues that
Step C drains. It carries:

- `pending` counts for the merge, junk and link queues;
- the age of the oldest pending merge proposal (`oldest_merge_age_days`)
  and of the oldest one no judge has recorded a verdict on
  (`oldest_unjudged_merge_age_days`), and of the oldest pending link and
  junk proposal (`oldest_link_age_days`, `oldest_junk_age_days`);
- the configured mode of every judge (`judges_enabled`, `judge_mode`,
  `link_judge_mode`, `junk_judge_mode`, `curation_judge_mode`,
  `candidate_judge_mode`);
- `judge_failures`: for each judge (`merge`, `link`, `junk`, `curation`,
  `candidate`) whose last sweep failed, how many sweeps in a row
  (`consecutive`), the last error and when (`last_error`,
  `last_error_at`), and for a refused reply what to change (`next_step`).
  `last_error` is always one of the daemon's own phrases: an HTTP status, a
  time-out, a connection that was refused, failed or closed early, or a
  reply that was not only JSON; for anything else it points to the daemon
  log. The error's full text is only in the daemon log. A second or third
  opinion that fails counts for its judge, and `last_error` says which.
  After three failures in a row the sweeps leave the call that fails out
  until `retry_at`: for two sweep intervals from the end of the sweep, then
  twice as long after each further failure, up to an hour. Every other judge
  is still asked in each sweep, and so is the first opinion of a judge whose
  second or third one waits. Where that further model has the same address and
  key as the first, its failure is the whole judge's, and the whole judge
  waits. Where a second and a third opinion both wait, `retry_at` is the
  second one's time. A sweep that asks without an error clears it, and so does
  a daemon restart. A saved change of an Extractor, Dream or Deep dream
  setting starts the count again at the next sweep once the change counts, and
  while dreaming is switched off it is empty, because no judge runs;
- `attention: {needed, reasons, queues, seen}`, where `queues` names the
  ones that wait too long or hold too much, and `seen` those among them
  whose judge applies verdicts and has been through what is late;
- since schema v56, `judge_agreement`.

**`judge_agreement`** is how often each recorded judge vote agreed with the
decision a human (Console) or agent (`memory_graph_review`) later took on
the same row, over the last 90 days. It is the number a judge mode in
`shadow` is promoted to `auto` on. Its fields:

- Per queue (`merge`, `junk`, `link`) and per opinion (`judge`, `judge2`,
  `judge3`): `voted`, `agree`, `abstain` (a `leave`), `precision` and
  `by_verdict`.
- `merge.agreed_two` and `link.agreed_two` score the rows whose first two
  opinions agreed from distinct models at the two-vote gates
  (`judge_accept_min_confidence`, `judge_reject_min_confidence_2`,
  `link_two_vote_min_confidence`), what the two-vote gates would have
  applied.
- `merge.majority_three` scores the rows whose 2-of-3 majority cleared its
  gate, what the tiebreak would have applied.
- `scored` counts the decisions read, `labels` who took them. Decisions the
  judges applied themselves (`dream-judge`, `dream-auto`) are not labels,
  and `unattributed_links` counts decided link rows with votes but no
  `decided_by` (the Console and `memory_graph_review` attribute link
  decisions since 2026-10-18; earlier ones, and the dream's own retype pass
  before it was named, cannot be told apart).

"Distinct models" is the live gates' rule: a pair's two votes carry the
models their endpoints reported serving, those names differ and so do the
configured stamps; a majority needs both earlier served names known and a
third served by a model other than every name heard (the first two may
share one). A vote whose served name is unknown (an endpoint that named no
model) is never part of a pair, as the live gate refuses it. A first vote
recorded before v56 stamped it carries none, so its pair is not counted,
though the live gate, which reads the judging memo while the row is
pending, may still apply it until `review_rejudge` re-asks it.

The accept side also replays, from the audit row, the refusals the live
accept path applies whatever the votes say: an analyzer-filed or
`same-words` proposal, a name veto and a variant conflict are left for a
human, so they never count as what `auto` would have applied. Not replayed:

- the `low_differential` exclusion (computed from the evidence at judging
  time), so the accept side still counts a few rows `auto` would skip;
- the dismissed-pair check (`auto` closes such a row as a reject, and a
  human reject dismisses the pair itself, so it cannot be told apart
  afterwards).

A decided link row goes with either endpoint when a later junk delete
takes it, so such links are scored while both endpoints exist. Since
2026-12-11 a merge instead moves it onto the surviving entity with its
verdict and votes, so it is still scored, unless it would become a
self-pair (dropped) or duplicate a link proposal on the survivor's pair
(dropped when the verdicts match, closed when they differ).

Merge and junk votes come from the snapshot `merge_decisions.votes` keeps
from the moment of the decision (an accepted merge deletes its proposal
row), so decisions from before v56 are not scored; link votes stay on their
rows. The health block costs two aggregate queries plus that scan and never
fails the status call (a failure is an `error` field). The store-curation
listing is not counted: it is recomputed on demand and capped at
`curation_top_k` per store, so it cannot pile up.

**When attention is needed.** The merge, link and junk queues are each held
to the same two rules, and the judges to a third. Attention is needed when
any of them holds (`review_queue_alert_pending: 0` turns the first off,
`review_queue_alert_age_days: 0` the second):

- a queue reaches `memory.deep_dream.review_queue_alert_pending` proposals
  (default 500) in any mode;
- at least `review_queue_alert_min_pending` (default 100) proposals wait in
  a queue and one of them has waited longer than
  `review_queue_alert_age_days` (default 14), whether or not a judge has
  seen it. The reason says which it is: a judge that applies verdicts
  (`auto-reject` / `auto` for merges, `auto` for links and junk) but has not
  judged it, because it does not run, fails, has not come to it yet, or
  has to judge it again after its model or policy changed; one that has
  seen it without settling it, so that it waits for a further opinion or a
  person; or a judge that is `off` or in `shadow`;
- a judge has failed three sweeps in a row. The reason carries its last
  error, and until when the sweeps leave it out.

While it is needed, the session briefing (`GET /api/briefing`,
`pseudolife-mcp briefing`) and the SessionStart hook output carry one line
naming each waiting queue's count, oldest age and judge mode, each failing
judge, and the remedy (`/dream`, and for a judge that is off, in `shadow` or
behind, its mode or its endpoint); the plugin's hook, which reports the session's start source,
leaves it out on a resume or compaction.

Contested facts are not one of these queues: no judge settles them, and a
search marks each one for `memory_fact_resolve`.

The defaults come from the live bank: a triage settled the merge queue on
2026-09-02, and by 2026-09-29 it held 1,016 pending proposals (the merge
judge in `shadow` from 09-11) without anything saying so.

### Dry-run and apply

A dry-run (default) returns a preview of what it would change:

- re-scored edges;
- hard type-violation edges queued for supersession;
- exact-duplicate entity pairs an apply merges (`would_merge`), and pairs it
  files in the review queue instead (`would_merge_propose`);
- semantic link *candidates* across sessions (each with truncated context
  snippets; items the apply path would dedupe are flagged
  `already_proposed`).

Adding `apply=True` does three things, in order:

1. It dumps the five graph tables to a JSON forensic record under
   `data_dir/graph_snapshots/` (refusing with `snapshot_failed` if it
   can't).
2. It commits the self-clean (re-score + supersede violations + merge exact
   duplicates + delete empty junk).
3. It returns `candidates` for review.

The agent then drives Step C in the same session (see the `/dream` flow in
`examples/commands/dream.md`):

- judge each candidate from its snippets;
- post the real relations with `memory_graph_review(action="propose")` —
  they land in the review queue (`proposed_link` findings) for per-item
  accept/reject before anything reaches live edges;
- record clearly-distinct pairs with
  `memory_graph_review(action="dismiss_pair")` so they stop resurfacing.

**What merges without a verdict.** With `memory.deep_dream.auto_apply_safe`
on (the default), an apply merges two entities by itself only when they have
the same name in two spellings: letter case, quotation marks around the
whole name, and which single separator joins two words (white space or one of
`- _ / . :`) make no difference. `release 0.32.0` and `"Release-0.32.0"`
merge. Single quotation marks count when the name ends in a digit, because
the last one may be a unit (`'90s panel 6'`). Every other sign, every letter of every script, the word order and a
separator between two digits count, so `C` and `C++`, `Müller GmbH` and
`Möller GmbH`, or `1.2` and `12` stay apart. Names that share their words
but differ in one of these (`PR #2411` and `pr-2411` too) wait in the review
queue with the reason `same-words`, unless a merge veto refuses the pair (two
different versions, for example): those just stay two entities. The merge judge
does not accept a `same-words` row on its own. A pair that was already queued
for another reason (`write-dedup`, for example) keeps that reason, and in
`judge_mode: auto` two judges can accept it like any other. An apply never merges a pair
that was dismissed or rejected, and while two spellings of a name are told apart,
it merges no spelling of that name. The merge judge does not look at the other
spellings: in `judge_mode: auto` it can still accept a pair of them that was
queued for another reason. An apply files at most 20 new `same-words` pairs
per set of words; the rest follow in later applies, or sooner from the sweep's
own bounded slice of analyzer duplicates. A merge deletes one of the two entities;
only a backup brings it back.

**What is deleted without a verdict.** An apply deletes an entity with a
pending junk proposal when it holds next to nothing. It counts the links and
facts again as it deletes, and leaves an entity with an alias alone: an alias
is what a merge leaves of the entity it took in, so what is there may be the
other's.

**After an entity merge.** Since 2026-12-11 every merge (an accepted
proposal, the merge judge's accept, the exact-duplicate merge or the
Console's manual merge) moves each pending merge and link proposal naming
the folded entity onto the survivor under a new id, or closes it when it
cannot move (for example when it would become a self-pair or duplicate
another proposal; a pending junk proposal on the folded entity is always
closed). Each move or close writes a `merge_decisions` row with status
`moved` or `closed` that keeps the old votes, and neither counts as an
accept or a reject. A moved proposal shows no votes and is judged afresh,
because votes on the old pair say nothing about the new one. Accepting or
rejecting an old id answers `not_pending`, so list again
(`memory_graph_review(action="list")`) and decide on the new ids.

Where both entities held the same link and one copy had been removed, a link
that was stated by a user or accepted in the review (origin `user` or
`action`) stays, and one marked `agent` goes. The result is the same
whichever name the merge keeps.

See [the deep-dream runbook](../runbooks/deep-dream.md) for the operator
procedure.

### Keeping the queues clean

A duplicate finding whose two names are a source file and its own bare stem
(`band.py` ↔ `band`) now arrives with `action: "relate"` and a
`suggested_relation` (`implements`) instead of forcing merge-or-dismiss:
the concept usually has identity the file does not, and several files can
realize one role, so merging asserts something false and dismissing throws
a real relationship away. Settle it with one call —
`memory_graph_review(action="relate", src=<file>, relation="implements",
dst=<concept>)` writes the edge *and* dismisses the duplicate pair — or
one Relate button in the Console's Review view, which does the same.

**Draining the quarantine.** Quarantined edges are almost all untyped
`related-to` co-mentions, and about half of them name a real relationship
that merely got the wrong label. Each dream therefore re-asks the extractor
to *type* up to `memory.dream.retype_quarantined_max` quarantined pairs
(default `3`), showing it only the notes where both entities co-occur. A
pair that comes back with a real relation is filed as a fresh review
proposal — a retype is a second guess on suspect material, so it never
writes a live edge — and the untyped original is rejected either way, so
the queue drains instead of accumulating. The pass runs even on a dream
with no backlog (the quarantine grows fastest when dreams are rare),
no-ops on an empty quarantine, and reports
`retyped: {considered, retyped, settled}` from `memory_dream(action="run")`.
Set `0` to disable.

**What no longer reaches the graph.** Five sources of review-queue noise
were closed at the write path rather than cleaned up afterwards: dotted
pseudo-entities minted when an extractor read a flattened
`entity.attribute` vocabulary hint as a name; the `<artifact> <aspect>`
nodes `memory_outcome` mints, which shared nearly every token with the
artifact they mentioned and so dominated the duplicate and orphan
findings; merge proposals pointing *at* a contentless entity, now that
fold direction ranks on facts as well as degree; edges to git branch
names, which typed as unknown — and therefore as neutral — and sailed past
the confidence floor; and merge proposals for name-shape false-positive
classes — a broader name paired with a date/run-tag-stamped event node,
and sibling ids differing only by numeric tokens (`CT200`/`CT400`) or the
pre/post pair — vetoed at both filing sites, with the rules gated by a
replay of the 2026-08-11 full-queue triage (they suppress 12 of that
pass's 101 rejected proposals and none of its 38 accepted ones).

Two more queue-quality knobs shape what gets proposed at all. Link
candidates skip pairs whose evidence-support overlap exceeds
`memory.deep_dream.max_support_overlap` — measured as **containment**
(`|shared| / min(|a|,|b|)`), a stricter test than the Jaccard ratio the
same number would suggest — and exclude pairs with a pending link proposal
or a junk-flagged side before top-k selection, so the queue refills with
new work instead of settled work. The trace-less-entity fallback scan is
capped at `memory.deep_dream.max_fallback_mentions` (default 30) per
entity; trace-backed mentions are never capped.

## Consolidation workflow (agent-driven dedup)

Long-running banks accumulate near-duplicate memories — the same fact
phrased five different ways across five sessions. The literature on
agent memory ([HiMem 2026](https://arxiv.org/abs/2601.06377);
[MIRIX 2024](https://arxiv.org/abs/2507.07957); the
[ICML 2025 position paper](https://arxiv.org/abs/2502.06975)) calls
consolidation — turning episodes into reusable semantic notes — *the*
most-important under-implemented capability of long-term LLM memory.

The dream pass (the extractor sidecar) handles fact extraction server-side,
but the server can't borrow *Claude's* judgment mid-call (Claude Code
doesn't yet expose MCP sampling — see
[feature request #1785](https://github.com/anthropics/claude-code/issues/1785)),
so near-duplicate cleanup is surfaced as clusters for Claude to consolidate
deliberately. Both tools are in the `full` tier: if the client does not list
them, call `memory_toolset(action="expand")` until it reports `full`.

```python
memory_consolidation_candidates(query="MCP transport choice", top_k=20)
# → {clusters: [{cohesion: 0.84, size: 3, members: [<entry>, ...]}, ...]}

memory_consolidate(
  entry_ids=[101, 102, 103],  # selected member IDs from the candidates above
  new_text="MCP transport is stdio — chosen over TCP to avoid port conflicts.",
  tags=["consolidated"],
)
# → {superseded_count: 3, new_memory_stored: true, ...}
```

Pass the selected member IDs rather than copying their text. All targets
must resolve before any changes; a missing, retired or ambiguous target
returns a no-op with diagnostics so the caller can reload the candidates.
Legacy `replaces=[...]` requires unique exact text and does not fall back to
similarity.

The clustering is deterministic greedy: highest-relevance entry seeds
the cluster, any unclustered candidate whose cosine with the seed
clears `min_cohesion` (default 0.6) joins, cohesion is the mean
intra-cluster cosine, clusters are sorted by `cohesion × size`. Cost
is O(N²) within the candidate pool, bounded to `top_k` candidates.
Retired entries are excluded before candidate limits and clustering.

`memory_consolidate` reuses the supersession machinery so the
predecessors stay in the bank but rank below the canonical note —
the audit trail survives but retrieval defaults to the current
phrasing. Useful idiom: tag the consolidation with `["consolidated"]`
so you can later scan with `memory_search(..., tags=["consolidated"])`
to see what's been distilled.
