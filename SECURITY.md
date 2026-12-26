# Security Policy

## Reporting a vulnerability

**Please do not open a public issue for security problems.**

Report privately via GitHub's private vulnerability reporting:
**Security tab → "Report a vulnerability"** on this repository. You'll get an
acknowledgement within 7 days. This is a solo-maintained project — fixes are
best-effort but security reports jump the queue.

## Supported versions

Pre-1.0: only the latest release (and current `master`) receives fixes.
The Python package on PyPI (frozen at 0.27.0) and the archived Python daemon
image receive no fixes; update to the latest release.

## Threat model — what the design promises

Pseudolife-MCP stores *your agent's memory* — treat the bank as sensitive.
The shipped configuration is deliberately conservative:

- **Loopback by default.** The daemon and Postgres publish to `127.0.0.1`
  only; the extractor sidecar is never published to the host at all. The
  network boundary — not the default Postgres password — is the guard.
- **Token-gated off loopback.** A daemon run directly on a host *refuses* to
  bind a non-loopback address without `PSEUDOLIFE_MCP_TOKEN` (or a parsed
  per-principal `PSEUDOLIFE_MCP_TOKENS` map) set — it logs the refusal and
  exits. Per-principal tokens also *become* the writer identity of their
  caller, which narrows the blast radius of a leaked credential: a
  compromised principal token asserts only its own writer id, where the
  singular shared token's holder may still assert any writer via
  `X-PL-Writer`.
- **`PSEUDOLIFE_MCP_TRUST_BIND` is the documented exception to that, and the
  shipped compose stack sets it.** In a container the daemon must bind
  `0.0.0.0` to be reachable at all, so the flag is the operator's assertion
  that the boundary is enforced *outside* the process — and in the shipped
  stack it is: the container's port is published only to `127.0.0.1`. With
  the flag set the daemon warns and continues instead of exiting. Do not set
  it for a host-run daemon; there is nothing outside the process enforcing
  the boundary there.
- **The Cortex Console is two surfaces, gated differently.** The static SPA
  shell (`/`, `/ui/*`) is open by design — it is code, no data. The data
  endpoints (`/api/*`) sit behind the same bearer token as `/mcp` *when a
  token is configured*; a browser signed in to the Console passes too, for at
  most 90 days and 30 without use, except on the board's mailbox routes
  (`/api/coordination/*`), the hook routes (`/api/hook/*`),
  `/api/daemon-notice` and `/api/console/link`. With no token set the token check passes
  unconditionally, and what actually guards `/api` is a loopback
  `Origin`/`Host` check: a non-loopback `Origin` (CSRF) or `Host` (DNS
  rebinding) is rejected. That is a browser-facing guard, not
  authentication — anything that can make a loopback-looking request to a
  tokenless daemon can read the bank.
  The maintainer actions under `/api/maintainer` (a board message sent as
  the maintainer, withdrawing a sent message, a conductor or coordinator
  role change, adding a passkey (after the first, which the one-time
  enrolment code admits), cancelling or revoking one) need more than the bearer: each is
  signed with the maintainer's WebAuthn passkey, user verification
  required, and a tokenless daemon refuses them all. Every `/ui/`
  response carries a strict `Content-Security-Policy` (no inline or
  foreign script, no framing), so script injected inline or from another
  origin cannot run to request its own maintainer challenge.
- **`/health` is unauthenticated and verbose.** It is an open liveness probe
  by design, and it reports more than "ok": package version, schema version,
  storage backend, whether a token is set, the `bank` fingerprint (16 hex
  characters; it tells banks apart and is not a secret), durable-save error
  count, the image's `build` stamp (`git_sha`, `dirty`, `built_at`,
  `source`), `coordination` (whether the board is on, and its wake caps),
  `updates` (the newest known release, when it was checked, and the
  unattended-update switches), the hooks digest, memory headroom, the
  embedder in use, the last backup's age, the `extractor` state with a
  `stall` record (reason, times, failure count, a cause code and the stall
  line with its URL, user, host and error text left out) when dreams have
  stopped, and flags such as `dream_tracking_error` (a code only) and
  `capacity_warning`. When the daemon is degraded it adds a
  startup-refusal message, the raw database error string and a `not_ready`
  reason, which can carry DSN-shaped detail. Anyone who can reach the port reads all of it.
  Fine on the loopback default; a reason not to publish the port.
  `pseudolife-mcp expose tailscale` refuses a daemon without a token, but
  `/health` stays unauthenticated, so after it every machine on the tailnet
  can read this payload.
