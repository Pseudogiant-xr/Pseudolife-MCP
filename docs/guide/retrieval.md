# Retrieval — search, recall, and the knowledge graph

How `memory_search` ranks, the optional reranker and BM25 channels,
abstention, ranking-trace debugging, multi-hop `memory_recall`, and the
knowledge graph it walks. Part of the [user guide](../../README.md#documentation).

## Asymmetric query and document encoding

Since schema v25, the default embedding backbone (`Qwen/Qwen3-Embedding-0.6B`)
is instruction-asymmetric:

- **Queries carry a prefix.** `memory_search` and every other retrieval
  probe (cortex/world/lesson search, recall seed queries) encode the query
  text with an instruction prefix (`EmbeddingConfig.query_prefix`) that
  stored documents never carry.
- **Stored text is bare.** Entries, fact/world/lesson claim text, and
  slot/entity-name embeddings are all encoded bare, and every
  stored-to-stored comparison (dedup, curation, alias candidates, the
  surprise gate) stays bare on BOTH ends.

Two distinct threshold effects follow, and they should not be conflated:

- The `min_score` 0.2/0.25 recall floors gate a prefixed-query-to-document
  cosine rather than a doc-to-doc one — their *semantics* shifted, not just
  their scale, and they read somewhat more conservative at the shipped
  defaults.
- By contrast, `alias_candidate_min_cosine`, `curation_min_similarity` and
  the surprise gate remain doc-to-doc comparisons whose cosine
  *distributions* merely shift with the new model.
  `alias_candidate_min_cosine` was recalibrated from live data on 2026-09-29
  (0.5 to 0.7; see the CHANGELOG entry and
  `evals/results/merge-detector-replay-20260929.json`); the others are left
  unrecalibrated pending live data.

See
[Configuration](configuration.md#built-in-defaults-tuned-for-claudes-use-case)
for the config fields and the
[schema version history](configuration.md#schema-version-history) for the
v25 cutover itself.

Explicit corrections do not use a similarity threshold: `memory_supersede`
and `memory_consolidate` select entry IDs, or unique exact text for legacy
calls. The earlier embedding fallback has been removed so a failed lookup
cannot redirect a correction to a different note.

## Cross-encoder reranking

```python
memory_search("which python testing framework do we use", rerank=True)
```

After the bi-encoder retrieval builds the top-N candidate set, run
`cross-encoder/ms-marco-MiniLM-L-6-v2` over each `(query, candidate)`
pair and fuse the resulting relevance score with the bi-encoder score:

```text
final = fusion_weight * sigmoid(ce_score) + (1 - fusion_weight) * original
```

The default `fusion_weight = 0.7` leans on the cross-encoder but
preserves enough of the bi-encoder signal that source / supersession
multipliers (and the recency boost, where you turned it on) still nudge order
on near-ties. Off by
default — enable per call with `rerank=True`, or globally via:

```yaml
memory:
  reranker:
    enabled: true
    model_name: cross-encoder/ms-marco-MiniLM-L-6-v2
    top_n: 20            # maximum combined pool size for reranking
    fusion_weight: 0.7   # 1.0 = pure CE, 0.0 = pure bi-encoder
```

Reranking scores the whole combined memory/reference pool or skips it.
If the pool exceeds `top_n`, search preserves its original scores and order
and reports `candidate_budget_exceeded` in the reranker parameters and trace.
This bounds model work without treating fused scores and unscored originals
as comparable. A widened candidate pool or large `top_k` can trigger this
fallback; increase `top_n` deliberately if that additional work is wanted.
Reserved reference slots remain available in either case. The parameters
also record `candidate_count`, `scored_candidates`, and the
`complete_pool_or_skip` scoring policy.

The daemon provisions its pinned reranker model with the embedding model
at install or first start, and loads it in the background when it starts
(without holding up readiness). Reranked calls cost ~10 ms per reranked
candidate on CPU (≈ 200 ms wall-clock added to a top-20 search). A
`reranker.skip_margin` skips the pass when the top-2 bi-encoder gap is
decisive. If the model fails to load, the reranker disables itself for the
life of the daemon, logging why, and retrieval falls back to bi-encoder
ranking — search never breaks because of an optional component.

`memory_search(..., rerank=True, explain=True)` surfaces the per-candidate
`original_score`, `ce_score`, and `fused_score` under `trace.reranker`
so you can see exactly how the cross-encoder reshuffled the
bi-encoder ordering.

## BM25 hybrid retrieval

**On by default since 2026-07-25** — pass `bm25=False` to opt out of a
single call. It shipped disabled for a year, which meant every published
retrieval number measured the dense pool alone.

```python
memory_search("process_chunk_v2")
memory_search("ship blocker for v9.42.0")
```

Dense embeddings (Qwen3-Embedding-0.6B by default) are great for *semantic*
similarity but can underweight tokens with no real semantic neighbours — function
names, version strings, error codes, hex hashes. BM25 is the classic
sparse-lexical scorer (Okapi BM25 with Lucene-style IDF) that weights
tokens by inverse document frequency, so rare-but-exact tokens count
for a lot. The BM25 pool runs in parallel with dense retrieval and
fuses with weighted score-sum:

```text
final = dense_score + weight * normalized_bm25_score
```

Entries already in the dense pool get *boosted*; entries only BM25
found enter at `weight * normalized_bm25` (intentionally below a
typical dense hit so semantic recall still drives ordering). The
tokenizer keeps underscored identifiers and dotted version strings
whole, lowercases everything, and filters a tiny stop list.

Since 2026-07-30 the same channel is also *available* for **cortex fact
retrieval** (the facts that `memory_search` lists first), but ships **opt-in**
(`memory.bm25.cortex_enabled = false`) — unlike the turn pool. The per-call
`bm25` argument does not reach the facts. The pre-registered A/B that decided this
(`evals/results/bm25-ab-confirmation.json`, `_s` haystacks, reproducible
server, rag arm as byte-identical control): the fusion changed 56/78
served fact contexts yet moved **nothing end to end** — cortex accuracy
0.179 and cascade 0.423 in both arms — and cost ~1 question on the
oracle regression-gate slice. Lexical gaps in fact retrieval are real
but the abstentions trace to fact *coverage*, not ranking, so the
default stays honest to the measurement. When enabled, the fusion is
identical to the turn pool's, run over each fact record's composed
`entity — attribute: value` text — per member record for set-valued
slots, so an exact member name can rank on its own; grouping into one
set entry happens after fusion — with one deliberate difference:
lexical fact hits gate on the normalised `bm25.min_score`, *not* the
caller's dense `min_score` floor, so an exact-name query can rescue a
fact the embedder under-scores (useful on identifier-heavy corpora —
agent-trajectory content is where this channel earned its keep in the
LME-V2 smoke).
Configure globally with:

```yaml
memory:
  bm25:
    enabled: true
    k1: 1.5       # term-frequency saturation
    b: 0.75       # length-normalisation
    weight: 0.3   # contribution to the fused score
    top_n: 20     # how many BM25 hits to consider
    min_score: 0.1  # floor on normalised BM25 (drops noise)
```

No external service or stored index: the scorer is built into the daemon. It
splits a note into words once, when a search first needs them, and keeps them
in memory with the note while it runs; each query then counts over the notes it
may return.

`memory_search(..., bm25=True, explain=True)` records per-hit `raw_bm25`,
`normalized`, and any BM25-only injections under `trace.bm25`.

## Abstention & confidence floors

`low_confidence: true` means **nothing matched**: search served no entry
and no cortex fact cleared `memory.cortex.guard_min_score`.
It is not an answerability signal. Over 1,072 real agent searches
(2026-09-06 to 2026-09-25) it fired on none of them: all but one served
entries, and that one served cortex facts. A question whose answer is not
in the bank still returns close-scoring hits. The 2026-09-23
review's four in-domain absent-answer probes topped out at dense cosine
0.43-0.64, inside the range of real hits (median top cosine 0.61 across
those agent searches). Judge the hits; do not read a served result as a
found answer.

`memory.search_confidence_floor` (default `0.0`, off) adds a score test:
above zero, `memory_search` also returns `low_confidence: true` when the
top served score (the fused score, not the raw cosine) is below the floor
**and** no cortex fact clears the guard. **No value is calibrated for the
current embedder.** Until 2026-09-25 this page recommended
`guard_min_score = 0.65` + `search_confidence_floor = 0.70`, a pair
measured on the MiniLM embedder (2026-06-19). On the agent searches above
that pair would flag 26% of searches, including 20% of the searches whose
hits the agent then reported using, and it caught 3 of the 4 absent-answer
probes (`evals/serving_policy_replay.py`, removed with the Python engine; artifact
`evals/results/serving-policy-replay-20260925-r3.json`). Leave both knobs at
their defaults until a real answerability signal exists.

The LongMemEval retrieval replay cited below measured the frozen Python engine.

`memory.cortex.guard_min_score` (default `0.2`) decides which cortex facts
are served at all (a LongMemEval retrieval replay showed the old `0.3`
floor served *zero* facts for 60% of questions, because terse fact
embeddings rarely score 0.3 against a natural-language query even when
they are the answer, while going below 0.2 measurably hurt by diluting the
context with weak facts). Any served fact suppresses `low_confidence`.

The dense relevance floor, `memory.search.min_score` (default `0.25`), is a
different knob: a dense candidate below it never enters the pool. On the
same agent searches the weakest served dense hit was at cosine 0.39 at
the 1st percentile, and below 0.30 in one search of 1,064, so today the
floor rarely binds on a real search. Raising it is not a way to abstain.

## Superseded entries

An explicitly superseded entry, or one carrying a mark from an earlier
version, is **still retrieved**, with its score multiplied by `0.55`.
This favors current entries while keeping history accessible for answers
such as "you used to have X, then you changed it to Y". Ordinary
`memory_store` preserves earlier source notes when a potential conflict
is detected; that detection alone does not mark or downrank them as
superseded. Whole-note replacement remains available through
`memory_supersede` and `memory_consolidate`.

When a live note has exactly the same text as a superseded one (a value
corrected there and back, or saved again), a search that finds the text by
meaning, by its words or by the timeline serves the live note. The
superseded one can still be served, and marked, in three cases:

- a filter (`sources`, `tags`, `episodes` or `bands`) leaves the live note out;
- the question matches the entity slots stored with the superseded note, and
  the search by meaning did not find the text ("I sold it", saved in a session
  about a car, is found by the car's name). It is then served beside the live
  note or instead of it, also when the words of the text match;
- it stands next to a hit as one of the neighbours that
  `memory.search.contiguity_neighbors` adds (off by default).

With that setting on, the neighbours around such a live note are the lines
saved beside it, in the session of the correction, and not those around the
superseded note.

```yaml
memory:
  hide_superseded: true   # restore the pre-v0.7.3 hard filter
```

The filter is opt-in for a reason: hard-dropping superseded entries once
made a category query miss the only entry that named the category (the
entry had been superseded on an unrelated detail), and superseded rows
carry knowledge-update recall on LongMemEval. Use it for debugging and
audit, not as a deployment default. When on, it applies to both pools —
including BM25-only injections, which otherwise bypass the dense pool's
filters. `explain=True` reports dropped entries with
`drop_reason: "superseded"`.

## Debugging a retrieval miss

```python
memory_search("why didn't X come back?", sources=["pseudolife"], explain=True)
```

Returns the normal search result plus a `trace` dict: every tier's
candidates with raw_score, recency boost, source/supersession multipliers,
and the `drop_reason` (or `kept=True`) for each. The `final_topk` block
shows exactly which entries reached the result set and what score they
carried.

Scoping filters (`sources`, `episodes`, `tags`, and the
`memory.hide_superseded` setting) apply
before each band's candidate cap, not after it, so a scoped entry is not
crowded out by out-of-scope neighbours that rank above it. Each band in
the trace's `tiers` list reports `entry_count` (entries in the band),
`eligible_count` (those that passed the filters) and `excluded_count`
(those that did not); a band named outside a `bands=` filter shows
`filtered_out: true` with every entry excluded. An `eligible_count` of 0
means the filters, not the ranking, removed the entry you expected.

The recency boost is off by default (`memory.recency_boost_enabled`), and the
default bank with its single band has none. Where you turned it on, a
state-probe query can go without it:

```python
memory_search("current Python version", disable_recency_boost=True)
```

Beyond one call, every `memory_search` also appends a row to the retrieval
event log (query, the ranked served list, the ranking components and the
knobs in force) and bumps a per-slot read counter, which `memory_stats`'
`read_audit` section summarises — see
[Configuration](configuration.md#built-in-defaults-tuned-for-claudes-use-case)
for both kill switches.

## Knowledge graph (ontology-lite)

The cortex's canonical facts are joined to a typed entity graph. Edges use
a **closed relation vocabulary** — builtins `depends-on`*, `part-of`*,
`runs-on`↔`hosts`, `uses`, `configures`, `stores-data-in`, `implements`,
`prefers`, `avoids`, `related-to` (* = transitive) — so a weak model can't fragment the graph with
`depends_on`/`dependsOn` variants: common forms normalize automatically,
true unknowns are rejected *with suggestions*. Soft type hints warn but
never reject.

Transitive closure and inverse mirroring are computed **on read** by the
daemon inside `memory_graph`; derived edges arrive marked `derived: true`
with rule provenance, so multi-hop conclusions read as plain facts — the
server reasons, the model reads.

The graph store is Postgres `entities` hub as source of truth, with an
in-memory derived read-model built on demand behind the daemon's
`GraphStore` read boundary (`rust/daemon/src/storage/graph.rs`). There is
no AGE/Cypher dependency; `memory_graph` serves multi-hop queries
(neighborhood + derived/inverse edges + shortest path).

A merge folds the absorbed node's canonical into the survivor's aliases
without rewriting the cortex records written under it. Since 2026-09-02
both directions resolve: `memory_graph`, `memory_recall` and the dossier
attach an alias-keyed fact to the surviving node, and `memory_fact_get` /
`memory_history`'s chain view reach a record under the node's canonical or
any of its aliases. An alias that is also another entity's canonical is
skipped — that record belongs to the other entity. Slot-mode
`memory_history(entity, attribute)` is the one surface that still does no
alias resolution.

## memory_recall (multi-hop retrieval)

`memory_recall(query, hops=3, top_k=5)` answers **relational questions**
by iteratively following the knowledge graph — things `memory_search`
can't do with a single flat similarity pass.

**`top_k` bounds the seed search only, not the result.** It caps how many
initial hits name the entities the graph walk starts from; graph expansion
then fans out from those seeds with no bound of its own. The response is
kept bounded separately — see Return shape below.

**When to use it vs `memory_search`:**

- Use `memory_recall` for chain-of-links questions: "what does X ultimately
  run on?", "where does Y's data end up?", "how does A reach C?".
- Use `memory_search` for direct lookups: "what is X's port?", "what did I
  decide about Y?" — those are flat similarity queries and `memory_search`
  is faster and simpler.

**How it works.** `memory_recall` searches for a seed entity in the query,
then walks its graph neighbourhood one hop per iteration (up to `hops`,
capped at 5), accumulating bridging entities, facts, edges, and paths. It
never creates or modifies a memory, fact or edge — the only writes on the
path are telemetry: its seed searches append to the retrieval event log
(`memory.retrieval_log.enabled`) like any other `memory_search`. The facts
it attaches to a neighbourhood are deliberately *not* counted as slot
reads: they are context, not a direct answer.

### Constraint pinning (schema v35)

TypeRetrieve (arXiv 2608.22752): a fact whose `distortion_tolerance` is
`constraint` is served *ahead of* the cosine ranking, marked
`pinned: true`, when it is **in scope**. Scope is defined cheaply and
precisely, with no second embedding pass:

- **In `memory_search`'s cortex block**, the query *names the fact's
  entity*.
  - Both sides go through the cortex's slot normalisation, so `payments db`
    matches `payments-db`.
  - The entity must occur as a word-bounded run with no letter, digit or
    combining mark touching it, so `db` does not match `payments-database`
    while `bench server?`, `bench server,` and `bench server's` all name
    `bench server`.
  - An apostrophe inside a word binds it, so `don't` does not name `Don`.
  - It is a raw-string test: it does not resolve graph aliases, so a
    constraint written under an alias later folded into another name is
    pinned by `memory_recall` but not by the cortex block, a known open
    follow-up now that `graph.alias_canonical_map` exists.
- **In `memory_recall`**, the fact's entity is a **seed** of the walk (hop
  0 — the entities the query itself resolved to; hop-discovered entities
  are context, not scope, and keep record order).

Pinning is exemption from ranking, not from relevance:

- A pin must clear the caller's `min_score` floor (the cortex block's
  `guard_min_score`).
- Pins take at most half of `top_k` so the ranked answer always keeps the
  rest, and among pins the best cosine wins the slots.
- A pin displaces the weakest ranked fact rather than growing the payload.
- A pinned fact that never made the ranked list is served in the identical
  shape with its true cosine as `score`, so a reader can see it was pinned,
  not ranked.
- In recall the pin also guarantees the rule survives the per-entity fact
  cap below.

An unlabelled bank is served byte-identically;
`memory.cortex.pin_constraints = false` restores plain ranking. Under
`stale_policy = demote` a stale (`slow` / `volatile`) constraint still
sinks below the fresh ranked facts — staleness is a trust decision and
outranks the pin. The labels themselves are described in
[memory-model](memory-model.md#who-said-it-and-how-exactly-must-it-survive-schema-v35).

**What the scope test means for rules.** In `memory_search` the pin's
scope is *entity naming*, and a working session describes the moment a
rule matters by the task, not by the rule's name. "About to start the
bench server on the 4090" does not name `GPU pre-flight rule`, so that
constraint is not pinned and is ranked only if cosine happens to favour
it; "GPU pre-flight rule before a bench run" names it and pins it, floor
and cap permitting (probed on the live bank, 2026-09-27, while checking a
client's local memory files against it — the same held for a subagent
model rule and a main-checkout rule). `memory_recall` scopes by seed
instead: the mechanical driver seeds the vocabulary entities the query
names, and falls back to entities mentioned in the seed hits only when
the query names none, so a task-phrased recall can pin a rule the query
never names — but once the query names any known entity, that fallback
does not run.

Two consequences:

1. When you store a rule, name its entity the way the task would say it
   (`bench server`, not `GPU pre-flight rule`). The bounded match ends at
   whitespace, punctuation or a possessive `'s`, so "should I start the
   bench server?" and "the bench server's config" name it as well; in
   `memory_recall`, whose seeds come from a raw-text match over entity
   names, a `.` straight after the name does not end it.
2. A rule that must hold *however* the task is phrased — a safety rule, a
   "never do X" — belongs in the agent's standing-instruction surface too
   (the CLAUDE.md / AGENTS.md block, or the client's own always-loaded
   memory), with the bank holding its why, its history and its corrections:
   an always-loaded line fires without a query; a bank entry fires only
   when the query reaches it.

**Return shape:** `seeds`, `entities` (each with current canonical facts),
`edges` (with a `derived` flag for inferred transitive/inverse links),
`paths`, supporting `texts`, and `iterations`. A served fact that stands on
a memory corrected since the fact was last confirmed carries `re_verify:
true` plus `re_verify_reason` — see below.

**Re-verify: a flag, not a cascade.** The `re_verify` marker above appears
on `memory_search`'s cortex block, `memory_fact_get`, and `memory_recall`
(the default `verbose=False` projection carries it too). PostgreSQL preserves
source correction events independently of evictable traces, so later removal
of a corrected source does not clear the warning. Re-confirming the fact does;
ordinary deletion of an uncorrected source creates no warning. Full
contract: [memory model](memory-model.md#how-current-is-this-fact).

**Output caps (issue #186).** A plain 3-hop query on a hub entity can
return dozens of entities/edges and every matched entry's full text —
issue #186's live audit (2026-08-21, real daemon) measured one such query
at 93.7 KB, enough that the calling client refused it. `entities` /
`edges` / `texts` are each capped (10 / 15 / 6 by default), and each
entity's `facts` list is separately capped (5). These are NOT flat prefix
slices:

- `entities`/`edges` reserve a minimum quota per graph hop so a hub seed's
  own crowded 1-hop ring can't silently push the deeper, harder-to-reach
  hops (the actual reason to call `memory_recall` over `memory_search`) out
  of the response;
- `edges` also prefers connections between two entities that both survived
  the entity cap;
- `texts` reserves budget for hop-discovered support so it isn't purely a
  copy of the flat seed search.

With `verbose=False` (the default), `texts` are also truncated to a preview
length; `verbose=True` returns full text (though the same entity/edge/text
counts and per-entity fact cap still apply).

A probe on the frozen Python engine (`evals/recall_cap_probe.py`, no
DB/daemon needed, removed with the Python engine) exercised this same
capping path on a synthetic 41-entity/40-edge
fixture graph and recorded a 24.5 KB → 3.8 KB (84.4%) reduction with
deep-hop entities still present in the result
(`evals/results/recall-cap-186-payload-probe.json`) — a different, smaller
graph than the live audit's, so the two byte counts aren't comparable
to each other, only each to its own before/after.

**Defaults for omitted arguments.** A `memory_recall` call (MCP or REST)
that leaves out `hops` or `top_k` uses `memory.recall.default_hops`
(default 3) and `memory.recall.default_top_k` (default 5). A Console change
of either applies after a daemon restart; the Console's Recall page sends its
own hop count. Explicit values are used as given.

**Search fan-out caps (2026-09-04).** The output caps above bound what
comes *back*; these bound what the walk *spends*. Each hop re-queried every
newly discovered entity by name, so on a star-shaped graph one hub's ring
set the price of the whole call — measured on a restored copy of the live
bank at a mean of 89.15 searches and 25.25 s per call (max 205 and
57.67 s), enough that two live calls timed out at the MCP layer that
morning. Three knobs bound it, all in the Console's Recall group:

- `memory.recall.max_searches_per_hop` (default 6) re-queries only the top
  N newly discovered entities per hop — ranked by mentions in the seed
  hits, then by lowest degree — while still returning the rest as entities
  with their facts;
- `max_total_searches` (default 31) and `time_budget_seconds` (default
  20.0) are hard ceilings over the whole call including the seed search.

31 is deliberately a backstop, not a working limit: `hops` is clamped to
1..5, so the most the per-hop cap can spend is 1 + 6 x 5 = 31 and no
request the tool accepts is cut by the ceiling — only a raised
`max_searches_per_hop` reaches it.

Hitting either ceiling stops the walk and adds `truncated: true` and
`searches_issued: N` to the response instead of raising, and those two
fields are absent when neither bound, so a walk that stayed under every cap
has an unchanged response. Read their absence narrowly: it means no ceiling
tripped, NOT that nothing was dropped.

- `max_searches_per_hop` is the cap that binds in ordinary use and it
  deliberately sets no flag, because it changes only which re-queries run,
  never the entities and edges the walk returns.
- `truncated` claims only what it knows: some re-queries, and possibly
  deeper hops, were skipped, so supporting texts and deeper entities may be
  missing — a ceiling that trips inside the last permitted hop's re-queries
  leaves that hop's entities and edges complete and cuts only `texts`.

Graph expansion is deliberately untouched (the hub gate and
`max_entities` already bound it): on the paired 20-question run
(`evals/recall_fanout_bench.py`, removed with the Python engine;
`evals/results/recall-fanout-cap-20260904.json`) the caps took the mean
call to 12.40 searches and 4.166 s with the entity, edge and iteration
counts identical on every question and no expected target lost. A fourth
knob, `skip_part_of_expansion`, is eval-only and default-off: it drops the
re-query for entities reached only through `part-of` edges.

**`low_confidence: true`** means no seed entity matched the query — the
graph had no starting point. In that case fall back to `memory_search`.

**Driver config.** By default `memory_recall` uses the **mechanical** seed
driver (token-intersection heuristic — no LLM call, deterministic, fast).
Set `memory.recall.driver: llm` in the daemon's `config.yaml` to use the dream
endpoint for seed resolution (better recall on ambiguous entity names; requires
the dream extractor to be configured). The variable `PSEUDOLIFE_RECALL_DRIVER`
wins over it, but the Compose files do not pass it to the container.
