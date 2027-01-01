# The memory model — cortex, world facts, lessons, and time

The canonical-fact layers in depth: the slot-keyed cortex, provenance
contenders, the cited world cortex, procedural lessons, the reference bank
for background documents, and the temporal / multi-writer stamp. Part of
the [user guide](../../README.md#documentation).

## The stores at a glance

Pseudolife layers several stores that complement each other:

- the **associative store**: a flat embedding store ranked by cosine
  similarity fused with a BM25 lexical pool (on by default), with
  conflict-aware admission and explicit replacement of a source note
  ([retrieval](retrieval.md));
- the **cortex**: slot-keyed canonical facts, one *current* value per
  `entity.attribute` or a member set for set-valued slots, with provenance
  tiers and parked contenders instead of silent overwrites;
- a typed **knowledge graph** over those facts, with a closed relation
  vocabulary and inference on read
  ([retrieval and the graph](retrieval.md#knowledge-graph-ontology-lite));
- the **world cortex**: durable, cited facts about external reality, whose
  trust decays with age;
- **procedural lessons** learned from the agent's own work;
- a **reference bank** for documents, stored in the bank since schema v57.

All of it lives in PostgreSQL behind one daemon
([what an install consists of](install-and-move.md#what-an-install-consists-of)).

## Canonical facts — the cortex (schema v8)

Alongside the associative store (a flat similarity-ranked pool since
2026-08-15; the 8-band layout was retired on 2026-11-02) sits the
**cortex**: a slot-keyed canonical-fact store. Where the associative
store is similarity-ranked, the cortex is **identity-not-similarity,
supersession-not-decay, currency-not-frequency** — one *current* value per
`(entity, attribute)` slot (or a member set, for [set-valued
slots](#set-valued-slots-schema-v26)), retrievable out of the context window.

- **Single-writer capture.** The LLM **dream** pass (the extractor sidecar)
  is the sole *automatic* writer of canonical facts, plus deliberate
  `memory_fact_set` calls. The deterministic regex auto-promote on `store`
  is now **opt-in** (`memory.cortex.auto_promote`, default **off**): it
  mis-splits compound entity names (`"payments database host"` →
  `payments` / `database host`) and fragments slots, so it ships off — see
  [the single-writer cortex design](../specs/2026-06-19-single-writer-cortex-design.md).
  (When enabled it still uses the precision-first dev lexicon:
  `<entity> <attr> is <value>` with the attribute drawn from a closed set —
  port / version / host / branch / default timeout / … — plus
  `my <attr> is <value>`, `<Entity>'s <attr> is <value>`,
  `the <attr> of <entity> is <value>`, and single-line
  `<entity> <attr>: <value>`.) A one-time
  [`ops/dedup_cortex.py`](https://github.com/Pseudogiant-xr/Pseudolife-MCP/blob/v0.23.1/ops/dedup_cortex.py) (in the v0.23.1 release;
  dry-run-first, reversible, run with the daemon stopped) collapsed sibling
  slots left by past auto-promotes.
- **Documented vs enacted.** A fact stated by a *document* you shared (a
  spec, policy, protocol, runbook) is captured under that document's
  subject, distinct from a fact about what was actually done — the rule and
  the practice occupy different slots and can disagree without either
  overwriting the other. See [what the extractor
  captures](dreaming.md#what-the-extractor-captures).
- **Deterministic read.** `memory_fact_get("project", "language")` returns
  the one current value — no ranking, no stale duplicates. `memory_search`
  also surfaces matching facts ahead of associative hits (a `"cortex"`
  block) — the hybrid shape that outperforms either channel alone (see
  [Benchmarks](benchmarks.md)).
- **Deliberate write / correction.** `memory_fact_set(entity, attribute,
  value, origin="user")` asserts a fact at higher confidence; setting a new
  value at an existing slot supersedes the old (kept as audit history) when
  the write's tier is equal to or stronger than the standing value's. A
  weaker write parks as a contender instead (see "Provenance contenders").
  Whoever names the slot and the value means that text: a value that differs
  only in capitals ("docs/MANUAL.md" for "docs/manual.md") or repeats the old
  one in fewer words is a new value too, and only the same text, outer spaces
  aside, confirms. This holds for `memory_fact_set`, `memory_set_add` and
  `POST /api/facts/set` (the Console's form), and so also for an agent that
  works through a `/dream` session with these tools. What a dream or the
  auto-promote reads out of a note by itself is not such a write: there a
  different spelling or a shorter form only confirms what is stored.

### How current is this fact?

A cortex fact is the *last thing asserted* at a slot, which is not the same
as a *true* thing now. Two fields make that gap visible rather than leaving
a reader to assume the value is live:

- **Every fact carries its dates.** Reads project `asserted_at` and
  `last_confirmed` (ISO-8601, second resolution) plus a human `age`
  (`"3d ago"`). A value with no other signal is still judgeable: a
  "currently deployed" fact last confirmed nine months ago is worth
  re-checking against the source before acting on it.
- **`freshness_class` says how fast the slot rots** — `evergreen`
  (never decays), `slow` (~9 months), `volatile` (~3 weeks). Non-evergreen
  facts report an `effective_confidence` that decays toward a per-class
  floor with time since `last_confirmed`, and are flagged `stale: true`
  past twice their TTL. Re-asserting the same value confirms it and
  restores full confidence.
- **`stance` records how the source *held* the value** (schema v29) —
  a dream claim extracted from hedged or negated text ("probably X",
  "no longer Y") carries that epistemic stance onto the fact, visible in
  `memory_fact_get`, recall cortex blocks, and `history` when set. It
  follows the latest asserting write (a plain restatement clears it), is
  never an input to confidence, ranking, or supersession, and is not
  settable via `memory_fact_set` — it exists so a hedge survives
  consolidation instead of hardening into a flat assertion.

Set it explicitly at write time: `memory_fact_set("pseudolife-mcp",
"extractor-prompt-version", "v2", freshness_class="volatile")` — an
explicit value always wins, and since v23 `POST /api/facts/set` threads it
too, so the Console and the REST fallback (the documented workaround for
clients that stringify MCP list params) no longer pin every fact they
write to `evergreen`. Left unset (the default is the sentinel
`"auto"`), the class is instead **inferred from the entity's kind**
(schema v24, `entity_kinds`): a `system` entity (live, mutable — the sort
of thing with a "currently deployed" answer) can resolve to `volatile`; an
`artifact` (frozen at a point in time, like a tagged release) or a
`concept` (abstract/definitional) always resolves `evergreen`, whatever
the attribute name. `0-9-0-release / schema-version` is permanently true;
`daemon / schema-version` rots — same attribute, opposite class, because
the entities differ.

The attribute still gets a vote, but only on a `system` entity and only in
one direction: a short, deliberately dumb list of state-shaped names
(`status`, `state`, `health`, `live`, `running`, `current`,
`deployment`/`deployed`, `url`, `version`) resolves `volatile`, everything
else stays `evergreen`, and event-shaped names (`…-date`, `…-at`,
`…-hash`, `…-commit`, `…-count`) are forced `evergreen` first, so a
recorded deployment *date* never inherits the volatility of the deployment
it describes.

Nothing in Pseudolife assigns kinds today: a bank has them only if an earlier
classifier run recorded them. An entity with no recorded kind resolves
`evergreen`, not `volatile`: personal cortex facts are mostly durable, and
defaulting the other way would re-rank every existing bank on an assumption
nothing has measured. So pass `freshness_class` yourself for a fact that goes
out of date.

Both fields are descriptive, not enforcement — a stale fact is still
returned, marked. Nothing is auto-deleted or auto-superseded on age.
The read surface does nudge, though: once a fact has aged past a third
of its TTL, `memory_search`, `memory_fact_get`, and
`memory_world_search` attach a ready-made `correct_with` call to it — a
filled-in `memory_fact_set(...)` the reading agent can run the moment it
verifies the value, re-asserting or correcting at the same slot. A
contested fact's `correct_with` instead names `memory_fact_get` to read
the contenders and `memory_fact_resolve` (core tier) to run once a human
decides, with no `accept` value filled in: re-asserting `memory_fact_set`
only contests the slot further. At a slot that holds a set, where an
accept is refused, it names `memory_set_add` of the parked value and
`memory_fact_resolve(..., accept=False)` instead. The
`stale: true` flag is the louder, later signal (twice the TTL);
`correct_with` fires earlier so drift gets fixed at first contact.

**`re_verify` / `re_verify_reason`** is a third, independent signal — a
*retract-direction* read of the engram cross-index (schema v13;
`memory.traces.enabled`, on by default — see
[Built-in defaults](configuration.md#built-in-defaults-tuned-for-claudes-use-case)).
Where the fields above say a fact is old, `re_verify` says a fact's
*evidence* moved: a served fact whose source memories were superseded
(corrected) *after* the fact was last confirmed carries `re_verify: true`
plus a `re_verify_reason` naming how many source memories were corrected
since. It surfaces on `memory_fact_get`, `memory_search`'s cortex block,
and `memory_recall`; on a set-valued slot the comparison is against the
newest member's confirmation stamp, since a set is served as one grouped
answer — falling back to a member's assertion time when that member carries
no confirmation stamp, so one legacy member cannot drag the slot's clock to
zero and warn on every source it ever had corrected.

It is a flag, never a cascade, and deliberately excluded from the
`correct_with` affordance: correcting a source note does not establish that
every fact derived from that note is wrong, and the signal is broad. Measured
on the live bank on 2026-09-11 with `ops/measure_reverify_population.py`
(read-only): 1668 of 6015 current facts, 27.7%, stood on a source memory
corrected since they were last confirmed. Routing that into a call whose
served note says to run a correction *now* would be a standing instruction to
rewrite a quarter of the cortex every session. Re-asserting or re-confirming
the slot moves `last_confirmed` forward and clears the flag.

The **active** affordance for retracted evidence lives on the correction
itself: `memory_supersede`'s result carries `derived_flagged` — the
canonical facts (slots) the dream built on the memories just corrected.
They are named, not touched: nothing is rewritten, the caller decides
whether each derivation still holds. Each row carries `has_current_value`
(a slot with no live value is still blast radius worth seeing, just
nothing to go re-check), the list is capped at 50 entries with live slots
first, and `derived_flagged_truncated` / `derived_flagged_total` say
whether a correction reached further than the cap.

PostgreSQL schema v39 preserves the correction event separately from the
evictable source and its trace. A corrected source can later disappear from
`source_entries` while its fact's `re_verify` warning remains, until the fact
is confirmed again. The event holds a normalized slot, opaque source entry ID
and correction time, without source text or a foreign key to the entry or fact
row. Cortex snapshots and fact compaction therefore retain it. Ordinary
eviction or deletion of an uncorrected source does not establish a correction
and creates no warning.

**What the upgrade does to an existing bank.** The first start on v39
materialises one durable event for every surviving `memory_traces` row whose
source entry is already superseded — 2077 pairs on the reference bank on
2026-09-11, which is what the same script reports as
`trace_supersession_pairs`. That reproduces the warnings the bank was already
serving; it does not invent new ones, and history already lost to deletion
cannot be recovered. The difference afterwards is that these warnings no
longer drain when their source is evicted. Each one clears only when its slot
is confirmed again: a `memory_fact_set` at the slot with the same or a new
value, or accepting a contender there. An operator who wants to clear a
population deliberately re-asserts those slots — the flag is per slot, so
there is no bulk switch, and there is deliberately no way to dismiss a warning
without confirming the value it stands on. `re_verify` stays passive
throughout: it is never rendered into `correct_with`, so a large flagged
population never becomes a large instruction list.

Both served signals are gated on `memory.traces.enabled`. Turning tracing off
silences them and stops new trace formation; corrections still preserve events
for trace relationships that already exist, so turning it back on does not
erase known provenance. Upgrades and older logical imports can reconstruct
events only from surviving superseded sources and traces. History already
lost to deletion cannot be recovered. These warnings remain passive: they
request scrutiny without changing or deleting a fact.

**Source notes retain their evidence when a potential conflict is stored.**
The contradiction detector runs before the surprise gate: a different
value or polarity at the same normalised `(entity, attribute)` slot, or a
match from its similarity-gated heuristics, lets a potential update pass
even when it is too similar to existing text to meet a positive surprise
threshold. A conflict about one detail does not establish that the whole
earlier note is invalid. Ordinary `memory_store` therefore does not decay
that note or stamp a supersession mark on it.

Old and new source notes can both compete in retrieval. Use
`memory_supersede` or `memory_consolidate` when deliberately replacing a
whole note or cluster; the cortex still supersedes canonical slot values
under its existing rules. Existing source-note supersession marks and
history are preserved, with no automatic repair or backfill. Their
retrieval treatment is described under
[superseded entries](retrieval.md#superseded-entries).

For an explicit correction, carry the selected entry's `id` from search or
recent results into `memory_supersede(entry_id=..., new_text=...)`. Use
`entry_ids=[...]` for `memory_consolidate`. IDs identify entries in the same
bank and survive ordinary PostgreSQL hydration; they are not portable across
bank replacement or arbitrary imports. The Console sends selected IDs too.

Use exactly one selector mode. Legacy `old_text` and `replaces` calls still
work when each full text identifies exactly one live entry; a retired
duplicate is history rather than a rival target, so text that was corrected
and later restated stays selectable. There is no paraphrase fallback or
replace-all behavior. Missing, ambiguous, already-superseded or unavailable
targets return `new_memory_stored: false` with `reason`, `error` and
`target_errors`; none of the selected entries change on target-validation
failure. Search again and resubmit IDs. Success results include
`superseded_ids`.

Whole-selection validation does not provide transactional rollback for later
encoding or storage failures. Operational failure recovery remains a separate
limitation of explicit corrections.

### Which notes supplied a fact

A fact's `provenance` list records its sources in tokens only the daemon
writes (caller-supplied provenance never carries them, and the whole
`entry:` prefix is reserved):

- **`entry:<id>`** — a note the dream took the fact from or confirmed it
  with, or the stored note a store-time promotion
  (`memory.cortex.auto_promote`) took it from, while `memory.traces.enabled`
  is on. A fact many notes confirm carries one per note.
- **`hand`** — a deliberate write (`memory_fact_set`, `memory_set_add`,
  `memory_fact_resolve`, or their REST and Console routes, or a store-time
  promotion whose note was not kept) created or confirmed it.
- **`unattributed`** — its sources can no longer be told apart: a write of
  unknown source joined it, or a later write naming a source landed on a
  fact recorded before 0.30.0. Nothing removes it.
- **`sources_forgotten`** — a forget removed its last source. It changes no
  attribution; it tells such a fact apart from one recorded before 0.30.0.

A fact recorded before 0.30.0 carries none of these, and a dream claim the
extractor tied to no note, or any dream claim or promotion with traces off,
adds no `entry:<id>`, so such a fact's sources are unknown. Every answer that
returns a fact's `provenance` shows the tokens; `memory_fact_get` returns it
with `verbose=True`.

**What forgetting a note does to its facts.** `memory_forget(scope="memory")`
retires a current or contested fact only when a forgotten note supplied it,
every note that supplied it is forgotten or no longer current, and no `hand`
write backs it. It removes the forgotten notes' `entry:<id>` tokens from
every version of every fact, history included. A fact of unknown source is
never retired by a forget: the current ones it can tie to a forgotten note
(by the note's `entry:<id>`, or a slot traced only to forgotten notes) are
named in `facts_kept_unattributed` (the first 20, with
`facts_kept_unattributed_count` and a hint naming `memory_set_remove`,
`memory_fact_set` and `memory_forget(scope="fact")`), and that list can
include facts the note never supplied and miss ones it did. Retired facts are named in
`facts_retired` (the first 20) with `facts_retired_count`; neither key
appears when there is nothing to name. For removing poison, see [If you
think a memory is poisoned](security-posture.md#if-you-think-a-memory-is-poisoned).

### Who said it, and how exactly must it survive? (schema v35)

Two labels ride on every entry and every fact, set at write time and
inherited through supersession unless a later write restates them:

- **`authority`** is the *speech act* of the text — `directive` (an
  instruction to the agent), `observation` (a plain statement; the
  default, stored as NULL and served as nothing), `quoted` (reported
  speech: a document, a paper, a third person). It is deliberately a
  separate axis from `origin`: `origin` says *who wrote* and is a tier
  that drives supersession arithmetic (the provenance guard, the two-man
  rule), while directive-vs-observation is not a tier ordering at all —
  and the failure this closes (arXiv 2608.01679, *authority collapse*)
  is exactly a third party's offhand remark consolidating into what reads
  as a standing user instruction. The pair `(origin, authority)` is what
  the paper calls authority. A `quoted` source is low-trust for the
  [consolidation quarantine](dreaming.md#consolidation-quarantine--the-two-man-rule-opt-in).
- **`distortion_tolerance`** is how exactly the text must survive
  consolidation (arXiv 2608.22752, *the compaction cliff*): `constraint`
  (zero — verbatim), `procedural`, `belief`, `preference`, `episodic`.
  Only `constraint` has consumers today: the dream copies a constraint
  entry's text verbatim onto a derived fact and a post-dream guard reports
  any constraint left without a carrier ([dreaming](dreaming.md#constraint-entries-survive-verbatim--typecompact--guard-schema-v35)),
  and in-scope constraint facts — in scope meaning the query names the
  fact's entity (a seed of the walk, in `memory_recall`) — are served
  *ahead of* the cosine ranking
  ([retrieval](retrieval.md#constraint-pinning-schema-v35), which also
  says what that scope test means for how a rule should be named and
  where a rule that must always hold belongs).

Both are explicit parameters on `memory_store` and `memory_fact_set`;
the `auto` default is a deterministic form heuristic (no model call on
the store path) that asserts `constraint` only for rule-sized deontic or
imperative text (`must`, `shall`, `forbidden`, `rule:`, or an opener like
`Never run …`), `quoted` on an explicit reporting construction
(`according to`, `per the`, `the docs say`), and `directive` on an
instruction addressed to the reader — measured on the live bank before
shipping (`evals/results/label-heuristic-audit-20260902.json`) and
re-measured on 2026-09-03 after `must` as a noun or adjective ("a
must-read series") stopped counting as a deontic
(`label-heuristic-audit-20260903.json`, plus the chat-text replay in
`label-heuristic-audit-20260903-beam-chip5.json`). The other four
fidelity classes are accepted explicitly and carried.
Neither label ever feeds confidence or supersession routing; a
`constraint` label is the one label retrieval *ranks* on. Served only
when set, so an unlabelled record's payload is byte-identical to before.

## Set-valued slots (schema v26)

A cortex slot is scalar by default — one *current* value, corrected by
supersession. Some facts aren't a single current value at all: restaurants
you've tried, bikes you own, PRs pending review. Forcing a collection through
the scalar model destroys information — the second `memory_fact_set` call
supersedes the first, so "tried: Ramen-ya" then "tried: Pho Anh" leaves only
Pho Anh current. A **set-valued slot** holds many members concurrently
current instead of one.

- **Use a set** when the fact is naturally plural and members are added and
  retracted independently of each other — tags, memberships, an inventory,
  a pending-items list.
- **Keep scalar supersession** when there is one true value that changes over
  time (a job title, a deployed version, a phone number) — the existing
  `memory_fact_set` behaviour, unchanged.

### Lifecycle

`memory_set_add(entity, attribute, member)` adds a member or, if the same
value is already current, *confirms* it — bumping `last_confirmed` and, if
higher, confidence, rather than inserting a duplicate. The same value means
the same text, ignoring case and leading or trailing whitespace. An add in
other capitals gives the member the new spelling: the answer is
`member_respelled` with the old spelling as `replaced`, and the number of
members stays the same. `memory_history` shows the old spelling as removed and
the new one as added at that moment, each naming the other (`respelled_to`,
`respelled_from`). The member keeps who backed it, also when an agent respells
one the user stated. A dream's add in other capitals only confirms the member.
The store does not judge whether two wordings mean the same thing, so "Visits his
parents" beside "Visits parents", or "5 km" beside "five kilometres", are
two members. An add lists, as `contained_members`, up to three current
members whose words all appear in the new one, or that hold all of its
words (articles, case and punctuation aside; fewest differing words
first): "gravel" beside "gravel bike", but also "wrench" beside "wrench
set", a different item. If one names the same item, keep the fuller
wording and remove the other with `memory_set_remove`; if they are
different items, do nothing. The list is information only and changes
nothing. A remove carries nothing over to the member you keep (its
confirmations, support and provenance stay with the removed row's
history), and the list misses any rewording that changes a word: a number
spelled out ("6" and "six"), a contraction ("does not" and "doesn't"),
or a synonym.
It also names a different item where an article is a value ("Plan A"
beside "Plan B") or a number has a separator ("5 km" beside "2.5 km").
`memory_set_remove(entity, attribute, member)`
retracts one current member. Neither call touches any other member of the
slot. As with scalar supersession, nothing is hard-deleted: a removed member's
row survives with `status: "removed"`, so re-adding the same value later is a
fresh add, not an undo, and the full history (added, confirmed, removed,
re-added) stays inspectable via `memory_history` / the store's
`members(..., include_removed=True)` audit view.

Members are never *contested*: a second value landing on an
already-populated set slot is just a second member, not a conflict to
resolve. The slot itself can be, when a value is parked beside its members as
a contender (see [Provenance
contenders](#provenance-contenders--never-silently-overwrite-a-user-fact)
below): an assistant-origin add to a set another origin built, or a scalar
contender parked before the slot became a set. An *add* against a slot that
still holds a protected aggregate scalar (see [Conversion
rules](#conversion-rules) below) parks the same way. A set slot also caps at 100 concurrent
members; further adds beyond the cap are dropped (`"member_capped"`, with a
`note`; see [Tool errors and refusals](#tool-errors-and-refusals)) rather
than silently applied or queued.

### Conversion rules

Conversion between scalar and set is deliberately **one-way in both
directions of the story**:

- **Scalar → set**: the first `memory_set_add` call against a slot that
  currently holds a scalar value converts it. The scalar row is superseded
  (kept as audit history, same as any other supersession) and reinserted as
  the set's first member. From that point, `memory_fact_set` against the
  same slot raises an actionable error naming `memory_set_add` /
  `memory_set_remove` instead of the store's own `add_member`/`remove_member`
  vocabulary — there is no path back to scalar while any member is current.
- **Set → scalar**: only once *every* member has been removed. With no
  current record of either kind at the slot, `memory_fact_set`'s own guard
  (which checks for current members, not history) allows a fresh scalar
  write there. This is a byproduct of removing the last member, not a
  dedicated "revert" call — and the removed member rows stay as audit, they
  just no longer make the slot read as a set.

Set members are **evergreen-only, by design**: there is no way to give a
member a `freshness_class`, and the scalar → set conversion **drops** a
non-evergreen scalar's class rather than carrying it onto the member (a
`volatile` "deploy status: pending" that gets a second status added
becomes an ordinary evergreen membership). Three reasons, weighed
deliberately rather than left implicit:

- staleness decay exists to age scalar values that change without anyone
  saying so; a set already has an explicit "no longer true" channel —
  `memory_set_remove`, with removal tombstones — and decay layered on top
  would be a second, competing invalidation mechanism;
- there is no group-level staleness that honours the `stale_policy`
  contract: quarantining or demoting a whole set entry because one member
  aged would transform *fresh* members' payloads (the no-harm gate the
  policy eval preregistered), while per-member transforms would still leak
  raw stale text through the composed group `value`;
- the serving change would re-rank deployed banks on an unmeasured
  assumption — the same reason `freshness_class` itself defaulted personal
  facts to `evergreen` at v23.

The drop is audit-visible, not silent: the conversion's supersession-log
entry carries `dropped_freshness_class` (e.g. `"volatile"`) whenever the
converted scalar was non-evergreen, and the superseded scalar row keeps
its own class for history. If a fact's staleness matters, keep it scalar.

The scalar → set conversion carries one guard: if the current scalar is a
**number-led aggregate value** — a value with an optional leading currency
symbol (`$` `€` `£`), then an optional leading `+`/`-` sign, then a required
digit (`^[$€£]?[+-]?\d`; e.g. "32", "27 species", "$1,500") —
`memory_set_add` does not convert it.
Converting would destroy a stated total that no enumeration of members
recovers, which is exactly what a paired eval gate measured as a
net-negative effect on knowledge-update questions
(`evals/results/c2op-gate-verdict.json`). Instead the incoming member is
parked as a contender against the scalar (audit reason
`member_add_blocked_aggregate`), the same provenance-contender machinery
described below; the scalar stays current, and `memory_fact_resolve(...,
accept=True)` remains the explicit human path to overwrite the total. If
the incoming member equals the current scalar, it confirms the scalar
instead of parking a contender identical to itself. The guard applies
unconditionally — regardless of `memory.cortex.protect_provenance` —
because protecting a stated total isn't a provenance-tier concern.
Accepted v1 limitation: on content that enumerates members after stating a
count ("I own 3 bikes" then "picked up a gravel bike"), the guard likewise
suppresses set formation and leaves the latest add sitting as a contender —
correct for stated-total content, a measured trade-off for enumerating
content.

### Reading a set slot

`memory_fact_get(entity, attribute)` returns the scalar shape
(`{record, contenders}`) for a scalar slot, but a set-valued slot returns a
different shape instead: `{kind: "set", entity, attribute, members: [...],
removed: [...]}`. **`members: []` (every member removed) reads as EMPTY** —
the same signal a scalar miss gives a caller — not as "found, zero members."

`memory_search` and `cortex_search` surface a set slot's whole current
membership as **one entry**, not one hit per member: `{"kind": "set",
"value": "m1; m2 (2 members)", "members": [...], "score": <top member's
score>, "contested": false, ...}`. While a value is parked at the slot,
`contested` is `true` and the entry names it (`contender_value`,
`contender_origin`). `memory_search` also gives the calls that add or
discard it in `correct_with`; REST `/api/search` has no such hint for any
fact. The composed value lists whichever members
individually ranked highest first, then any current member that didn't rank
on its own — so the full membership is always visible even when the query
only matched one member by name. A set entry carries `last_confirmed`,
`asserted_at`, and `age`, all anchored to the most recent add/confirm
activity across its members — **removing a member never moves these dates**.
It carries no `freshness_class` at all (it renders as `evergreen`, same as
any unclassified scalar); age-based decay is a scalar-only affordance, by
the deliberate evergreen-only rule under [Conversion
rules](#conversion-rules) above.

### Dream extraction

A dream claim may carry `"op": "add" | "remove"` to target set membership
instead of the scalar supersede path. `op` is for membership changes only —
a plain value update ("moved to Seattle") is still an ordinary scalar claim
with no `op`. A scalar claim (no `op`) landing on a slot that already holds
current members is dropped and logged, not routed or silently applied — the
only way to touch a set slot is an explicit `op` or the two MCP tools
themselves. A malformed `op` value degrades to the scalar path with a
warning rather than failing the dream. **Since 2026-08-01 the shipped
extraction prompt solicits `op`**, paired with a counts-are-never-members
rule: the bare op block measured net-negative on knowledge-update content
(the model re-routed count *updates* into `op:"add"` claims, freezing
stated totals — `evals/results/c2op-gate-verdict.json`), and the count
rule is what repaired it — the gated run landed the commit-gated cascade
exactly at the op-less control while genuine sets still formed
(`evals/results/c2op-count-verdict.json`, with sidecar-adoption and
ladder-rung validation in the same artifact). The base of the shipped
prompt is byte-pinned to the measured artifact
(`evals/prompts/ku_op_prompt_v12_count_source_example.txt`, pinned by
`test_op_prompt_artifact.py`; the shipped prompt itself — that base plus
the assistant-facts blocks — is pinned to
`evals/prompts/assistant_facts_provenance.txt` by
`test_assistant_provenance.py`); the op block was introduced at v5 and the
pin has since moved through the v10 update-anchored stance revision to
the v12 example re-cut of 2026-09-07, which replaced the two worked
examples that had been paraphrased from the benchmark corpus.
The aggregate-conversion guard (see [Conversion rules](#conversion-rules)
above) remains the apply-time backstop: an `op:"add"` that does land on a
stated-total scalar parks as a contender rather than converting, whether
it came from a live `memory_set_add` call or a dream claim.

## Provenance contenders — never silently overwrite a user fact

Every cortex fact carries a provenance tier: **`user` > `action` >
`agent` > `assistant`** (set via `origin=`, or defaulted from `source`). A
dream-consolidated fact takes the tier of its backing note's `source` tag
(`user` / `conversation` → `user`; an unmapped tag or no backing note →
`agent`); the claim's own `origin` field is model output and is never read.

The extractor chooses which note a claim cites, in a one-note batch as in a
larger one, so a tier above `agent` also needs the cited note to pass a
citation check:

- The claim's whole value appears in it as one phrase (case-insensitive, on
  Unicode word boundaries, every word kept, so "retired" does not back
  `not retired`, nor "UK" back `US`).
- At least one of those appearances has no negator (`not`, `no`, `never`,
  `without`, `neither`, `nor`, `cannot` or an `n't` form) among the three
  words before it in the same clause, so "editor: never emacs" does not
  back `emacs`.
- The note contains at least one word of the claim's entity or attribute
  name (split on `-`, `_`, `.` and spaces; stop words and single letters
  skipped; a plural or paraphrase does not match).

A retraction (`op: "remove"`) skips the negation rule, since "no longer
serves X" is what backs removing X. A claim that fails the check counts as
unbacked:
`agent` tier, and low-trust to the consolidation quarantine (which then
parks it rather than writing it). A `source` index that is a boolean is not
read as a note number.

The check bounds the tier a claim may borrow; it is not a fact check, and
its limits are deliberate trade-offs, not guarantees:

- It proves a *mention*, not an *assertion*: "I tried vim but hated it; my
  editor is emacs" mentions `vim` and names the editor slot, so a claim of
  `vim` passes. The rule below keeps such a claim from replacing a value
  the user set directly.
- Hyphens and apostrophes are word edges: "editor-vim" backs `vim`, and
  "O'Brien" backs `O`.
- A value that contains its own slot word (`home city` at `user.home_city`)
  passes the slot-word check by itself.
- Negation is read only from the three words before a mention in its
  clause: a negation further back, after the value, or in other words
  ("hated", "gave up on") is not seen.
- A retraction skips the negation rule, so a note that mentions a
  dream-consolidated member and names the slot can back an extractor's
  misread removal of it even when the note affirms it. A member added by a
  direct write is not affected (see below).
- Only a string value is checked: a `None`, number, boolean, list or dict
  value stays at `agent` tier, and so does a number or other non-string
  value the shipped extractor's parser turned into text. The shipped
  extractor's parser drops a claim whose value is JSON `null` rather than
  storing the text `None`.
- `memory_dream(rollback)` restores the previous value as a direct write,
  so a restored value the dream had consolidated is protected from later
  dream claims until it is changed directly. A value, member or contender
  whose every note was forgotten, with no direct write backing it since, is
  left out. Forgetting a note can also clear a value of unknown origin
  from the record that a dream keeps for its undo, even when the fact
  itself stays. Rollback reports `partial:source_forgotten` or
  `skipped:source_forgotten` for affected changes. It gives the reason
  for declining a contender without quoting the value.

**A dream claim never replaces a value a direct write set.** When the
current value's `user` or `action` tier comes from a direct write
(`memory_fact_set`, a resolve, a store's auto-promote, anything but the
dream), a dream claim for a different value parks as a contender, whatever
its own tier and whether or not the quarantine is on.

The same holds on the set paths:

- A dream add parks rather than convert such a scalar into a set
  (`member_add_blocked_direct`).
- A dream retraction of a member a direct user- or action-tier write added
  is dropped (`member_remove_refused`); a retraction aimed at a scalar slot
  finds no member and changes nothing.

**A dream that reads an older note never undoes a later correction.** Between
a dream and a value somebody wrote or confirmed deliberately, the time the note
was saved decides, not the time of the dream. When the note is the older one,
the claim changes nothing and parks nothing: the change log gets a line
(`older_note`) and the dream's tally counts it. The same holds for a list: such
a claim does not put back an entry that somebody took out, take out one that
somebody added, or make a list of a value that somebody set. A newer note goes
by the rules above.

- The time is when the note was saved, not what it tells about: a summary saved
  today about last month is new.
- When a dream confirms or promotes a value somebody wrote, `last_confirmed`
  moves to the time of its note, not of the dream, so it shuts out no newer
  note.
- An agent that works through a `/dream` session with the tools writes
  deliberately. What it copies out of an old note counts as a correction,
  because the tool cannot see the note.
- A claim for which the dream names no note can come from any note of its batch.
  When you corrected the fact after the oldest of them and not after the newest,
  nobody knows which was said last. The correction stays, and the claim waits
  beside it as an open question (`memory_fact_resolve`), also when it would put
  back an entry that somebody took out. An entry that somebody added stays, and
  the change log gets a line. An open question that somebody raised keeps its
  place, and the claim changes nothing.
- An entry that waits this way comes back with `memory_set_add`. Accepting the
  question is refused while the slot holds a list. If the list is empty by the
  time you accept, the value is stored as a single value; use `memory_set_add`
  instead to put it in the list.
- An entry that somebody took out of a list can still come back from an older
  note when the list was emptied and a dream has since put a single value in the
  slot.
- Once a newer note has replaced a correction, the value is the dream's own. An
  older note whose claim the same dream writes after that can replace it.
- Rejecting an open question (`memory_fact_resolve` with `accept=false`) is no
  correction: a later dream can bring the same value again out of another note.
- What was written before 0.30.0, or taken out of a list before 0.35.0, carries
  no mark that somebody did it, so an older note can still replace it or put it
  back, until somebody says it again.

One exception: members added by `memory_set_add`, which passes no origin,
carry no tier (empty support, empty origin) and are not guarded against a
dream retraction from a newer note; an assistant-origin retraction of one is
still refused.

A quarantine promotion checks again when it promotes, so a direct write
that lands in between is not replaced. A value the dream itself
consolidated from a user note still updates from a later backed user note,
so changed preferences keep flowing.

The record tells a value the dream consolidated apart from one written
directly by a `dream:<tier>` provenance mark. The dream adds the mark when
it is the write that first gives a fact that tier; a direct
write at the tier clears it, so a direct confirmation (of a member too, by
exact value) protects the value from then on. A scalar
converted into a set keeps every support tier and its marks. Only the dream
writes a mark: a `dream:` token in a caller's provenance or `source` tag is
dropped.

Facts written before this release carry no mark and count as direct, with
one exception: before this release a store with `source="dream:user"` and
auto-promote on could leave a literal `dream:user` token in a fact's
provenance, and such a stored token is indistinguishable from a mark, so it
is honoured as one after a reload.

A dream restatement that is a shorter form of the current value (a
compression echo) confirms it without raising its tier; only an exact
restatement can. With `protect_provenance` off, these rules are off as
well.

A shorter value the dream reads that repeats most of the current value's
words counts as such an echo and keeps the current value. It does not count
when it adds or drops a number (in digits or in words, such as "six months"
to "nine months"), a date, a time unit, a frequency or a measurement unit,
says these in another order (2026-12-11 for 2026-11-12, "2-1" for "1-2"),
adds a quantifier, comparative, state, tense or modal word or a new name, or
carries a negation: then it is a correction and supersedes or parks like any
other new value. A number the current value says twice and the new one once
counts as dropped. The order of any other words is not compared, so a
correction that only reorders those ("from Sydney to Melbourne") is still an
echo.

From `memory_fact_set` or the Console a shorter value is always a correction
(see "Deliberate write / correction" above). It supersedes. When it shares
most of its words with the longer value, the answer's `note` says how to put
that one back if you only meant to confirm it. Like every new value it parks
against a stronger tier's value.

**A correction wins over any number of confirmations.** Between people and
agents only the tier decides, not how often the old value was repeated: a
correction at the default confidence of 0.8 replaces a value of an equal or
weaker tier. Only a writer who says that they are unsure parks: a `confidence`
more than 0.15 (`supersede_confidence_margin`) below the current value's, or
below 0.8 where the current value's is higher, so 0.65 is always enough. A
dream's reading is measured against the full confidence, so it parks against a
well-confirmed value. A slot holds one parked value, so a parked correction
takes the place of the one parked before: the answer names that one in
`supersedes_value`, and the history keeps it.

A write may only *supersede* a slot whose current value is backed by an
equal-or-weaker tier, so a `memory_fact_set` with no `origin` (recorded as
`agent`) parks against a fact the dream consolidated at `user` tier. A
**weaker-tier** write (e.g. an `agent` value conflicting with a
`user`-stated fact), or one below the confidence margin, is **not
applied** — it's parked as a *contender*:

```python
memory_fact_set("db", "host", "10.0.0.5", origin="user")   # current
memory_fact_set("db", "host", "10.0.0.9", origin="agent")  # -> action="contested"
# current stays 10.0.0.5; "10.0.0.9" is parked. memory_fact_get shows both;
# memory_search flags the fact "contested": true.
memory_fact_resolve("db", "host", accept=True)   # human said yes -> adopt (user-confirmed)
# or accept=False -> discard the contender, current unchanged.
```

If the slot has since become a **set** (see [Conversion
rules](#conversion-rules)), `accept=True` is refused with
`reason: "slot_holds_set"` and a `hint` — a scalar contender cannot replace a
member set, so adopt the value with `memory_set_add` instead — while
`accept=False` always works and is how an operator dismisses such a
contender. An add that stores the parked value as a new member settles the
contender; one that answers `member_confirmed` (a member with the same text
already holds it) or `member_capped` leaves it parked, so discard it with
`accept=False`.

**A long value comes back short.** Over MCP, a `memory_fact_set` answer
cuts `value` (when it is the value sent and the answer is not `contested`)
and the history links `supersedes_value` and `superseded_by_value` (on the
answer and on a `contested` answer's `current`) to at most their first 200
bytes, never inside a character, followed by `…`, with the full length in
bytes as `<field>_bytes`; a field of 200 bytes or less comes back as it
was. A `contested` answer keeps both competing values (`value` and
`current.value`) whole, as does a `confirmed` answer whose kept value is
not the one sent. `memory_history(entity, attribute)` (full tier) returns
every value whole, and the REST route `/api/facts/set`, the dream,
`memory_set_add` and `memory_fact_resolve` answer with the record whole.

`assistant` is the floor tier: a fact the **assistant** stated in a turn.
The shipped extraction prompt asks for a `speaker` label since 2026-09-05
— where the note makes the speaker knowable; see
[dreaming](dreaming.md#what-the-extractor-captures) — so this tier is
**reachable on the default path**
(`memory.dream.assistant_claims`, default `contender`). It may fill an empty
slot, but against a current value of any other origin it always parks as a
contender — that rule is not gated on `protect_provenance` below — and it
ranks after user-origin facts at equal similarity.

The same rule covers **scalar and set-valued slots**. An assistant claim:

- cannot trigger the one-way scalar→set conversion;
- cannot join a member set that carries any non-assistant member (it parks
  as a contender);
- cannot retract a member another tier added (the retraction is dropped,
  `action: "member_remove_refused"`);
- may fill an empty slot, extend a set it alone built, and retract its own
  members.

Nothing supersedes *it* in return: an assistant-origin value is replaced by
any later write.

With `protect_provenance` on, every other tier gets the same two set-slot
guards against a stronger tier: a weaker-tier add cannot convert a
stronger tier's scalar into a set (it parks, `member_add_blocked_tier`),
and a weaker-tier retraction of a stronger tier's member is dropped
(`member_remove_refused`). Joining a set is not tier-guarded, and the MCP
set tools, which pass no tier, are unguarded by design.

The following LongMemEval and ladder results measured the Python engine.

Measured 2026-09-05 on the LongMemEval oracle slice: asking the extractor
for assistant-stated facts lifts the fact-only arm on
`single-session-assistant` from 0.054 to 0.536 while the knowledge-update
pollution check stays flat-to-up, and the guard costs nothing measurable
against an unguarded variant of the same prompt — tables, paired tests and
the adoption gate are in `evals/README.md` (the published run is the clean
re-run `assist-prov2`; the first run's contaminated worked example and its
retired numbers are retained in the same section). That prompt then passed
the extraction ladder on the primary rung and **shipped on 2026-09-05**, so
a dream on stock settings now writes assistant-origin facts: they fill
empty slots and park as contenders against anything else. A claim carrying
no `speaker` label — a note with no role marker to read it from, an older
prompt, or an extractor shim launched with `--system-prompt-file` — still
writes exactly as it did before, and on a bank of unmarked notes that is
the common case.

This catches the case where the agent *decides* to update something and the
human only said "yes/proceed": the discrepancy surfaces (at the write, in
search, and in `memory_fact_get`) so the agent can check in rather than
overwrite. Set `memory.cortex.protect_provenance: false` in `config.yaml`
to disable and restore pure newer-wins — for scalar-vs-scalar conflicts;
the aggregate conversion guard's contender parking (see [Conversion
rules](#conversion-rules) above) applies regardless of this setting, since
protecting a stated total isn't a provenance-tier concern. A Console change
to `protect_provenance` or `memory.cortex.supersede_confidence_margin` is
saved at once and applies after a daemon restart.

## World knowledge — the world cortex (schema v9)

A third layer sits beside the personal cortex: the **world cortex**, for
durable facts about *external* reality that a frozen training cut-off may
have wrong or stale — a current model version, a price, who holds a role, a
research finding. It's a separate slot-keyed store (its own `world_facts`
table, `origin=source`), so external claims never mingle with the
user/project facts.

```python
memory_world_set("anthropic", "latest-model", "opus-4.8",
                 source_url="https://...", source_quote="Opus 4.8 is the latest...",
                 freshness_class="volatile")   # weeks | "slow" months | "evergreen" never
memory_world_search("which Claude model is current")
# → entries with effective_confidence (age-decayed), a `stale` flag, and the citation
```

Each fact carries a **citation** (`source_url` + the 1–2 sentence
`source_quote`, not the whole page) and a `freshness_class` that drives
**age-decayed trust** at read time: past 2×TTL a fact is flagged `stale`
(a lead to re-verify, not truth). The trust contract: prefer a fresh,
*cited* world fact over frozen training intuition when they conflict — but
cite it ("as of <date>, per <source>") rather than presenting it as your
own knowledge; your own cortex/episodic facts stay the highest-trust ground
truth. `memory_search` surfaces matching world facts in a separate block,
and the Console's world view (`/api/world`) lists them all for audit.

**Retiring a world fact is reversible (schema v37).**
`memory_forget(scope="world", ...)` retires the slot rather than deleting
it: the row's `status` becomes `retired` and an FK-free `store_decisions`
row records who, why, and the verbatim record. The undo is
`memory_graph_review(action="restore_slot", store="world",
src="entity|attribute")` — restoring from the retired row while it still
exists, or from the audit snapshot once compaction has purged it; a bare
entity in `src` (no `|attribute`) restores every retired aspect of that
entity. `POST /api/world/restore` and `GET /api/curation/retired` are retired
under [D9 / Proposal A / B2r](../../rust/CUTOVER.md) (2026-10-23): the
daemon answers both with `501`. Use the `restore_slot` action above; the
listing had no caller and has no replacement.
Only `scope="memory"` and `scope="fact"` still hard-delete.

> The world cortex here is populated **manually** via `memory_world_set`.
> Nothing fetches facts from the web by itself: an agent looks them up with
> its own web tool and records them with their source.

## Procedural memory — the lessons store (schema v10)

A fourth layer learns from the agent's *own work*. Where the cortex stores
*declarative* facts ("X is Y"), the lessons store is *procedural*: keyed by
a **task-type** and an **aspect** (`approach` / `pitfall` / `tool-choice` /
`correction`), each lesson carries an **outcome** (`success` / `failure` /
`correction`) and a **polarity** (`+` do-this / `-` avoid). Its own
`lessons` table keeps it isolated from the personal and world cortex.

Capture is cheap and in-session; synthesis is single-writer (the dream):

```python
# during a task, log what happened — this writes a SIGNAL, not a lesson:
memory_outcome("deploy engine to host", "failure",
               about="tar --same-owner", detail="chown errors aborted the extract")
memory_outcome("deploy engine to host", "success", about="tar --no-same-owner",
               used_ids=[1421, 903])   # the search hits the work turned on
# user corrections are auto-captured when a user-tier memory_fact_set supersedes a value.

# the dream later distils accumulated signals into durable lessons; recall them at task start:
memory_lesson_search("how do I deploy the engine to a host")
# → [{task, aspect, lesson, about, polarity:"-"|"+", outcome, confidence, score}, ...]
```

The dream keeps distinct advice even when two lessons score highly for
similarity. It checks the three closest current lessons at or above
`memory.lessons.synthesis_dedup_min_similarity` (default `0.88`, `0`
disables), including lessons staged earlier in the same batch. To count as
a duplicate, a match must be at a different slot and have the same polarity
and the same lesson text after trimming and case folding. If a later claim
in the batch could replace that match or change its polarity, the dream
keeps the new advice unless another match still covers it. The dream
counts skipped duplicates in `lessons_deduped` in the dream-run row.
Rule claims and explicit `lesson_write` calls bypass this check.

In PostgreSQL, synthesis stages lesson changes in memory and commits the
lessons, their graph updates, and the handled signals' acknowledgements in one
transaction. Each claim writes inside its own savepoint: a claim that cannot be
written rolls back both halves of itself and is counted as `write_errors`,
while the rest of the batch commits. A fully deduplicated group is acknowledged
only with its supporting lesson state durable. Extraction happens outside the
service lock; changed or already consumed inputs invalidate the extracted batch
before it writes anything. One sweep drains at most
`memory.lessons.synthesis_max_signals` signals (default 200), which bounds a
single lock hold rather than the total work; the rest waits for the next sweep.

An empty or failed extraction route leaves its signals pending for a later
sweep, while they are younger than `memory.lessons.signal_retry_days`
(default 30 days, counted from when the signal was recorded). Older pending
signals are kept as evidence but no longer offered. A rule signal whose own claim
failed stays pending too; the clustering route, whose claims do not map to
single signals, is acknowledged once any of its claims lands. This is a
persistence guarantee, not evidence that every extracted lesson is correct or
complete. A lost commit response triggers a check of the stored state before
the batch is retried; if that check fails too, the dream's result says
`reconciliation_required: true` with the error. Reads and other saves go on.

**Lessons keep their sources, and only a forget retires them (2026-10-01).**
Synthesis records where each lesson came from. Its `provenance` lists the
signal and episode ids it was distilled from (ids the model proposes are
ignored), and the entries those signals credited through `used_ids` (the
`credited` partition only) go into a `store_decisions` lineage row
(`action='lineage'`, `decided_by='lesson_synthesis'`,
`reason='verified_dependencies'`, record `{lesson, asserted_at,
source_entry_ids}`) committed with the lesson. A rule's lineage is its own
signal. Clustered claims do not map to single signals, so a clustered lesson
carries every credited entry of its batch and is tagged `lineage:batch`.
Re-deriving a lesson that already has lineage adds the new entries in another
lineage row; re-deriving one that has none (an explicit write, or a lesson
from before lineage existed) never attaches any.

A lesson retires only when an explicit forget (`memory_forget(scope="memory")`)
removes the **last** entry of its lineage. This follows the forget rule for
facts ([Which notes supplied a fact](#which-notes-supplied-a-fact)) and the
v51 cascade for dream edges with one difference: those count
only current sources, while a superseded entry still supports a lesson,
because a correction is often what the lesson is about. Superseding a source (a
correction), consolidating it into a merged note and capacity eviction never
retire a lesson: a superseded entry is kept as history and still counts as
support, and a digest the forget retires is superseded too. An entry already
deleted (forgotten or evicted earlier) counts as gone, so a clustered lesson
survives while any entry of its batch survives. The retirement commits in the
forget's transaction with a `retire` row in `store_decisions`
(`decided_by='source_cascade'`, `reason='source_forgotten'`); lessons without
lineage are never retired this way. A signal stays pending, and is not
offered to the extractor, only when every entry it credits has been deleted;
one surviving credited entry is enough, and a superseded entry still counts.
A signal whose credited entries were all evicted therefore waits until it
ages out, because a deleted row cannot say whether it was forgotten or
evicted.

Lessons are also **traversable in the graph**: a task-type becomes an
`etype='task-type'` entity, and each lesson adds a `prefers` (positive) or
`avoids` (negative / dead-end) edge to the tool/source it concerns — so
`memory_graph("deploy engine to host")` shows what to reach for and what to
avoid. Retrieval is embedding-on-query (mirrors `memory_world_search`); the
graph edges power structured traversal.

**Retiring a lesson is reversible (schema v37).**
`memory_forget(scope="lesson", ...)` retires the slot rather than deleting
it: the row's `status` becomes `retired` and an FK-free `store_decisions`
row records who, why, and the verbatim record. The undo is
`memory_graph_review(action="restore_slot", store="lesson",
src="entity|attribute")` — restoring from the retired row while it still
exists, or from the audit snapshot once compaction has purged it; a bare
entity in `src` (no `|attribute`) restores every retired aspect of that
entity. `POST /api/lessons/restore` and `GET /api/curation/retired` are retired
under [D9 / Proposal A / B2r](../../rust/CUTOVER.md) (2026-10-23): the
daemon answers both with `501`. Use the `restore_slot` action above; the
listing had no caller and has no replacement.
Only `scope="memory"` and `scope="fact"` still hard-delete.

`used_ids` is a second, unrelated payload riding the same call: the ids of
the `memory_search` hits the work actually turned on. Each one credits
**every** `retrieval_events` row in the session window that served it with a
`retrieval_uses` label (`used_via="outcome"`) — the relevance signal a
learned reranker trains on, which otherwise only `memory_get` /
`memory_reinforce` produce (those credit only the most recent serving
search: a dereference follows one query, an outcome follows a session, and
the agent names ids, not queries — under most-recent-wins an entry served by
two searches left the earlier one unlabelled, which the replay dropped or,
when that event carried another label, scored as a miss). With no session
identity at all the most-recent rule stays: "same session" would otherwise
mean every other session-less search in the window.
No foreign key links a signal to the labels it caused: the labels stand on
their own. Since schema v44 the signal row's `used_ids` column keeps what
the ids became, as id lists: `{"credited", "unmatched",
"served_elsewhere"}`, or `{"unchecked", "reason"}` when the label write
failed. So the share of named ids that matched a search can be measured
from the bank. It stays `NULL` when the outcome named no ids or the
retrieval log is off, and also when this best-effort write itself failed
(counted in `memory_stats` `retrieval_log.write_errors`), so a match rate
over non-`NULL` rows skips those outcomes. Like the retrieval log, the
column stays out of portable exports.

**What MCP rendered.** The `served` list in `retrieval_events` preserves
ranking candidates for credit matching. MCP drops entries that restate a
returned fact and can shorten the remaining text. For a logged
`memory_search`, `params.mcp_serve` records the result of that projection
without copying the text. Version 1 contains the applied `top_k`,
`elapsed_ms` (handler time through projection and any explain trace, before
the final log update and transport), and `entries` in display order. Each
row carries `entry_id` (null for a reference chunk), zero-based `rank`,
`rendered_chars` (Unicode code points in the displayed text, including any
ellipsis), `truncated`, `superseded` and `age_seconds` at projection.
This records what the daemon prepared. It cannot establish delivery,
attention or which repeated search led to an outcome.

To review the last seven days on the bank host, run
`pseudolife-mcp telemetry report --out retrieval.jsonl`. The command reads
one snapshot using `PSEUDOLIFE_MCP_DATABASE_URL` or the local daemon
container. It writes aggregate counts and rates to a new file without
query text or entry IDs. Omit `--out` to print the report instead. Use
`--since` (inclusive) and `--until` (exclusive) for a window of up to 366
days. Recent searches may still receive labels.

`pseudolife-mcp telemetry report` counts those observations under
`events.mcp_serve`. Only an explicit empty list counts as an empty
projection. Older events, REST calls, warmup probes and interrupted writes
can lack the observation. With none in the window the section reports
`status: "absent"`. The other rank and credit statistics still describe
the candidate lists. The daemon waits up to 500 ms for this optional
update. A failure or timeout increments `retrieval_log.write_errors` and
leaves the reply available. An update already sent may still commit after
a timeout. Blank queries bypass retrieval,
and disabling `memory.retrieval_log.enabled` stops new observations along
with the event log.

`memory_lesson_search` calls are logged too (schema v44), in their own
`lesson_search_events` table: the query, the caller's session, and the
lessons served by `(task, aspect)` slot key (stored as `entity_norm` /
`attribute_norm`) with rank and score. A search
that found nothing gets a row as well. They are kept out of
`retrieval_events` because the retrieval replay and telemetry harnesses
re-run every row there as a `memory_search`. The log shares the retrieval
log's switch and retention, and `memory_stats` counts it under
`retrieval_log.lesson_searches`. Lessons shown in the session-start
briefing are not counted.

Two invariants a harness must keep, because the label silently credits
nothing otherwise: the outcome must be logged under the **same session
identity** as the searches (one session per episode), and **within
`memory.retrieval_log.use_window_seconds`** of them (default 1 h — an
end-of-episode outcome cannot credit a search older than that). The result
reports `used_ids_recorded` (ids credited to at least one search),
`used_ids_unmatched` (nothing in the window served it),
`used_ids_served_elsewhere` (a search in the window served it, but under
another session id — not "never served", so the two are kept apart) and
`used_ids_errors` (labels the storage layer refused, which is not the same
answer as a miss); at most 50 ids are taken per call, any beyond that
reported as `used_ids_truncated`. The label is **positive-only**: `used_ids=[]`
is the same as omitting it (the result says so under `used_ids_reason`), and
an outcome without `used_ids` says nothing about what was used — an
unlabelled session is not a zero-use session.

**Rule mode (2026-09-08).** The shipped synthesis clusters signals into one
abstract lesson per `(task-type, aspect)` slot and paraphrases freely. A
protocol that distils one situation-specific rule per episode with its
decision-critical values intact (the "Learning on the Job" setting,
`docs/specs/2026-09-08-learning-on-the-job.md`) opts a signal in by giving
`memory_outcome` an `about` that starts with `rule:` — or sets
`memory.lessons.rule_mode: true` to treat every signal that way. Rule
signals are synthesised one call per signal under a separate prompt: the
lesson is one `WHEN <situation> THEN <exact action>` (or `WHEN … do NOT …`
for a failure with no known solution) sentence, `aspect` is `rule`, the
slot key is the situation, and rules are exempt from the cross-key dedup
gate, so look-alike situations with different actions coexist. The
`detail` may carry a fixed block the prompt reads — `SITUATION:`,
`VERDICT:`, `ACTIONS TAKEN:`, `CORRECT SOLUTION:`, `ACTION DIFF:`,
`MUST INCLUDE: a; b` — and a rule that drops a `MUST INCLUDE` value is
retried once. A retry that is empty or still drops a value fails closed, as
does a rule whose outcome or polarity is malformed or contradicts the
signal's verdict: that signal stays pending (`rules_failed`) instead of
becoming guidance, and the batch's other rules still land. Default off; an
extractor without the
rule path synthesises such signals under the shipped prompt instead and
the dream report says so (`rules_fallback`).

Failed rule calls and valid-but-empty rule responses stay pending individually
(`rules_failed` and `rules_empty` in the synthesis report). Plain and rule
extraction failures do not prevent a successful route from committing. A custom
rule extractor must return one rule per handled input and identify failed or
empty input IDs through `last_rule_failed_ids` / `last_rule_empty_ids`; if its
counts do not establish coverage, that route is left pending without writing
its unmatched outputs.

> Single-writer: `memory_outcome` only ever logs a signal — the dream's LLM
> extractor is the sole writer of lessons. With no extractor configured,
> signals accumulate (pruned by retention) and no lessons are synthesised,
> exactly as the cortex behaves without an extractor. The synthesised
> lessons are **auto-injected at session start** by the
> `pseudolife-mcp briefing` SessionStart hook (the "lessons from past work"
> block) — see [Episodes & session lifecycle](episodes.md).

## Background documents — the reference bank

A fifth layer holds *source material* rather than memories: the **reference
bank**, a chunk store for background documents (papers, manuals, specs,
codebases), kept in the Postgres bank's `reference_chunks` table since
schema v57 (release-mode `pseudolife-mcp update` imports a pre-v57 ChromaDB
store).

- `document_ingest(path, source?)` extracts the text of a `.txt` / `.md` / `.pdf` /
  `.html` file, chunks it, and indexes it.
- `document_search(query)` retrieves chunks by exact cosine similarity
  (ties broken by chunk id, so the order is deterministic).

It is deliberately kept apart from conversational memory — nothing ingested
here feeds the cortex, the graph, or the dream pass, and `memory_search`
surfaces document chunks alongside memories without mixing the stores.

**Reading a document again.** The resolved path on the daemon and the
`source` label together identify a document. The label defaults to the
filename you pass, including when you omit it or pass an empty string.
Ingesting readable text again with the same path and label replaces all
its old chunks in one transaction, including any tail you cut off.
If you reuse a scratch file for different texts, give each a different
`source` to keep them all.

For example, `/documents/east/report.txt` and `/documents/west/report.txt`
both default to `report.txt` and keep separate copies. Use distinct labels
to tell their search hits apart. A symbolic link resolves to its target.
Moving or renaming a file to a new path leaves the earlier copy searchable.
In Docker the path is the one **inside the container**. If you mount a
different folder at the same location, change the labels or subdirectories
to keep unrelated documents separate.

The answer gives the label, the new chunk counts and `chunks_replaced`,
the number of previous chunks replaced even if the text was unchanged.
`other_sources`, when present, lists the other labels and their chunk
counts at this path. Changing the label keeps both copies. If extraction
finds no readable text, the tool warns you and keeps any earlier copy.
There is currently no tool to remove an indexed document.

Older banks can contain chunks with no record of their path. These stay
searchable. If any share your label, the answer includes `legacy_chunks`
and a warning. You may see duplicates or earlier versions. Check the
original files and use a fresh label to distinguish the new copy.

**Division of labor: agents extract meaning; the reference bank preserves
the verbatim source.** These are complementary, not competing paths:

- **Understanding is the agent's job.** A capable agent reading a PDF
  through its own harness (vision, layout, tables, OCR of scanned pages,
  judgment about what matters) will always beat the server's text-layer
  extraction. The intended pattern is that the *agent* reads the document
  and writes the load-bearing conclusions into memory — `memory_store` for
  context, `memory_fact_set` for canonical values, `memory_world_set` for
  cited external facts. That distillate is what future retrieval reasons
  over.
- **Verbatim recall is the reference bank's job.** Distillation is lossy at
  ingest time: the agent keeps what looked relevant *that day*, and
  everything else is gone. Ingesting the raw file as well means
  `document_search` can still answer questions nobody anticipated — a
  one-time local embedding pass instead of re-reading the document through
  an agent's context window on every question.

For an important document, do both: distil the key facts into memory *and*
`document_ingest` the file itself.

> **Scope of the server-side parser.** Extraction is intentionally minimal:
> the embedded text layer only, via Chromium's PDFium, which the daemon
> provisions (the Docker image ships it). There is no fallback parser: if
> PDFium cannot load, a PDF ingest is refused as `pdf_engine_unavailable`.
> There is **no OCR** — a scanned, image-only PDF ingests as empty text;
> have the agent read it and store the distillate instead.
>
> **Where it reads from.** Paths resolve on the **server's** filesystem, and
> `document_ingest` reads only from its **documents directories**: with the
> Docker install, copy the file into `~/.pseudolife-mcp/documents` on the
> daemon's host (mounted read-only at `/documents`) and pass
> `/documents/<name>`; to read from another directory, add it to
> `memory.reference.ingest_roots`
> ([Documents directory](configuration.md#documents-directory)).
>
> **What it refuses.**
>
> - Any other path, a relative one, or a link leading out of a documents
>   directory: `document_outside_roots` (or `document_path_not_absolute`; a
>   path with `..` as `document_path_dotdot`).
> - Every ingest when no documents directory is configured:
>   `no_document_roots`.
> - A directory, FIFO, socket or device: `not_a_regular_file`, naming what
>   the path is. It reads only a regular file (a symlink to one inside a
>   documents directory is fine).
> - A file over 64 MiB (enough for a 1,000-page manual as a PDF with
>   figures): `document_too_large`, with its size and the cap, before
>   anything is read; split such a document or ingest the part you need. A
>   file that grows past the cap while it is read is refused the same way.
> - A PDF with more than 10,000 pages, or whose extracted text passes
>   64 MiB: refused (`Failed to read PDF: …; split it into smaller files`)
>   rather than truncated, even when the file itself is under the cap.

## Sense of time + multi-writer attribution (schema v11)

Every canonical write (cortex, world, lessons) carries a **temporal /
provenance stamp** so the agent has a real sense of *when* a fact held and
*who* set it — and so concurrent writers can't silently clobber each other:

- **`tx_time`** — when this version was *written* (wall-clock display).
- **`valid_time`** — when the fact became *true* (event time). A lesson
  synthesised from an outcome signal inherits the signal's observation
  time, not the dream's write time, so the two clocks stay honest
  (bitemporal).
- **`(hlc_phys, hlc_logical)`** — a **Hybrid Logical Clock** that is the
  *ordering authority* for supersession. Wall clocks can jump backwards
  (NTP steps, clock skew across sessions); the HLC is monotonic, so "newer
  wins" is jitter-proof — a later write always supersedes, even if its wall
  time reads earlier. Wall time is display-only.
- **`writer_id` / `session_id`** — which writer/session made the change.
  The daemon reads an `X-PL-Writer` header per request (the stdio shim
  forwards `PSEUDOLIFE_WRITER_ID`) and resolves the session id through the
  five-tier [session-identity](configuration.md#session-identity) contract
  (the shim's `X-PL-Session` header preferred), so a Codex session, a second
  Claude session, and the dream are all distinguishable.

Reads surface this: a serialised fact includes the stamp plus a human `age`
("3 days ago"), and **`memory_history(entity, attribute)`** (full tier)
returns the full version timeline — current + superseded, oldest→newest,
each attributed, values whole. The supersession log records the writer/session too. Since
2026-09-04 the *stamp itself* — `tx_time`, `valid_time`, `writer_id`,
`session_id` — is served by `memory_fact_get(..., verbose=True)`; the
default record carries `asserted_at`/`age`, `last_confirmed` and the
freshness flags, which is what a caller acts on. The REST/Console reads
(`service.*`) are unchanged.

> **Writer topology.** The live path is a single daemon that serialises its
> writes behind one write lock — correct by construction. The schema also
> lays a dormant per-slot `version` column (an optimistic-concurrency
> counter) for a future multi-process writer; no setting selects that
> path yet.
>
> **Collision fix (v0.4) + AGE removal.** The DB role is `pseudolife`; the
> old Apache AGE graph was also named `pseudolife`, which made AGE create a
> `pseudolife` schema that shadowed the real `public` bank. AGE has since
> been removed entirely — edges live in the relational `edges` table (the
> source of truth), so the collision can no longer recur.
> [`ops/migrate_drop_age.py`](https://github.com/Pseudogiant-xr/Pseudolife-MCP/blob/v0.23.1/ops/migrate_drop_age.py) (in the v0.23.1
> release) drops the AGE graph + extension from an existing bank (back up
> first), and every connection still pins
> `search_path` to `public` (asserted on startup).
> `ops/retire_by_writer.py` supersedes a rogue writer's rows in one shot.

## Tool errors and refusals

A memory tool call ends one of three ways: a result, a refusal returned as
a tool error, or a success that changed nothing and says so in a `note`.

**A refusal is a tool error.** It comes back with `isError: true`, and its
text and structured content are the same JSON object:

```json
{
  "error": "unknown_parameter",
  "message": "unknown parameter 'limit' for memory_search; did you mean 'top_k'? Accepted: query, top_k, sources, ...",
  "param": "limit",
  "accepted": ["query", "top_k", "sources", "..."]
}
```

`error` is a stable snake_case code and `message` one sentence naming the
fix. `param`, `accepted` and `action` appear where the refusal knows them.
The general codes are `invalid_argument`, `unknown_parameter`,
`file_not_found`, `not_a_regular_file`, `document_too_large`,
`document_outside_roots`, `document_path_not_absolute`,
`document_path_dotdot`, `document_unreadable` and `no_document_roots`
(`document_ingest`; paths resolve on the server's filesystem, inside its
documents directories),
`unstorable_text` (text that PostgreSQL cannot store: a NUL character, or names
or a list item too long for its indexes; the message names the field and what
to change), `internal_error` (the cause stays in the daemon log) and
`coordination_unavailable` (the board failed inside the call). A tool's own
coded refusal keeps its code (`missing_parameter`, `invalid_park`, ...).
On a write tool, `internal_error` and `coordination_unavailable` add
`mutation: "unknown"`: the write may or may not have happened.

**A repeated `memory_store` stores a second copy.** If the answer to a
`memory_store` was lost, the note may already be in the bank. Making the call
again stores it once more: with the default settings the daemon keeps every
note it is given, also one it already holds. That is meant, because it cannot
tell a repeat from a note you want to store twice. To avoid the copy, search
for the text before you make the call again. If the search finds it, the note
is stored. If it finds nothing, that is no proof: the first call may still be
at work.

**Arguments are checked before the tool runs.** Every tool's input schema
says `additionalProperties: false`. An argument name the tool does not have
is refused as `unknown_parameter`, with a did-you-mean suggestion and the
accepted names. Tools accept `episode` even when the schema omits it.
On `memory_forget` and `memory_consolidation_candidates` it filters notes
by full episode ID, so omit the [session handle](episodes.md) there. Before 0.17.0 such an argument was dropped without a word
(`memory_search(limit=3)` returned the default 8 hits), so a caller that
passed stray arguments now gets an error. Values are range-checked too:
`top_k`, `memory_recent` `n` and the other counts must be at least 1
(`top_k=0` and `memory_dream(limit=0)` are refused); `confidence` is within
0..1; `memory_outcome` `polarity` is `"+"` or `"-"`; `memory_fact_set`
refuses a blank entity, attribute or value; and `memory_history` `as_of`
takes an ISO-8601 date or epoch seconds, not words like "yesterday". Each
is `invalid_argument` naming the parameter, never echoing its value.

The REST route `POST /api/facts/set` answers `400` with the same code and
message to text that cannot be stored. It also answers `400` to `null` or an
object in place of text, and to a confidence that its column cannot hold.
On `/api/facts/set`, `/api/facts/resolve` and `/api/facts/forget`, supply
the entity and attribute names as JSON strings. Other types return `400`
with the field to correct. To forget all facts for an entity, omit
`attribute` entirely. An explicit `null` is refused.

**A no-op stays a success, with a `note`.** The call returns its usual
fields plus one sentence saying what happened and what to do:

- `memory_store`: `empty`, `filtered_meta` (reads as a statement about the
  memory system itself; rephrase as the fact), `below_surprise_threshold`
  (a near-duplicate; no need to retry), `rejected`.
- `memory_get` / `memory_reinforce`: `faded: true` (a wrong id, a forgotten
  or evicted entry).
- `memory_set_add` / `memory_set_remove`: `member_invalid`,
  `member_capped`, `member_not_found`, `member_remove_refused`.
- `memory_graph_review`: `bad_pair`, `bad_store`, `not_pending`,
  `stale_review`, `nothing_retired`, `slot_live` (also per result in a
  batch).
- `memory_forget` matching nothing (`deleted_count: 0` / `removed: 0`).
- `memory_world_set`: `unsafe_source_url` (the fact is not stored;
  `source_url` must be http(s) or empty).
- `memory_outcome` without Postgres or with lessons disabled (not kept; do
  not retry).
- `memory_supersede` / `memory_consolidate`: the refusal sentence is in
  `note`, beside the code in `reason` (the REST routes keep it in `error`).

**The board names what was wrong.** `memory_agents` and `memory_message`
refusals say what to fix: `missing_parameter` what the action needs (`send
needs request_id`), `unexpected_parameter` which parameter the action does
not take and which action does, `unknown_coordination_action` the actions
there are, and `invalid_text` which rule the body broke (blank, NUL, over
8,192 UTF-8 bytes, not UTF-8).
