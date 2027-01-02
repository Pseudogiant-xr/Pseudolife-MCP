# Deep Dream — operator runbook

Manual, full-corpus graph consolidation. Writes touch the graph only
(cortex/MIRAS untouched); the lesson and world stores are additionally
*listed* for curation (cross-key duplicates), never written.

## Retired REST routes (D9 / Proposal A / B2r)

The 2026-10-23 [D9 decision](../../rust/CUTOVER.md) retired these routes. The
Rust daemon, the only daemon since the Python one was retired, answers each
with `501`; use the replacement where one exists.

| Retired route | Replacement |
|---|---|
| `POST /api/lessons/restore` | `memory_graph_review(action="restore_slot", store="lesson", src="entity\|attribute")` |
| `POST /api/world/restore` | `memory_graph_review(action="restore_slot", store="world", src="entity\|attribute")` |
| `GET /api/curation/retired` | no replacement; no caller |
| `GET /api/graph/communities` | no replacement; no caller |
| `GET /api/graph/proposal-evidence` | no replacement; no caller |

## 0. What runs by itself

Since 2026-09-02 the sweep timer works every queue this runbook describes
before a human or an agent session ever looks at it, one bounded batch per
queue per tick (`memory.deep_dream.judge_batch`), each mode-gated:

| queue | knob | what `auto` applies |
|---|---|---|
| merge proposals | `judge_mode` (`off` / `shadow` / `auto-reject` / `auto`) | rejects that clear the single-vote or two-vote gate; under `auto` also a two-vote accept; a 2-of-3 tiebreak majority (gates below the table) |
| link proposals | `link_judge_mode` | accepts and rejects that clear their gates, alone or with a second opinion; a retype is only recorded (gates below the table) |
| junk proposals | `junk_judge_mode` | keep >= `junk_keep_min_confidence`; delete >= `junk_delete_min_confidence` only under the evidence bar (degree <= `junk_max_auto_degree`, at most one fact slot, no alias) |
| lesson / world duplicates | `curation_judge_mode` | `auto-distinct`: the reversible dismissal; `auto`: also retire the losing slot (reversible — `restore_slot`), leaving the surviving slot unchanged |
| link candidates (Step C) | `candidate_judge_mode` (`off` / `shadow` / `auto`) | one slice per tick after each deep apply: `propose` files an edge proposal (source `deep-dream-judge`), `dismiss` marks the pair distinct (for the merge analyzer too); every judged pair is memoised for `candidate_rejudge_days` |

**Merge proposal gates** (`judge_mode`):

- **Single-vote reject:** one reject at confidence >= 0.8.
- **Two-vote reject** (second opinion): mean >= 0.7, only when the second
  opinion came from a different model (since 2026-09-30).
- **A reject naming a relation** is recorded as `relate` (distinct, but
  related FROM → INTO; since 2026-09-30) and counts as a reject in both
  gates. An applied reject with a relate vote also files that relation as a
  link proposal (source `merge-judge-relate`) for the link judge: registered,
  typed relations only (never the untyped `related-to`, since 2026-10-17),
  at most once per pair, and a failed filing never undoes the reject.
- **Two-vote accept, `auto` only:** on a non-`low_differential` row at
  mean >= 0.6, under the same different-model rule. The second model is
  `judge_second_model`, optionally on its own endpoint `judge_second_url`
  (Console: Deep dream → Merge judge second model / second endpoint URL;
  live, or after a daemon restart while a provider key is set).
- **Tiebreak** (schema v56, `judge_tiebreak_mode`, default `shadow`): a
  `split` row gets one third opinion from `judge_third_model` (optionally on
  `judge_third_url`, key `PSEUDOLIFE_JUDGE_THIRD_API_KEY`), asked only when
  that model is set and is neither the first nor the second. In `auto` a
  2-of-3 majority applies through the two-vote gates: two reject-class votes
  at mean >= 0.7 reject (under `auto-reject` or `auto`), and two accepts at
  mean >= 0.6 fold only under `judge_mode: auto` on a non-`low_differential`
  row. It applies only when the third vote was served by a model other than
  both earlier ones and the second vote's served model is known. Promoting
  the mode keeps the recorded votes and applies from them, while setting
  `judge_third_model` / `judge_third_url` re-judges every queue once.