- **Programs are found by absolute path.** The programs Pseudolife looks
  up and then runs by the path it found (`tailscale` for `expose`, `pg_dump`
  for `backup`, `codex` for Codex setup, `claude` and `codex` for the
  extractor shim) are found only in absolute `PATH`
  directories or the program's known install location, never in the
  current directory. A program the client starts by its bare name, such as
  `docker` in `update` and `test-login`, is found by the platform's own
  program search instead, which for the native client does not include
  the current directory.
- **Postgres is never LAN-exposed.** Remote clients only ever reach the
  daemon.

## Memory poisoning

> **Full threat model and mechanism map:**
> [Security posture — memory poisoning (ASI06)](docs/guide/security-posture.md).
> It maps every shipped mitigation to the step it contains, states what is
> *not* defended, and carries the remediation and hardening checklists. The
> summary below is the part that bears on what we want reported.

A memory system has an attack surface ordinary tools don't: content the
agent *reads* can try to get itself *stored*, and anything stored shapes
every later session. OWASP's agentic-threat catalogue lists persistent
memory poisoning as **ASI06** (December 2025). The 2026 literature
(MINJA, arXiv 2601.05504) shows
query-only injection against agent memories succeeding at high rates — and
that agents cannot be *talked* out of a poisoned memory (conversational
correction relapses; deletion is the only remediation).

How this maps onto Pseudolife:

- **The write path is the agent.** A hostile web page or document cannot
  write to the bank directly: what it says reaches the bank only when it
  convinces your model to call a tool such as `memory_store` on its
  behalf, and the dream may then consolidate what was stored. Other
  writers, such as the Console's write routes and the daemon's own dream
  and lesson passes, act for whoever holds Console access or on what is
  already stored. That instruction-following boundary is the model's, not
  this server's; assume it will occasionally fail.
- **The surprise gate is an admission filter, not a trust filter.** It
  can drop near-duplicates when `memory.surprise_threshold` is above `0`;
  the shipped default (`0.0`) is permissive and stores everything. Novel
  malicious content passes it *preferentially*.
  Do not mistake novelty gating for a defense.
- **No content screen is a defense either.** The 2026 attack literature
  (MAFIA, arXiv 2608.03844) defeats *audited* memory stores from the
  query interface alone: "factual cloaks" keep high semantic similarity
  while preserving malicious effect, dropping audit detection from ~83%
  to under 8% at ~90% attack success. Any check that inspects *what the
  text says* — semantic screens, and this project's literal-faithfulness
  gate, which checks fidelity to source, not trustworthiness of source —
  is in the evaded class. The same work optimizes *placement* so poisoned
  records win retrieval competition against a large benign pool; ranking
  machinery is part of the attack surface, not a defense. Defenses that
  key on *who wrote* (provenance tiers, writer keying, source tags) are
  the class this attack does not straightforwardly evade.
