# Tools

The tools that Pseudolife serves to an agent over MCP: which of them an
agent sees, what each one does, and how an agent uses them in a session.
Part of the [user guide](../../README.md#documentation).

Each tool returns plain JSON. The descriptions that an agent reads to
decide when to call which tool are in the daemon's catalogue,
`rust/daemon/src/mcp/tools.jsonl`. Views of whole tables are not tools:
they are in the [Cortex Console](console.md).

## Which tools an agent sees

Three visibility tiers, `minimal` (10 tools), `core` (24) and `full` (38),
each including the one below, are filtered per principal at `tools/list`.
The Docker stack's default tier is `core`. The filter hides
tools without blocking calls, but a client that calls only tools it
discovered (Claude clients do) needs its principal (the named bearer-token
identity, or the writer id for single-token installs) to step its tier up
before it calls a hidden tool: `memory_toolset(action="expand")`, repeated
until it reports the tier it needs. A direct caller can call an unlisted
tool. Defaults, the mapping per client, and deployments with a weak model:
[Configuration: toolset tiers](configuration.md#toolset-tiers).

## The tools

| Tool | Purpose |
|------|---------|
| `memory_store(text, source?, tags?, origin?, episode?, authority?, distortion_tolerance?)` | Remember one durable fact / decision / observation (canonical facts reach the cortex via the dream pass or `memory_fact_set`); `authority`/`distortion_tolerance` label the speech act and how exactly it must survive — `auto` (default) is a deterministic form heuristic, no model call, and both labels are inherited through supersession unless restated |
| `memory_search(query, top_k?, filters..., rerank?, bm25?, explain?, verbose?)` | Associative retrieval; canonical `cortex` facts surface ahead of recall hits, each dated (`asserted_at` / `last_confirmed` / human `age`, plus `stale` when it has rotted); `explain=True` attaches a ranking trace |
| `memory_recent(n?, sources?, episodes?, tags?, verbose?)` | Newest stores, timestamp-ordered (debug + session catch-up) |
| `memory_supersede(old_text?, new_text, entry_id?)` | Correct the selected entry by ID, or one unique exact-text match; ambiguous/missing targets fail closed. Keep the old entry as history; `derived_flagged` names canonical facts built on it (flagged, never rewritten) |
| `memory_reinstate(entry_id, operation_id, expected_..., evidence_packet_sha256, reviewer_ids, reason)` | Reinstate one independently reviewed retired entry under its durable ID; Postgres-only, named-principal, exact-preimage, append-only and idempotent. Refuses outstanding source corrections and never confirms derived cortex facts |
| `memory_forget(scope, ...)` | Forget from one store: `memory` and `fact` hard-delete; `world` and `lesson` retire the slot with an audit row, reversibly (filters and the bulk-delete confirmation: details below the table) |
| `memory_stats()` | Store occupancy, hit rates, totals |
| `memory_agents(action?, project?, task?, status?, lease?, worktree?, repository_id?, path?, expect?, children?, park_reason?, park_needs?, park_clear_by?, park_resume?, park_expires?, name?)` | Experimental peer awareness or update of the caller's registered context, on by default for authenticated installs ([coordination](configuration.md#experimental-agent-coordination)): `list` peers, `update` your own row, `claim`/`release` an advisory lease or file claim (details below the table) |
| `memory_message(action, to?, text?, request_id?, reply_to?, after?, message_id?, clears?, urgent?, limit?, peer?, ack?)` | Experimental addressed mail: `send`, non-destructive `receive`, explicit recipient `ack` and read-only `history`; requires authenticated adapter binding, remains outside memory retrieval, and never grants user approval (addressing, receipts and the `wake` decision: details below the table) |
| `memory_get(entry_id)` / `memory_reinforce(entry_id)` | Dereference a memory id to its full episode (+ `consolidated_into`); reinforce it after finding it useful |
| `memory_fact_get(entity, attribute, verbose?)` | The one CURRENT canonical value at a slot (+ parked contenders); on an empty slot returns ranked `candidates` (same-entity, then similar slots); aged/contested facts carry a ready-made `correct_with` call (as do `memory_search` / `memory_world_search` hits) |
| `memory_fact_set(entity, attribute, value, origin?, confidence?, episode?, freshness_class?, authority?, distortion_tolerance?)` | Assert a canonical fact deliberately (insert / confirm / supersede / contest); `freshness_class` (`auto` default) says how fast the slot rots — `auto` infers it from the entity's kind; `authority`/`distortion_tolerance` (`auto` = deterministic form heuristic, no model call) inherit the slot's labels unless restated |
| `memory_fact_resolve(entity, attribute, accept)` | Settle a contested slot — adopt (`true`) or discard (`false`) the contender |
| `memory_set_add(entity, attribute, member)` / `memory_set_remove(entity, attribute, member)` | Add/confirm or retract one member of a set-valued slot (many concurrent values, e.g. tags — not one NOW value); a scalar there converts to a set one-way on first `memory_set_add`, except a number-led aggregate scalar ("32", "$1,500"), which is protected — the add parks as a contender instead. Read with `memory_fact_get`, which returns `{kind: "set", members, removed}` for these slots |
| `memory_history(entity, attribute?, as_of?)` | With `attribute`: version timeline at a slot, with writer/temporal stamps; `as_of` (ISO-8601 or epoch seconds) keeps only the versions written by then. Without: the entity's causal chain — dated fact/entry/edge/lesson events ("what led to X") |
| `memory_world_set(entity, attribute, value, source_url?, ...)` | Assert a cited WORLD fact (external knowledge; age-decayed trust by freshness class) |
| `memory_world_search(query, top_k?, verbose?)` | Search world facts — each carries `effective_confidence`, a `stale` flag, and its citation |
| `memory_outcome(task, outcome, about?, detail?, polarity?, episode?, used_ids?)` | Record a procedural outcome signal (`success`/`failure`/`correction`); the dream distils signals into lessons. `used_ids` names the search hits the work actually turned on — each credits every `retrieval_events` row in the session window that served it with a `retrieval_uses` label (`used_via=outcome`), the relevance label of that hit; the search must be in the same session and within `use_window_seconds`, or nothing is credited |
| `memory_lesson_search(query, top_k?, verbose?)` | Recall learned lessons for the task at hand — heed `polarity` `-` dead-ends; `re_verify` flags lessons whose subject facts changed since |
| `memory_dream(action, limit?, commit_token?, apply?, snippets?, run_id?)` | Drive the dream: `status` / `pull` / `commit` / `run` / `runs` / `rollback` / `deep` (details below the table) |
| `memory_graph_review(action?, proposal_id?, proposal_ids?, proposals?, scope?, src?, dst?, relation?, store?)` | Work the review queue: `list` / `propose` / `relate` / `dismiss_pair` / `dismiss_slot_pair` / `restore_slot` / `accept_link` / `reject_link` / `accept_merge` / `accept_junk` / `reject_entity` (details below the table) |
| `memory_session_title(title, episode?)` | Name THIS session's auto-opened episode (default titles are generic); `episode` is your session handle from the briefing — concurrent sessions share one HTTP connection, so pass it to land the rename on your own episode |
| `memory_episode_start(title, hint?, episode?)` / `memory_episode_end(episode?)` | Open/close a nested sub-episode for a substantial task; entries stored while open carry its id; `episode` is your session handle so the nest/pop lands in your own tree when several sessions run concurrently |
| `memory_episode_summary(id)` | Stats + tag/source distribution + recent entries within an episode |
| `memory_consolidation_candidates(query?, episode?, ...)` | Cluster near-duplicate memories. Use a full episode ID for `episode` to limit candidates to one episode. A short session handle matches nothing. |
| `memory_consolidate(replaces?, new_text, source?, tags?, entry_ids?)` | Replace selected entries with one canonical note; validate every ID (or unique exact text) before any changes |
| `memory_graph_relate(src, relation, dst, ...)` | Assert a typed edge (closed relation vocabulary; re-assertion bumps confidence) |
| `memory_graph_unrelate(src, relation, dst)` | Retract an edge (superseded, kept for audit) |
| `memory_alias(entity, alias)` | Bind an alternative name to an entity, so that facts and graph lookups under either name reach the same node |
| `memory_graph(entity, depth?, include_facts?, to?, relation_filter?)` | Entity neighborhood (≤3 hops) with derived transitive/inverse edges and an `EXTRACTED/INFERRED/AMBIGUOUS` provenance tag on each asserted edge; `to` returns the shortest path between two entities |
| `memory_recall(query, hops?, top_k?, verbose?)` | Multi-hop retrieval for relational questions; `low_confidence: true` → fall back to `memory_search` |
| `memory_relation_define(name, description, ...)` | Grow the closed relation vocabulary (deliberate, rare act) |
| `document_ingest(path, source?)` | Index a file (text, Markdown, HTML or PDF) from the daemon's documents directory (Docker: `~/.pseudolife-mcp/documents`, passed as `/documents/<name>`) verbatim in the reference bank — the lossless complement to agent-side distillation ([division of labor](memory-model.md#background-documents--the-reference-bank)) |
| `document_search(query, top_k?)` | RAG search over the reference bank only |
| `memory_toolset(action)` | Check or change this principal's visibility tier: `status` / `expand` / `collapse` |

Five rows above are summaries. The rest of what those tools do follows.

### `memory_forget`

- Scope `memory` selects by text/substring/source/episode/tag. Several
  filters narrow the match (AND across kinds, like `memory_search`).
  Supply `episode` only to select notes from one episode. It takes the
  full episode ID. A short session handle matches nothing.
- In scope `memory`, a match over `memory.delete_confirm_threshold` entries
  (default 20) is refused with `would_delete` until the call repeats with
  `confirm_bulk=true`.
- Scopes `memory` and `fact` hard-delete.
- Scopes `world` and `lesson` (by entity/attribute) retire the slot with an
  audit row, reversible via `memory_graph_review(action="restore_slot")`.

### `memory_agents`

- It lists peers active within the hour (three hours while their client
  is still connected), each status with its age and a stale flag past two hours, and
  counts the rest as `idle_omitted`.
- Each row is listed by its session's `name`: the one the agent set with
  `name`, else the title its client sends (the native client sends
  none), else its `memory_session_title`, else its label and short id
  ([board names](configuration.md#board-names-and-finding-a-session)).
- `update` sets project, task, status, `name`, `expect` (seconds until
  the status is overdue), `children` and the park record.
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
  ([exact repository file claims](configuration.md#exact-repository-file-claims)).
- Unknown episode scope stays unknown, and activity is not a resource
  reservation.

### `memory_message`

- `send` needs `text`, a new unique `request_id`, and `to` or `reply_to`;
  reuse the id
  only to retry the identical send after an uncertain result. It goes to
  one agent (its id, or a unique prefix of 8+ hex characters), to
  `project:<name>` or to `all` (every attached, non-idle peer; one request
  id for the burst, a receipt per recipient; a burst to more than 50
  recipients is refused).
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
  - other mail rings a parked peer only when it comes from the clearer
    that the park names (or the park names `anyone`), clears what the
    peer declared it needs, or is `urgent`;
  - other mail rings a peer parked `done` only when it is `urgent` and comes
    from a listed maintainer principal or the park's named clearer;
  - other mail rings an idle peer that has not parked only when it is
    `urgent`; plain mail waits for its next turn
    ([park records and wake](configuration.md#park-records-and-the-wake-decision)).

### `memory_dream`

- `pull` returns a `commit_token`, and `commit` takes it. The older
  `cursor` parameter is retired: a `commit` with only a `cursor` is
  refused (`legacy_cursor_unsupported`).
- `run` uses the server-side extractor.
- `runs` is the audit trail of recent passes.
- `rollback` reverts the newest remaining pass, including a failed or interrupted one.
  What you or an agent wrote after that pass stays, and the answer names it
  ([details](dreaming.md#dream-runs--audit-and-rollback-schema-v27)).
- `deep` is the full-corpus graph consolidation. It is a dry run unless
  `apply`, which snapshots the graph tables first. `snippets=false` omits
  candidate evidence. Responses carry evidence-enriched `merge_proposals`
  for near-duplicate triage, with long lists capped and their full counts
  under `truncated`.

### `memory_graph_review`

- `relate` links a pair *and* marks it as no duplicate in one call, both or
  neither. The analyzer then stops proposing the pair. A merge proposal that
  is already queued for it stays pending.
- Merge/entity decisions are audit-stamped `decided_by=agent` over MCP,
  `human` via Console.
- `list` takes `scope=<memory source>` (the project scope of the Console's
  Graph and Review views) to keep only analyzer findings whose entities
  carry that source. Queued proposals (`proposed_link` / `merge_candidate`
  / `junk_candidate`) always list. Omit it or pass `"all"` for everything;
  it is not a finding-kind filter.
- `proposal_ids` settles many id-actions in one call, each on its own: an
  error is reported beside its id, and the other ids keep their results.
- An entity merge moves the pending proposals that named the folded entity
  onto the survivor under new ids, without their votes (or closes them with
  an audit row), so an id-action answering `not_pending` means list again.
- `restore_slot` undoes a `memory_forget(scope="lesson"/"world")`
  retirement: `store` + the retired `entity|attribute` key in `src` (or a
  bare entity to restore every retired aspect).
- In the slot keys `restore_slot` and `dismiss_slot_pair` take, a literal
  `|` inside an entity or attribute is spelled `%7C`; the one bare `|`
  joins the two halves, and a key with more than one bare `|` is refused.

## Compact results

The five recall-path tools return **compact entries** by default, because
result payloads are agent context on every retrieval; search and recent
entries keep their write `date`. `memory_fact_get` likewise drops
bookkeeping keys from its record. Pass `verbose=true` for full metadata.
The setting is `memory.mcp.compact_payloads`
([Configuration](configuration.md)).

## Using the tools

`memory_supersede`, `memory_forget` and `memory_graph_review` are in the
`full` tier: where an agent does not list them, it first calls
`memory_toolset(action="expand")` until that reports `full`.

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
targets change nothing. Superseding or consolidating notes also removes
their dated events from search. The result gives `events_invalidated_count`
when it hides any.

**Hygiene** — `memory_forget` takes a scope:

- **`memory` and `fact` scopes hard-delete.** One exception: a session
  digest that matches together with ordinary notes is kept as retired
  history.
  - At least one filter is required for scope `memory`, preventing
    accidental wholesale deletion.
  - Several filters narrow the match, so `text="probe", source="status"` is
    the probe entry in that source, not the whole source.
  - A match over `memory.delete_confirm_threshold` entries — default 20,
    `0` disables — is refused with `would_delete` until the call repeats
    with `confirm_bulk=true`.
  - Forgetting an entry also retires dream links and lessons that depended
    on it alone, and each current or contested fact whose
    every supplying note is forgotten or no longer current and nobody wrote
    or confirmed by hand
    (`memory_fact_set`, `memory_set_add`, `memory_fact_resolve`, the
    Console), keeping them as history and naming the facts under
    `facts_retired` (the first 20) with `facts_retired_count`; it retires
    the affected session digests and queues a new one for each session
    that still has notes.
  - A link can also have support without a recorded note. For example, if
    you use `memory_graph_review(action="relate")` and a dream later finds
    the same link in a note, forgetting the note leaves the link in place.
    This also works in the other order and across a merge.
  - If a dream repeats a link without recording a source note, the link
    stays even after you forget all its recorded notes. This can happen
    when the dream spells a name differently from the note. To remove
    the link itself, use `memory_graph_unrelate(src, relation, dst)`.
    On upgrade to v63, links that already have recorded notes keep the
    old rule. The bank cannot reconstruct other support they may have had.
  - Forgetting a note deletes the dated events that name it as their
    source. Forgetting a replacement clears its preview on older notes
    once no other note holds the same text. Those older notes stay
    superseded. The result includes `events_deleted_count` and
    `previews_cleared_count` when the respective counts are positive.
    These changes apply to new corrections and deletions. Upgrading leaves
    events and previews from earlier operations untouched.
  - Earlier lessons and the audit history of reinstatement decisions can
    still contain the text. Forgetting cannot recall prompts already sent
    or erase bytes from PostgreSQL dead tuples, write-ahead logs or backups.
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
- **Forgetting a personal fact** removes the requested slot's history,
  dream undo rows, source links, correction warnings and supersession
  log entries. Omitting the attribute covers that entity's slots.
  - With tracing on, the bank keeps the note numbers from the slot's
    saved traces. If a retry attributes a claim for that slot to one of
    those notes, the dream skips the claim. These numbers alone neither
    warn on a new value nor prevent reinstating the note.
  - A correction signal is deleted when the slot and the complete change
    match the saved facts or the log. Identical signals, even those
    entered by hand, go too. A signal can outlive both records of the
    change and then cannot be matched. Earlier lessons, prompts already
    selected for a dream and backups can still contain the values.
  - The result reports positive counts in `log_entries_deleted_count`,
    `signals_deleted_count`, `traces_deleted_count` and
    `journal_entries_deleted_count`. These changes apply to new deletions.
    An older daemon may refuse to reinstate the note or process it again.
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
[reranking, BM25, abstention, and trace debugging](retrieval.md)
· [episodes + tags](episodes.md#episodes--tags)
· [canonical facts, contenders, world facts, lessons](memory-model.md)
· [the consolidation workflow](dreaming.md#consolidation-workflow-agent-driven-dedup).

## Capabilities at a glance

| Capability | Status |
|---|---|
| Transport | Streamable-HTTP MCP daemon (`/mcp`); the installer registers the stdio shim (per-session identity); a client that speaks HTTP directly has to send its own bearer |
| Storage | Postgres 18 + pgvector (source of truth, ingested documents included since v57) |
| Associative store | Flat similarity store (default since the 2026-08-15 measured verdict; the 8-tier banded presets were retired on 2026-11-02); hybrid dense + BM25 ranking (BM25 on by default); contradiction detection admits potential updates, including a deterministic slot-identity path regardless of embedding similarity, while retaining earlier source notes; whole-note supersession requires an explicit replacement operation |
| Canonical-fact cortex | Single-writer: LLM dream pass + `memory_fact_*` (regex auto-promote opt-in, default off) |
| Set-valued slots | `memory_set_add` / `memory_set_remove` for many-current-value slots; one-way scalar→set conversion, aggregate scalars guarded (park as contender); an `assistant`-origin add cannot convert or join another tier's set, and cannot retract another tier's member |
| Provenance contenders | Tier-rank guard `user > action > agent > assistant`; `memory_fact_resolve` |
| Fact currency | Every cortex fact is dated (`asserted_at` / `age`); `freshness_class` (`evergreen` / `slow` / `volatile`) decays `effective_confidence` and flags `stale`. Left `auto`, the class is inferred from the entity's kind (schema v24 `entity_kinds`) — only `system` entities can rot; artifacts and concepts stay evergreen |
| Write-time labels | `authority` (`directive` / `observation` / `quoted` — the speech act, orthogonal to the `origin` tier) and `distortion_tolerance` (`constraint` / `procedural` / `belief` / `preference` / `episodic`) on entries and facts, set at write time (explicit, or a deterministic heuristic under `auto`) and inherited through supersession unless restated. A `constraint` source is carried verbatim through the dream (with a post-dream guard) and pinned ahead of cosine in `memory_search`'s cortex block and `memory_recall` when the query names its entity; a `quoted` source is low-trust for the two-man rule (schema v35) |
| Knowledge graph | Typed entities/edges, a closed relation vocabulary (extended only with `memory_relation_define`), on-read closure (Postgres, read model built in the daemon, no AGE/Cypher) |
| World cortex | `memory_world_*` — cited external facts + age-decayed freshness (manual ingest) |
| Procedural memory | `memory_outcome` (signals) → dream-synthesised lessons via `memory_lesson_search`; `prefers`/`avoids` graph edges; single-writer |
| Sense of time + multi-writer | Per-write stamp (tx/valid time, HLC ordering, writer/session); `memory_history`; relative `age` on reads; one serialised writer, with a dormant per-slot `version` column for optimistic concurrency (not selectable yet) |
| Episodes + tags | Session episodes daemon-owned, keyed by a resolved session identity; hook eager-open or lazy-open on first store + idle reaper + prune-empty + resume-after-reap; nested sub-episodes with subtree-expanded recall; multi-valued `tags=[...]` |
| Session briefing | SessionStart hook injects a short memory core, then lessons + verified world facts + last-session recap, once per conversation (resume/compact get the episode handle, a pointer to the briefing and the session's own handoff); the plugin's per-turn note speaks only when lessons or other sessions' status notes changed (`pseudolife-mcp briefing` adds the unsure-graph section) |
| Consolidation | `memory_consolidation_candidates` + `memory_consolidate` |
| Optional components | Cross-encoder reranker (`rerank=True`): the Rust daemon provisions its one pinned reranker with its models, and a configured reranker model other than that default makes a Python-daemon host's move to Rust refuse before the backup, naming the setting |
| Web console | Cortex Console at `/ui/` — health/stats, fact review + history, 3D graph and review queue, search/trace, coordination board, config editor (read-mostly, token-gated like `/mcp`) |
| Schema version | v63 (Postgres meta version). Migrations run on daemon start and need no step from you, **except v25**: the `vector(384)`→`vector(1024)` move is not additive, so the daemon refuses to start against an older-dimensioned bank until you re-embed it with the v0.23.1 release ([runbook](../runbooks/embedding-v25-migration.md)); [full version history](configuration.md#schema-version-history) |