**Link proposal gates** (`link_judge_mode`):

- **Accept:** at confidence >= `link_accept_min_confidence` the link becomes
  a live edge, `decided_by='dream-judge'`.
- **Reject:** at confidence >= `link_reject_min_confidence`.
- **Retype:** recorded (`judge_relation`) for a reviewer to apply.
- **Second opinion** (schema v56, `link_judge_two_vote`, default `shadow`):
  a first accept or reject below its gate is judged again by the merge
  judge's second model and endpoint (while `judge_second_opinion` is on).
  In `auto`, and only while `link_judge_mode` is `auto`, two agreeing
  accepts or rejects from different models at mean >=
  `link_two_vote_min_confidence` (0.7) apply; a retype never does.
  Promoting the mode keeps the recorded votes and applies from them, while
  changing the gate re-judges every queue once.

**Promoting a mode from `shadow`:** read `review_queue.judge_agreement`
in `memory_dream(action="status")` / `GET /api/dream/status` first (schema
v56). It scores every vote the judges recorded against the decision a
human or agent later took on the same row, over the last 90 days: per
opinion `voted` / `agree` / `precision`, and `agreed_two` /
`majority_three` for the rows the two-vote and tiebreak gates would have
applied. A mode is promoted on that number and its `n`, not on a ladder
panel from another month; the judges' own applied decisions are excluded,
and decisions from before v56 carry no votes and are not scored (see
[Dreaming](../guide/dreaming.md#deep-dream--full-corpus-graph-consolidation)).

**Turning it all off:** `memory.deep_dream.judges_enabled: false` stops
every judge stage in one move, and with them the ordinary sweep's filing of
duplicate entities. The mechanical tick keeps running; in a deep apply
`analyzer_file_duplicates` and `orphan_sweep` have their own switches, and
`dream.enabled: false` stops the sweep timer but not a manual deep apply.

**A judge that never records a verdict:** since 2026-12-12 the merge, junk
and curation judges read only a reply that is wholly its JSON answer
(whitespace or one three-backtick code fence around it), in every mode,
`shadow` included, because text around the JSON may be an echoed example.
A model that wraps its JSON in other text gets no verdicts from them: the
rows stay pending and unjudged, and every tick that asks logs `deep-dream judge
failed:`, `deep-dream junk judge failed:` or `deep-dream curation judge
failed:` with an error holding `the reply has text around its JSON` (grep
the daemon log for that phrase). Point the judges at a model that answers
with JSON only (`memory.deep_dream.judge_url` with `judge_model`; without
`judge_url` they use the dream extractor's model; for merges also
`judge_second_model` and `judge_third_model`), or set that judge's mode to
`off`. The link and candidate judges are not affected. See
[Judge replies must be wholly JSON](../guide/dreaming.md#judge-replies-must-be-wholly-json)
for the accepted shapes and the second- and third-opinion cases.

**Snapshot and rate limit:** a judge that is about to delete or fold writes
the graph snapshot first. The snapshot covers the five graph tables only; a
curation `auto` forget does not need it, because since 2026-09-03 a forget
retires the row with a `store_decisions` audit entry and
`memory_graph_review(action="restore_slot")` undoes it. Each judge applies at most one `judge_batch` slice
per tick, which is also the rate limit.

**Which model name the distinct-model check reads:** merge rows judged
before this build carry the judge's CONFIGURED model name; second opinions
stamp the SERVED name, so the distinct-model check also refuses a second
opinion from the same extractor object or the same configured name — a
dated served id for one physical model cannot pass as a second model. The
check reads the SERVED names, so a second endpoint that answers
`claude-fable-5` with the first opinion's model (the Codex shim's launch
default, 2026-09-03 to 2026-09-11) is refused too. The judge result's
`served_model_mismatch` / `served_model_mismatches` and a warning line name
any endpoint that served another model than it was asked for.

**Day-one behaviour on an existing bank:** with `judge_mode: auto-reject`
set in `config.yaml` (the code default is `shadow`; the measured
configuration is in
[Dreaming](../guide/dreaming.md#deep-dream--full-corpus-graph-consolidation))
and `judge_second_opinion` defaulting on, the reject gate widens from
single-vote >= 0.8 to ALSO two agreeing votes at mean >= 0.7 without any
config edit — measured 8/8 on the 2026-09-02 rows — but since 2026-09-30
only when the two votes came from different models:

- With neither `judge_second_model` nor `judge_second_url` set (or a second
  model equal to the first's), the second-opinion pass is skipped outright,
  no model call and no vote, and the waiting rows are counted
  (`second_opinion_skipped_same_model`).
- A pair whose sameness only the served names reveal is recorded, counted
  (`auto_reject_refused_same_model`) and applied by nobody.

> [!WARNING]
> A wrong reject, auto or human, also writes `dismissed_pairs`, which has
> no expiry and no un-dismiss route (a SQL delete of the row is the only
> undo). Since 2026-09-03 every merge reject writes the canonical pair so
> the verdict outlives its proposal row.

Read the orphan census before switching the sweep on:
`memory_dream(action="deep")` reports `would_orphan_count` /
`would_orphan`.

**How much evidence the merge judge reads** is its own knob,
`memory.deep_dream.judge_snippet_max_chars` (Console: Deep dream →
Merge-judge snippet chars), separate from the review surfaces'
`snippet_max_chars`. Leave it at **240** — the cap every published judge
number was measured at. The 2026-09-03 rerun of the same 63 rows at 3000
chars made Opus accept more and be wrong more often (accept precision 0.70
vs 0.85, the two-vote auto-fold gate 6/7 vs 4/4, replicate disagreement
6/63 vs 2/63) while rejects stayed clean
(`evals/results/queue-judge-ladder-20260903-fulllen.json`). Note the
`low_differential` stamp is computed from the truncated texts, so the cap
also moves the auto-accept precondition. Raise it only behind a new ladder
run.

Every verdict is recorded on the row (`judge` / `judge2` blocks in the
review payloads; `curation_judgments` for slot pairs) whatever the mode, so
what is left pending is exactly what the judges could not settle: below-gate
confidence, a `split` second opinion, a `low_differential` accept, a junk
delete above the evidence bar, and rows whose reply a merge, junk or
curation judge refused (no verdict is recorded for those). The apply pass also files the Console's live
analyzer duplicate findings into these queues (`analyzer_file_duplicates`)
and — once you switch it on — deletes week-old entities with no evidence
and no mention (`orphan_sweep`, off by default, at most
`orphan_max_per_apply` per pass, audited `dream-auto` / `deleted`). A
curation verdict memoised under a lower mode is not applied when you raise
the mode; the pair is re-judged after `curation_rejudge_days`. The measured
floor for each judge was set by the frozen `evals/queue_judge_ladder.py`
(since deleted) over `evals/results/queue-judge-panel-20260902.json`; a mode
is only flipped to `auto` where that artifact supports it (see the CHANGELOG
entry).

## 1. Preview (no writes)

`memory_dream` and `memory_graph_review` are in the `full` tier: if your client
does not list them, call `memory_toolset(action="expand")` until it reports
`full`.

Call `memory_dream(action="deep")` (dry-run by default). Over MCP the
response is bounded: when the JSON text would exceed ~250 KB, each list is
cut to its leading 40 items (fewer if still over) and `truncated` maps each
cut key to its full length, with a `hint`. Cut candidates and duplicate
listings resurface on the next pass; the pending merge proposals are always
listed in full by `memory_graph_review(action="list")`. A 316-proposal queue
with snippets was 1.12 MB on the wire on 2026-09-20, past the 1 MiB event
limit in the SDK client, and failed as a phantom disconnect. The Console
and the sweep tick read the unbounded service result. Review:

- `rescored` — agent edges whose confidence will change.
- `would_supersede` — hard type-violation edges to be auto-superseded.
- `would_merge` — exact-duplicate entity pairs to be merged: one name in two
  spellings (step 2). Check these: a merge is not reversible.
- `would_merge_propose` / `would_junk` — review-queue proposals; items flagged
  `already_proposed: true` will be skipped by apply (the dedupe indexes cover
  any status, so rejected proposals are sticky). A `same-words` reason marks
  two names with the same words that an apply does not merge by itself. Read
  the text after `same-words:` for why: the names may differ, or they may be
  one name in two spellings that an earlier verdict or an alias keeps apart
  (step 2). The list shows the pairs the next apply takes up, at most 20 new ones
  per set of words. It does not file one whose entity it merges or deletes
  first, and later applies take up the rest. New proposals come before those
  already filed, because a long list is cut as said above.
- `candidates` — semantic cross-session link candidates (src/dst + truncated
  context snippets; `snippets=false` omits them).
- `merge_proposals` — pending near-duplicate merges (write-time dedup +
  analyzer), each side enriched with display/etype/degree/scopes/snippets;
  accept folds `from` into `into` as shown. Each side's snippets lead with
  entries exclusive to that side (shared co-mentions only fill remaining
  slots), and the row carries `evidence_overlap` (shared share of the shown
  snippets) plus `low_differential: true` when a side has no snippets, the
  sides share at least half, or one side's evidence pool is wholly
  contained in the other's — evidence that cannot distinguish the
  referents. (Both fields ride the snippets: `snippets=false` omits them
  along with the evidence itself.) The direction is re-derived
  from CURRENT evidence (degree + fact count) at both display and accept
  time — insert-time orientation goes stale as the graph grows — so a
  batch of accepts can legitimately flip a later pair's direction between
  the listing and the click.
- `lesson_duplicates` / `world_duplicates` — cross-key near-duplicate slot
  pairs in the lesson / world stores (slot supersession only dedups within
  one key, so these accumulate silently). Listing-only, in dry-run AND
  apply; settle them in step 3c.

## 2. Apply self-clean

`memory_dream(action="deep", apply=true)`. The daemon first dumps the five
graph tables to `data_dir/graph_snapshots/graph-<stamp>.json` (the `snapshot`
field in the response; newest `memory.deep_dream.snapshot_keep` files kept) and
refuses with `snapshot_failed` if the dump can't be written. A full
`pwsh ops/backup.ps1` on the host remains good practice before big passes, but
the in-daemon snapshot is now the enforced floor.

Apply then re-scores agent edges and — **unless you have set
`memory.deep_dream.auto_apply_safe: false`, it defaults to `true`, so this
happens automatically and unreviewed** — supersedes violating edges and merges
exact-duplicate entities. An exact duplicate is one name in two spellings:
letter case, quotation marks around the whole name and which single separator
joins two words (white space or one of `- _ / . :`) make no difference (single
quotation marks count when the name ends in a digit); every other sign, every letter of every script, the word order and a separator between
two digits do (`rust/daemon/src/same_name.rs` has the whole rule). Names with
the same words that differ in one of these go to the review queue with the
reason `same-words`, for you to judge in step 3b, unless a merge veto refuses
the pair (two different versions, for example). The merge judge does not accept
a `same-words` row on its own; a pair already queued for another reason keeps
that reason and its rules. A pair dismissed or rejected before is never merged
here, and while two spellings of a name are told apart, an apply merges no spelling of
it (the merge judge in `auto` can still accept a pair queued for another reason). An apply files at most 20 new `same-words` pairs per set of words
(many names that share only a year or `API` pair up with each other); the pairs
left over are filed by later applies, unless the sweep's analyzer, which files a
few duplicates a tick, queues them first. The two halves are NOT equally reversible:

- **Supersession is reversible.** It is an `UPDATE edges SET superseded_at`
  (`rust/daemon/src/storage/graph.rs::supersede_edge`); the row survives and an explicit
  human re-assertion revives it.
- **An exact-duplicate merge is a delete, and is not reversible from inside
  the daemon.** After re-pointing edges, fact/lesson refs, aliases and sources
  onto the survivor, `merge_entity` runs `DELETE FROM entities` on the
  folded-away entity, and the FK CASCADE takes that entity's leftover aliases,
  sources, community rows and edges with it. Nothing anywhere in the daemon
  reads a `graph_snapshots/*.json` file back in — the snapshot path only
  writes and prunes. Treat the snapshot as a forensic record of what the graph
  looked like beforehand, not as a restore path. Rolling back a bad merge
  means `ops/restore.ps1` from a backup.

Set `memory.deep_dream.auto_apply_safe: false` if you want no merge without
a verdict. The review-queue proposals (`merge_proposed`,
`junk_proposed`) are populated either way — that half is non-destructive.

## 3. Step C — settle candidates (this session)

Judge each `candidate` from its `src_snippets`/`dst_snippets` (dispatch
subagents for large batches: give each the pair with its snippets, and ask for
one of the three answers below):

- **Related** → collect `[{src, relation, dst, similarity, rationale}]` and call
  `memory_graph_review(action="propose", proposals=...)`. The gate
  (edge_confidence + is_hard_type_violation) drops junk automatically.
- **Distinct** (name-similarity or shared-context noise) →
  `memory_graph_review(action="dismiss_pair", src=..., dst=...)` — the pair
  stops resurfacing and frees its top-k slot.
- **Unsure** → leave it for the Console's **Review** view; don't guess.

## 3b. Step C — triage entity proposals (this session)

**Near-duplicate merges.** Judge each `merge_proposals` item from its per-side
snippets/scopes. A proposal a background sweep has already judged carries a
`judge` block (verdict/confidence/note/model, schema v30) — treat it as a
lead, never a decision: read the evidence yourself and disagree freely.

A `relate` verdict (since 2026-09-30: a reject that named a relation) says
the pair is distinct but related, with its `relation` on the block (FROM →
INTO as listed): if you agree, reject the merge and relate the pair
(`action="relate"`) rather than only rejecting it.

A `low_differential: true` item warrants extra skepticism: its shown
evidence cannot tell the two names apart, so a merge needs support beyond
the snippets (name shape alone is not enough — rule 1 of the judge prompt).

Items sharing a `group` value pivot on one entity (the write-dedup detector
files up to three matches per mint) and are ONE where-does-it-belong
decision — accept at most one; the first accept deletes the shared entity,
and the group's other items then move to new ids or close (below):

- **Same referent** → `memory_graph_review(action="accept_merge",
  proposal_id=...)` — applies immediately and irreversibly (it deletes the
  `from` entity, per step 2); logged to the recent-merges audit as
  `decided_by=agent`.
- **Distinct** → `memory_graph_review(action="reject_entity", proposal_id=...)`
  plus `dismiss_pair` so the pair never re-proposes.
- **Unsure** → leave pending; disjoint `scopes` is a strong distinct signal.

**An accept happens whole or not at all.** When accepting a merge or a junk
entity fails part way, nothing is recorded, the proposal stays pending and you
can accept it again.

**After any entity fold, list again.** Since 2026-12-11 a fold (an
accepted merge, the merge judge's accept, the step 2 exact-duplicate merge
or the Console's manual merge) moves each pending merge and link proposal
naming the folded entity onto the survivor under a new id, or closes it
when it cannot move (for example a self-pair, a duplicate of another
proposal, a name veto or variant conflict, or a dismissed pair; a pending
junk proposal on the folded entity always closes). Each writes a `merge_decisions` row:
`moved` (naming the new id) or `closed` (naming the fold and why), both
keeping the old votes, and neither counts as an accept or reject in the
accept rate, judge agreement or junk tombstones. A moved proposal starts
with no votes and is judged afresh, because votes on the old pair are not
evidence about the new one. Accepting or rejecting an old id answers
`not_pending` (its note names a merge move as one cause), so re-run
`memory_graph_review(action="list")` and decide on the current ids; a
batch still holding an old id is refused for it the same way.

**Junk entities.** The dream also proposes over-extraction artifacts for
deletion — `would_junk` in the dry run, counted as `junk_proposed` on apply.
On `apply=true`, a pending junk proposal whose entity carries **no edges
and at most the one fact slot it was minted from** is auto-deleted
(`junk_deleted` in the result, recorded as a `dream-auto` decision in
`merge_decisions`). Links and facts are counted again in the deleting
transaction, and an entity with an alias is left for you, because an alias is
what a merge leaves of the entity it took in. A deleted entity re-mints when
its name is mentioned again; what it held comes back only from a backup.
Accepting a junk proposal also writes a
durable tombstone in `merge_decisions`: if the same name re-mints and is
re-flagged, it is auto-deleted with the **degree** half of that guard
relaxed to the detector's own `junk_max_degree` bar — so an `apply=true`
deletes more than the zero-edge rule alone would; never-judged names keep
the strict guard. The fact-count half holds either way: a tombstone is
permanent (nothing removes a `merge_decisions` row), so a name that has
since become a real, fact-bearing entity must not be deleted unattended
on the strength of an old verdict. Fact slots are counted by subject name
as well as through the fact-to-entity cross-index, so facts orphaned by an
earlier deletion (which NULLs the link) still count as evidence. Anything
evidence-bearing — an edge past the applicable bar, more than one fact
slot — sits pending until someone votes.

A junk-flagged entity can also wait in the merge queue: in a `same-words` pair,
in one the sweep's analyzer filed, or in one queued before it was flagged.
Deleting it removes that merge proposal too.
`merge_proposals` does NOT carry the junk proposals: get their `proposal_id`s from
`memory_graph_review(action="list")`, where they appear as `kind: "junk"`.

- **Genuinely junk** (extraction noise: a fragment, a mis-parsed span, an
  entity with no real referent) → `memory_graph_review(action="accept_junk",
  proposal_id=...)`. This is a **hard delete of the entity**, with the same
  CASCADE and the same non-reversibility as a merge — read the reason and the
  display name before accepting, and prefer leaving it pending when unsure.
- **A real entity** → `memory_graph_review(action="reject_entity",
  proposal_id=...)` — keeps the entity, closes the proposal, and records a
  `junk:<canonical>` keep tombstone in `dismissed_pairs` so the name is
  never re-filed or auto-deleted after a re-mint.
- **Unsure** → leave pending; it costs nothing but a queue slot.

## 3c. Step C — settle lesson/world duplicate listings (this session)

Judge each `lesson_duplicates` / `world_duplicates` pair from the values shown
(each side carries entity/attribute/value, plus polarity/outcome/about for
lessons and source_url for world facts). Pass `a_key`/`b_key` and retired
keys exactly as listed: a key is the normalized `entity|attribute`, and a
literal `|` inside a name is spelled `%7C` (`ci%7Ccd-deploy|approach`).
Nothing is ever auto-deleted:

- **Duplicate** → keep the better-keyed slot; drop the other via
  `memory_forget(scope="lesson"|"world", ...)` (or re-write the surviving
  slot first to fold in anything the dropped one added). A forget RETIRES
  the slot (row kept, audit row in `store_decisions`): undo it with
  `memory_graph_review(action="restore_slot", store=..., src="entity|attribute")`.
- **Distinct** → `memory_graph_review(action="dismiss_slot_pair",
  store="lesson"|"world", src=<a_key>, dst=<b_key>)` (REST equivalent:
  `POST /api/curation/dismiss-duplicate`) — the pair is persisted
  (namespaced in `dismissed_pairs`) and never re-listed.
- **Unsure** → leave listed; the pair costs one of the
  `memory.deep_dream.curation_top_k` slots until settled.

The same pairs are reviewable by a human in the Console: the Review view's
"Store curation" panel (fed by the standing
`GET /api/curation/duplicates`, so no dream run is needed) renders each side's
entity/attribute/value plus context and offers the distinct verdict as a
confirm-gated "Mark distinct" button.

## 4. Confirm in the Review view

Open the Console's Review view → `proposed_link` findings → accept
(promotes to a real edge) or reject, per item. With `link_judge_mode: auto` the sweep has already
settled every link whose verdict cleared its gate; what remains carries the
link judge's `judge` block (verdict, confidence, note, and the corrected
relation of a retype) beside the evidence. Nothing reaches `edges`/recall
until a verdict — yours, an agent's, or the judge's — accepts it. The
"recent merge decisions" list under the queue shows what was applied or
rejected in step 3b (decided_by=agent, or dream-judge for the sweep's own
verdicts), newest first, with the merge and junk proposals a fold closed
but never `moved` rows or closed links.
