# Security posture — memory poisoning (ASI06)

A memory system has an attack surface ordinary tools don't: content the
agent *reads* can try to get itself *stored*, and anything stored shapes
every later session. OWASP's agentic-threat catalogue lists persistent
memory poisoning as **ASI06** (published December 2025), and it is the
threat class that decides whether a self-hosted memory server is safe to
put in front of a working codebase.

This page states the threat model and maps every **shipped** mechanism to
the part of it that mechanism actually mitigates — and, at least as
importantly, names what is **not** defended. Vulnerability *reporting*,
the network/auth boundary, and scope live in
[SECURITY.md](../../SECURITY.md); this is the memory-integrity half.
Part of the [user guide](../../README.md#documentation).

Read the mitigations as *containment*, not prevention. None of them stops
a model from being talked into a bad `memory_store`. What they do is bound
how much authority that store can acquire, how visibly, and how cheaply it
can be undone.

## The threat model

**The write path is the agent.** A hostile web page, README, or ingested
document cannot write to the **bank** directly — it can only try to
convince the model to call `memory_store` or `memory_fact_set` on its
behalf, and the dream may then consolidate what was stored. Other writers,
such as the Console's write routes and the daemon's own dream and lesson
passes, act for whoever holds Console access or on what is already stored.
That instruction-following boundary belongs to the model and its host, not
to this server. Assume it fails occasionally.

**Dreams amplify.** The **dream** pass promotes episodic text into
canonical **cortex** facts, and cortex facts outrank raw entries at recall
time. A poisoned entry that survives to a dream becomes a poisoned *fact*
with elevated authority, cited to your own memory rather than to the web
page it came from. Consolidation is therefore the privilege-escalation
step, and most of the mechanisms below sit exactly there.

**Correction does not remediate.** The 2026 literature (MINJA,
arXiv 2601.05504) shows query-only injection against agent memories
succeeding at high rates, and shows that agents cannot be *talked* out of
a poisoned memory — conversational correction relapses. Deletion is the
remediation.

**Content inspection is in the evaded class.** MAFIA (arXiv 2608.03844)
defeats *audited* memory stores from the query interface alone: "factual
cloaks" preserve high semantic similarity and malicious effect while
dropping audit detection from ~83% to under 8% at ~90% attack success.
Anything that reasons about *what the text says* is in that class,
including this project's literal-faithfulness gate — which checks fidelity
to the source note, not trustworthiness of the source. The same work
optimizes *placement* so poisoned records win retrieval competition
against a large benign pool, which makes ranking machinery part of the
attack surface rather than a defense. Defenses that key on *who wrote*
are the class this attack does not straightforwardly evade, and that is
why the mechanisms below are provenance-shaped.

**Board mail is a cross-session channel.** On an authenticated install the
experimental agent board lets one session's text reach another session's
context: the per-turn digest previews up to five pending messages (sender
label and a 100-character excerpt each), `memory_message(action="receive")`
returns them in full, and a wake can start a turn in a parked session. A
session that a hostile page has steered can therefore try to steer its
peers. The mitigations are provenance-shaped too:

- Agent mail is framed as agent-origin under a daemon-verified sender, never
  as a user instruction, and peer text cannot grant user approval.
- Only mail with `origin: "maintainer"`, signed by the maintainer's Console
  passkey, carries the maintainer's authority, and only the `receive`
  result's `maintainer_note` proves it.
- Mailbox access needs a bearer whose principal is on
  `coordination.allowed_principals` (or a paired machine granted board
  access) and a registered adapter's own credential.
- Wakes are policy-gated and capped.
- An open install with no token keeps the board dormant.

None of that stops a model from acting on a persuasive message, so treat
peer mail like any other read content
([Experimental agent coordination](configuration.md#experimental-agent-coordination)).

**The Console signs maintainer actions.** Maintainer mail and board role
changes are proven by a passkey tap in the Console, so script running in
the Console's origin could ask for a challenge at the moment the maintainer
expects a prompt. Every `/ui/` response therefore carries a strict
Content-Security-Policy (`default-src 'self'; script-src 'self'; style-src
'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self';
connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors
'none'; form-action 'self'`), `X-Frame-Options: DENY`,
`Referrer-Policy: no-referrer` and `X-Content-Type-Options: nosniff` (JSON
API answers carry `nosniff` too). The Console has no inline script: its
theme bootstrap is served as `/ui/theme.js`.

**A Console sign-in is a bank bearer.** `pseudolife-mcp console` and the
passkey sign-in each give the browser a bearer of its own, which reads and
writes the bank as the principal it signed in as, for up to 90 days (30
from its last use). It works on the Console's `/api` routes only, never on
`/mcp`, the plugin hooks or the board's mailbox routes, so it cannot act as
an agent session or send board mail, and only a sign-in from an environment
token may change the daemon's settings.

**A passkey is now a way to get such a bearer:** anyone who can use the
maintainer passkey at the Console's HTTPS address can sign a browser in, and
a synced passkey can do that from every device in its sync group. Removing
the key (`pseudolife-mcp maintainer setup --replace` on the daemon's host)
signs out every browser it signed in, and Settings, Signed-in browsers, or
`pseudolife-mcp console --list` / `--revoke` shows and ends any one of them.

**Making a key needs the daemon's host twice.** The link `pseudolife-mcp
maintainer setup` prints carries a one-time sign-in code (five minutes) and a
one-time key code (ten minutes, five tries), both in its fragment, which a
browser never sends to a server. The page takes them out of the address bar
before it draws anything and keeps them in that tab's memory, except across
the one reload a sign-in needs. The API never returns a key code and never
accepts a key: the key made with the link works only after the owner types `y`
on the host, where the command shows its name, time and ID. So the bank's
token alone, or a signed-in browser alone, makes, accepts and replaces no key.
Treat the link like a password while it is fresh: whoever opens it first is
signed in as you, although a key they make still waits for your `y`. Anyone
with a shell or Docker rights on the daemon's host can do all of this.

## Mechanism → threat map

Every row ships today. "Default" says what a fresh install does, because a
mitigation that is off by default is a mitigation you have not got yet.

| Mechanism | Poisoning step it mitigates | Default |
|---|---|---|
| **Provenance tiers** (`user` > `action` > `agent` > `assistant` origin on every write) | A planted `agent`-origin claim cannot silently supersede a user-stated value. `assistant` is the floor tier — a fact the assistant itself stated in a turn, reachable only from a dream whose extraction prompt asks for a `speaker` label — and it cannot supersede a value of **any** other origin: it parks as a contender, and that rule is not gated on `protect_provenance`. The rule covers **scalar and set-valued slots** alike — an assistant claim cannot convert a scalar slot to a set, cannot join a member set any other tier built (it parks), and cannot retract a member it did not put there (the retraction is dropped). Keys on *who asserted*, not on what the text says | On |
| **Contender parking** | A conflicting value is parked *against* the **slot** rather than taking `current`: `memory_fact_get` shows both, `memory_search` flags the slot `contested`, and `memory_fact_resolve` settles it. Poison must win an explicit decision, not a similarity contest | On |
| **Consolidation quarantine** (the two-man rule, `memory.dream.quarantine_low_trust`) | The dream's privilege-escalation step: an untrusted agent-tier claim parks as a **contender** instead of taking `current`, promotable only by an explicit human resolve or an independent second witness | **Off** — opt-in |
| **Human-reviewed merge queue** | Entity-level poisoning: folding a hostile entity into a trusted one would inherit its facts. Merges are **proposals** carrying their evidence; **merge vetoes** block bad **fold directions** at filing; accept/reject writes an audit-stamped `merge_decisions` row (`decided_by=agent` over MCP, `human` via the Console). By default (`judge_mode: shadow`) a background judge's verdict is a lead, never a decision; the opt-in `judge_mode: auto` folds a pair only when two accepts from DIFFERENT models agree on a non-low-differential row — measured 6/6 on one distinct-model pairing of the 2026-09-02 panel (n=6; not itself a recommendation to flip the default) | On (review required by default; `auto` is opt-in) |
| **Review-queue judges** (links, junk, lesson/world duplicates, deep-dream link candidates) | Same class of risk, scoped narrower: `link_judge_mode`'s `auto` accepts/rejects edge proposals (reversible via `memory_graph_unrelate`/supersede); `junk_judge_mode`'s `auto` deletes only under a structural evidence bar (degree <= 2, at most one fact slot); `curation_judge_mode`'s `auto-distinct` is a reversible dismissal, its `auto` retires (not deletes) the losing lesson/world slot; `candidate_judge_mode` turns deep-dream link candidates into filed proposals or dismissed pairs | `shadow` for links/junk/curation (verdict recorded, nothing applied); `candidate_judge_mode` off |
| **Unreachable-orphan sweep** (`orphan_sweep`) | Deletes entities carrying no evidence at all (no edge, fact, lesson, alias, scope or proposal) once older than `orphan_min_age_days`, capped per pass — the one review-queue mechanism that is a plain delete, not a judged accept/reject | Off — the one destructive default that would fire unattended on the first apply after an upgrade |
| **Dream rollback journal** (schema v27) | Blast radius of one bad consolidation pass. Every dream records a run row plus a per-claim pre-image of what each slot held before the write; `memory_dream(action="rollback")` replays it to revert the latest committed pass | On |
| **Engram cross-index** (`memory.traces.enabled`) | Attribution and cleanup: a fact the dream writes from a note links back to that note, so a bad fact is traceable to the entry that fed it and the rest of that entry's output can be found. A fact written directly, or by the dream with tracing off, has no such link | On |
| **Supersession history** (**HLC**-ordered) | Audit. Nothing is silently overwritten, so "when did this value change, and which writer changed it" is answerable after the fact via `memory_history` | On |
| **Writer keying / per-principal tokens** | Narrows the blast radius of a leaked credential: a matched per-principal token *becomes* its caller's writer id, where the singular shared token's holder may assert any writer via `X-PL-Writer` | Single token / open loopback |
| **Source exclusion from consolidation** (`memory.dream.exclude_sources`, default `consolidation` / `reflection` / `status` / `log` / `digest`) | Keeps high-volume, low-value chatter out of the dream's input entirely — those entries stay searchable but are never mined for facts or graph edges, shrinking the surface that can reach canonical authority | On |
| **Serving-side quarantine** (`stale_policy`: `annotate` \| `demote` \| `quarantine`) | Not poisoning per se, but the same family: a fact past twice its TTL is flagged `stale`, can be demoted below fresh records, or — at `quarantine` — has its `value` replaced by a wrapper with the original moved to `last_known_value`, so a rotted value cannot be read as current. `stale: true` means *re-verify at the source*, never "the value is wrong" | `annotate` (flag only) |
| **`memory_forget` + engram links** | Remediation. `scope="memory"`/`"fact"` hard-delete; `scope="lesson"`/`"world"` retire (status flips, row kept with a `store_decisions` audit trail, undoable via `restore_slot` until compaction purges it) — a poisoned lesson/world fact is contained, not purged, until then. Forgetting an entry also retires the dream edges and lessons it alone supported, and each fact whose every note is forgotten or no longer current unless a deliberate write backs it (Postgres); it keeps facts of unknown source and names those it can tie to the entry (`facts_kept_unattributed`), so what remains is yours to inspect and remove | On |

Three of these deserve their exact claim restated, because overselling them
would be the same failure this page is about:

- The **provenance tiers** key on a label the caller supplies, not on
  who actually spoke: `origin=` on a write, or for a dream claim the
  backing entry's `source` tag (`user` and `conversation` map to the
  `user` tier). They stop an honestly labelled agent write from
  displacing a user fact. A write that lies about its own tier is a
  different attack, listed below.
- The **consolidation quarantine** does not stop a poisoned entry from
  being *stored* or *retrieved* — episodic search still surfaces it. It
  stops poison from silently gaining *canonical* authority. And writer
  identity is self-reported over MCP, so the two-man rule raises the bar
  from "one convinced model call" to "two independent-looking writes or
  one human act". That is a mitigation, not an authentication scheme. Its
  preregistration is
  `docs/superpowers/specs/2026-08-09-consolidation-quarantine-design.md`.
- The **merge queue** gates *folds*, not writes. A hostile fact attached
  to a correctly-named entity never goes near it.

## What is NOT defended

Stated flatly, because an inaccurate boundary claim is a worse trust
problem than the limitation it hides.

- **Prompt injection against your agent.** If a hostile document convinces
  the model to call `memory_store`, the store happens. This server has no
  view of the model's context and cannot arbitrate it.
- **Content screening.** There is none, deliberately — see the evaded-class
  note above. Do not read the literal-faithfulness gate, the novelty gate,
  or the contradiction detector as trust filters. In particular the
  **surprise gate** is an *admission* filter that can drop near-duplicates
  when `memory.surprise_threshold` is above `0` (the shipped default,
  `0.0`, is permissive and stores everything): novel malicious content
  passes it preferentially.
- **Cryptographic writer authentication.** Writer identity is
  self-reported over MCP. Per-principal bearer tokens improve on this
  (the token determines the writer id) but agent writers have no signing,
  no attestation, and no way to prove after the fact that a given writer
  really made a given write. This is roadmap, not a promise. The one
  signed channel is the maintainer's: maintainer mail and board role
  changes carry a WebAuthn passkey assertion made in the Console.
- **Origin-tier authentication.** The provenance tier is self-declared in
  the same way. Nothing checks it against who actually spoke, so a model
  steered into calling `memory_store(source="conversation", ...)` or
  `memory_fact_set(..., origin="user")` writes with user-tier standing,
  and the tier rule and the consolidation quarantine treat that write as
  the user's. The tiers defend against an honestly labelled agent write,
  not against a write that misstates its own tier.
- **Ranking as a defense.** Retrieval scoring is optimizable by an
  attacker who can influence stored text. Treat rank as convenience, not
  as a trust signal.
- **Rate or volume anomaly detection.** Nothing notices that one session
  wrote four hundred facts about one entity. The **review queue** and the
  Console's counts are how a human would notice, and only if they look.
- **Ingested-document provenance.** `document_ingest` indexes what you
  point it at inside its documents directories; the reference bank carries
  no trust tier of its own.
- **World-fact citations are not verified.** A **world fact** carries a
  source URL and a quote because someone asserted them. Nothing fetches
  the URL to confirm the quote is there.
- **The host.** Anything with local file or Postgres access owns the bank
  outright. The **bank** is as sensitive as the codebase it remembers, and
  `/health` is deliberately unauthenticated and verbose — reasons not to
  publish the port.
- **The quarantine ships off.** The strongest consolidation-side
  mitigation is opt-in. Turning it on costs you unattended promotion of
  agent-tier claims, which is the trade it exists to offer.

## If you think a memory is poisoned

1. **Do not try to correct it conversationally.** That leaves live poison
   with a correction beside it.
2. **Find it, and follow the engram links before you delete it** —
   `memory_fact_get` on a scalar slot the note may have fed reports
   `source_entries`, the notes a dream traced to that slot. The forget
   removes the note's traces and its `entry:<id>` tokens, so read them
   first. They list only notes a dream traced while `memory.traces.enabled`
   was on, never facts written directly or with tracing off.
3. **Delete it** — `memory_forget(scope="memory", ...)` for the entry. On
   Postgres the same transaction retires dream edges with no other current
   evidence and lessons whose last lineage entry it was; session digests
   that drew on it are retired and queued for regeneration. A cortex fact
   retires (kept as history) only when every note that supplied it is
   forgotten or no longer current and no deliberate write
   (`memory_fact_set`, `memory_set_add`, `memory_fact_resolve`, the
   Console) wrote or confirmed it, whoever made the call.
4. **Read the answer, then remove what is left** — `facts_retired` (the
   first 20) and `facts_retired_count` name the facts it retired.
   `facts_kept_unattributed` (the first 20, with
   `facts_kept_unattributed_count` and a hint) names the current facts of
   unknown source it kept and can tie to the note (by the note's id in
   their provenance, or a slot traced only to forgotten notes): facts
   recorded before 0.30.0, or written or since joined by a dream claim tied
   to no note or by a dream claim or store-time promotion with
   `memory.traces.enabled` off. They are leads, not proven poison: the list
   can name facts the note never supplied and miss ones it did, such as a
   contender or a fact at a slot another current note also traces, and
   past the first 20 only the count remains. A fact with known sources that
   another current note or a deliberate write still backs stays current and
   is not named. Inspect
   each named slot, each slot you noted in step 2 and any other slot the
   note was about (`memory_fact_get`, `memory_history`), and remove what is
   still poisoned at its own granularity: `memory_set_remove` for one list
   member, `memory_fact_set` to replace a value (history kept; check that the
   answer's `action` is `superseded`), or
   `memory_forget(scope="fact", ...)` to delete the slot with its history.
   Dream edges extracted before schema v51 carry no evidence rows and are
   not retired by the cascade.
5. **If a dream did it, roll the pass back** —
   `memory_dream(action="runs")` to find it, then
   `memory_dream(action="rollback")`, which restores each touched slot's
   pre-image, except a value, member or contender whose every note was
   forgotten and that no direct write has backed since: that row is reported `partial:source_forgotten` (a contender
   under `contender_not_restored`).
6. **Read the history** — `memory_history(entity)` gives the dated causal
   chain, which is how you find what else arrived alongside it.

## Hardening checklist

- Turn on the consolidation quarantine
  (`memory.dream.quarantine_low_trust`) if unattended agents write to this
  bank.
- Keep the daemon loopback-bound. If it must be reachable, set
  `PSEUDOLIFE_MCP_TOKEN` — the daemon refuses a non-loopback bind without
  one — and prefer a `PSEUDOLIFE_MCP_TOKENS` map so each caller's token
  *is* its writer id.
- Prefer a local extractor. Consolidation reads everything in the memory
  stream; a hosted extractor endpoint sends it off the machine.
- Back up before you need to. Supersession history and the rollback
  journal are your audit trail, and both live in the bank
  ([backups](configuration.md#backups)).
- Work the **review queue**. Merge proposals accumulate; an unread queue is
  where an entity-level fold eventually gets accepted by whoever is in a
  hurry.

Reaching the bank from other machines widens the network boundary, not the
memory-integrity one: every remote client is still a model making tool
calls. [Sharing one bank across machines](remote-bank.md) covers exposing
the daemon safely (a tunnel or proxy in front of a token-gated daemon,
Postgres kept on loopback) and giving each remote client its own principal,
so its writes stay attributable and its board access is granted by name.

Reporting a break in any of the boundaries above:
[SECURITY.md](../../SECURITY.md).