- **Dreams amplify.** The consolidation pass promotes episodic text into
  canonical cortex facts that outrank raw entries at recall time. A
  poisoned entry that survives to a dream becomes a poisoned *fact* with
  elevated authority. Mitigations that exist today: provenance tiers
  (`user` origin outranks `action`, which outranks `agent` — a claim
  labelled agent-origin cannot silently overwrite a user-stated fact; the
  label is the caller's, see below),
  per-entry `source` tags, `source="status"` exclusion from dream
  extraction, the engram cross-index (a fact the dream writes from a
  note while `memory.traces.enabled` is on, the default, links back to
  that note, so it is auditable to the entry that fed it; a fact written
  directly, or by the dream with tracing off, has no such link), and —
  opt-in via `memory.dream.quarantine_low_trust` — the
  two-man rule: an untrusted agent-tier claim parks as a visible
  contender instead of taking `current`, promotable only by an explicit
  human resolve or an independent second witness. The quarantine's claim
  is deliberately narrow: it does not stop a poisoned entry from being
  stored or retrieved — episodic search still surfaces it — it stops
  poison from silently gaining *canonical* authority.
  The tier itself is declared by the caller, not verified: a write's
  `origin=` argument, or for a dream claim the backing entry's `source`
  tag (`source="user"` or `"conversation"` maps to `user`). A model
  steered into labelling its own write `user` gets user-tier standing,
  and the tier rule and the quarantine both treat it as one. The tiers
  stop an honestly labelled agent write from displacing a user fact; they
  do not establish who actually spoke.
- **Board mail is another read path.** On an authenticated install, peer
  sessions' messages reach the agent's context through the board (digest
  previews, `memory_message` receive, wakes). They are framed as
  agent-origin and cannot grant user approval, but a steered session can
  still try to steer its peers; see the
  [security posture](docs/guide/security-posture.md#the-threat-model).
- **Remediation is deletion, not correction.** If a poisoned memory lands:
  `memory_forget(scope="memory")` the entry. On Postgres that also retires,
  in the same transaction, the dream edges and lessons it was the last
  surviving source of, and queues affected session digests for
  regeneration. It retires a cortex fact only when every note that
  supplied it is forgotten or no longer current and no deliberate write
  (`memory_fact_set`, `memory_set_add`, `memory_fact_resolve` or the
  Console, whether a person or the model made the call) wrote or confirmed
  it. It never retires a fact whose sources are not fully known: one
  recorded before 0.30.0, or one written or since joined by a write of
  unknown source (a dream claim tied to no note, or a dream claim or
  store-time promotion made with `memory.traces.enabled` off). Check the
  answer: `facts_retired` and `facts_retired_count` name what it retired,
  and `facts_kept_unattributed` (the first 20, with
  `facts_kept_unattributed_count` and a hint) names the current facts of
  unknown source it can tie to the forgotten note. Those are leads, not
  proven poison, and not a complete list: it can name facts the note never
  supplied and miss ones it did. A fact with known sources that another current note or a
  deliberate write still backs is kept and not named. Inspect those slots
  and any other slot the note was about, and remove what is still poisoned
  yourself:
  `memory_set_remove` for one list member, `memory_fact_set` to replace a
  value (history kept; check that the answer's `action` is `superseded`), or `memory_forget(scope="fact")` to delete the slot
  with its history. Supersession history is your audit trail.
  Telling the agent "that was wrong" only adds a correction alongside live
  poison.

The consolidation quarantine above implements the preregistration in
`docs/superpowers/specs/2026-08-09-consolidation-quarantine-design.md`
(ships off; writer identity remains self-reported over MCP, so the rule
raises the bar from "one convinced model call" to "two independent-looking
writes or one human act" — a mitigation, not an authentication scheme).
Not yet built (roadmap, not promises): cryptographic writer authentication,
the stronger form.

## In scope

Reports that break one of those promises are exactly what we want to hear
about, e.g.:

- Bypassing the bearer-token gate on the daemon or Cortex Console.
- SQL injection through any MCP tool argument or Console endpoint.
- XSS or content injection in the Cortex Console (it renders
  memory/graph content — hostile memory text must stay inert).
- Path traversal / arbitrary file read via `document_ingest` or config
  endpoints.
- Unsafe deserialization (e.g. of a transfer archive that
  `pseudolife-mcp import` reads).
- Anything that lets one MCP client read or write another machine's bank
  through the daemon.
- A path that lets *content* (a stored memory, an ingested document, graph
  text) execute, exfiltrate, or write to the bank without a tool call —
  i.e. a break in the "the write path is the agent" boundary above.

## Out of scope

- The default `pseudolife` Postgres password on the stock loopback-only
  stack (documented boundary; override via `POSTGRES_PASSWORD` in
  `ops/.env` if your setup differs).
- Deployments that publish the daemon or Postgres beyond loopback *without*
  the token, contrary to the docs — the daemon already refuses the
  footgun configuration it can detect. Setting `PSEUDOLIFE_MCP_TRUST_BIND`
  on a host-run daemon deliberately waives that refusal; doing so and then
  exposing the port is an operator choice, not a defect.
- Resource exhaustion of your own local daemon by your own client.
- The model *choosing* to store attacker-authored text it read (prompt
  injection against the agent) — that boundary belongs to the model/host;
  this file documents how to contain and remediate it, and hardening that
  containment is in scope.
- Vulnerabilities purely in upstream dependencies (report upstream; we
  track and take patched releases).

## Hardening pointers

See the guide's sections on
[LAN sharing](docs/guide/configuration.md#sharing-memory-on-the-lan)
(`PSEUDOLIFE_MCP_TOKEN`) and
[backups](docs/guide/configuration.md#backups), plus the compose file's
port-binding comments — backups are part of your security posture too.
