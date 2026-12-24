# Board harness (slice W2-F)

Replays the Python daemon's recorded answers against the Rust daemon on a
disposable bank (`pl_cf_w2f_*`, created through the test login), one scripted
scenario at a time. The contract is the "coordination board" section of
`../../spec.md`. Only scenarios with a recording under `goldens/` replay;
today that is `mail`.

```
cd rust/daemon/harness
python -m board.run golden  --rust-bin PATH [--only NAME ...] [--out FILE]
python -m pytest board/test_norm.py board/test_run.py
python -m pytest board/test_boundary.py
python -m board.boundary
python -m board.boundary --shared-clock
python -m board.boundary --select host-identity json-keys
python -m board.boundary --ci
```

The `live` and `mutants` modes, `--record` and the `mixed` chain ran the
Python daemon beside the Rust one. They left with the frozen Python package
(#2127) and now refuse, naming golden mode. The scenario descriptions below
are the corpus those modes ran; scenarios without a recording have no runner.

The `lease_recovery` scenarios cover missed-grant retry, live and stale waiters,
notice recovery across refused pages, accepted acquisitions and short renewals,
obsolete grants, all three privileged peer-budget exclusions and interleaved peer
bells for Codex and non-Codex listeners. They are registered in the complete
board corpus.

`conductor-wake` and `conductor-wake-fences` cover ordinary conductor mail,
need and done parks, nightly-cap exemption, the sender's own cap, and
expired, replaced or mismatched grant fences. Each arm must also satisfy
explicit receipt expectations, so equal refusals do not pass as delivery.
`conductor-wake-offers` and `maintainer-wake-offers` check that successive
authority and peer messages produce new offers and keep separate budgets.
The four `unserved-*` scenarios interleave a conductor or signed maintainer
message between peer messages, with parked and unparked Codex recipients.

The signed Console actions were the live selection
`--only maintainer-enrol maintainer-roles maintainer-mail maintainer-refusals`
(no recording, so golden mode refuses them). These scenarios additionally compare `maintainer_passkeys`,
`maintainer_bootstrap` and `maintainer_nonces` after each request. They cover
bootstrap and approved enrolment, quarantine cancellation, self-revocation,
conductor and coordinator changes (including legacy purposes), signed mail
and both unread and acknowledged withdrawals. Refusals check signatures,
MACs, purpose, expiry, nonce replay, caller admission and counter regression.
A stale role preview is retried with the exact same assertion after restoring
the signed holder, proving the refusal rolls back its nonce and sign count.
The request checks require the expected status on each arm, so two identical
refusals cannot pass as a successful action. Refused transactions also get an
exact before/after state check, except for documented side effects (wrong
bootstrap guesses, counter flags and the lazy maintainer address).

The fixture uses deterministic software Ed25519 keys and a fixed secret in
each disposable bank. Challenge MACs and WebAuthn challenge bytes are verified
against their raw payloads, and stored mail proofs are cryptographically
verified before their varying signatures and challenges are normalized;
signed fields and authenticator counters remain compared. Maintainer clocks
must match the captured request windows, including the 24-hour quarantine.
Comparator checks are in `python -m pytest board/test_maintainer.py`.

Additional boundary scenarios, also without a recording:
`maintainer-bootstrap-refusals`, `maintainer-key-refusals`,
`maintainer-recipient-refusals`, `maintainer-mail-refusals`,
`maintainer-assertion-refusals` and `maintainer-zero-counter-replay`.
They exercise exhausted and expired host codes, key and approver state
changes, recipient deletion and role changes after preview, sender and
mailbox capacity, malformed assertions, caller admission on all six actions,
and authenticators without a signature counter. Capacity fixtures copy one
genuine signed message into the disposable table; the queue fixture's old
`created_at=1` and the expired code's `expires_at=1` are explicit inputs
compared exactly. They do not wait for wall-clock expiry or send hundreds of
HTTP requests. Retrying the exact refused queue assertion after freeing the
mailbox proves its nonce and counter were rolled back.

Per step it compares the status, the headers clients read (`content-type`,
`cache-control`, `x-pl-board`) and the body by value. After every write it
dumps the board's tables on both arms (agents, messages, events, leases,
waiters, wakes, the two board meta keys and the three board sequences) and
diffs them row for row. After every scenario it uses the frozen rules in
`rust.harness_support.audit_oracle` to verify both chains, recompute row
hashes, and compare stored and canonical payload bytes. It also checks that
each credential returned by registration hashes to its stored
`credential_hash`. The `mixed`
scenario appends to one chain from both daemons in turn (Python first, then
Rust first) and requires the harness verifier to accept the whole chain.

## Normalizers (`norm.py`, recorded with the goldens)

- Random ids become ordinals by first appearance (responses walked in step
  order, object keys sorted); prefixes and cursors map to their id.
- Wall-clock times become `T<step>+<offset>` inside the arm's own window,
  the offset being one declared per field (0, 60, a TTL, a scenario's ttl).
  A failed window match records a harness error and retains the raw value.
  An explicit listener deadline must match the captured request value,
  capped by the producer's 60-second attachment lease inside that request's window.
  Retention cutoffs must match the UTC day boundary for the scenario's
  configured retention interval and captured clock windows before becoming
  `<utc-day>`. HLC stamps become `H<step>:<logical>`.
- Digests, salts, credentials and the bank id are replaced after a shape
  check; a value of the wrong shape stays visible as a diff.
- Lists both producers sort by a raw random id (`participants`, prune's
  `agent_ids` and `message_ids`, a burst's `receipts`) are checked to be
  sorted raw, then compared as sets; a burst's audit `seq`s are relabelled
  by recipient ordinal, the order inside a burst being free.

`age` steps shift every time column outside the audit log back by N seconds
on both arms identically (the audit log is hashed and stays as written).

## Running it

Linux runs go to the slice's lane box with its own test PostgreSQL on
127.0.0.1:5434 (`PSEUDOLIFE_TEST_PG_HOST_PORT`, `PSEUDOLIFE_TEST_PG_LOGIN_FILE`);
the daemon needs the embedding model (`ORT_DYLIB_PATH`, `PSEUDOLIFE_DAEMON_ONNX_DIR` and the
reranker directory), because a `send` ticks the service clock, which only the
initialized service holds (W2F-SHARED-HLC). The daemon must expose `db: ok` and finish embedding
warmup before the first step (the runner waits for these tiers).


The completion run uses the original supplied oracle recordings, preserved
byte for byte outside version control (archive SHA-256
`6cd2bf2fa9c44986289514379f7269d6f234211033e24eecc1db5a1e695f9c92`). The mail scenario's one-second activity window makes its standalone
replay sensitive to elapsed time between calls; see `W2F-MAIL-PACING` in
`../../divergences.md`. Replay reports those differences and exits nonzero;
they are not normalized away. The retired live comparison and mutant
controls were separate evidence from this timing-limited recording.

They are not admitted as portable checked-in expectations: the capture lacks
the elapsed input schedule needed to reproduce its activity decisions. With
the Python daemon gone, nothing records new board goldens.

`goldens/mail-activity.json` records the exact unparked activity boundary.
The archived rows were reproduced byte-for-byte from the frozen Python
baseline at `32fc652c6`. The archive has no regeneration path. Edit it only
with a stated reason. The board runner tests read each input and decision;
the Rust wake test checks the same archive against the implementation.

`board.boundary` runs the board's `#[ignore]` Cargo tests that need a real
PostgreSQL, by named selection (`SELECTIONS` in `boundary.py`; one flag per
selection, `--select NAME ...`, or `--ci` for every selection CI runs). Each
selection gets its own owned disposable bank and must list at least one
ignored test and pass exactly the tests it listed, since a libtest filter
that matches nothing exits 0. Without `--test-bin` it builds the daemon's
binary unit test executable (default features). The default selection is the
heartbeat regression: a registered, attached agent must heartbeat while full
initialization holds the service mutex after publishing storage. The normal
Cargo suite also covers a PostgreSQL server that accepts TCP but never
completes authentication. With `--shared-clock` (W2F-SHARED-HLC) it also
writes the offline four-dimension embedding fixture and its config,
initializes the full service, and requires board sends to take the service
clock's next tick: above a stamp only that clock holds, strictly between
memory ticks on either side, and below what the reseed a restart runs reads
back from the board's stored high-water mark. `--conductor-authority` tests
through dispatch and SQL when a session's mail carries the conductor's
authority: each condition of the grant check beside a near miss that fails
only it, the role leases a session may not claim, and the daemon's own grant
read back by the check. `--host-identity` is the only
test of the host-route guards through dispatch and SQL: the owner check on a
`host_unattended` receipt, the foreign-principal guard in `host::taken` and
the per-route advisory lock. `--t3-rings` runs the board wake phase 2a
tests through dispatch and SQL: the two-step T3 agreement and its turn
counters, ring claims, the fence and report, the hourly cap and the T3
grants `settle` makes. `--conductor-reminder` runs the per-prompt
conductor reminder through the hook and SQL: who of eight recorded kinds of
agent is told, and that a disabled board, a denied principal and a caller
without a bearer tell no one.
`--lease-recovery`, `--wake-order` and `--signed-actions` replace the
scenarios of `lease_recovery.py`, `conductor_wake.py`, `maintainer.py` and
`maintainer_refusals.py` that no Rust test covered (#2547): who a lease
passes to after a missed turn, which ring a session is handed first and whose
allowance it spends, and the maintainer's actions through the HTTP routes,
signed by a software passkey. Each test names its scenario.
`--mail` takes over what the recorded `mail` scenario checks (#2547): whom a
message reaches, what a refused call says and that it changes no row, paging,
waiting, delivery attempts, acknowledgement, history and the audit log's rows
and chain. Left out are its set-up, its call 42, which records a fault, the
exact history cursors and some fields of successful answers.

The server is the Linux dev boxes' test PostgreSQL on 127.0.0.1:5434, or,
with `--ci-fixture`, the loopback server a GitHub Actions job started for
itself (`rust/cli_harness/lease_ci.py`; its login file under the job's
`RUNNER_TEMP`). The tests read the admitted port from `PL_W2F_BOARD_PORT`
(`rust/daemon/src/board/fixture_dsn.rs`) and still refuse any DSN that is
not a `pl_cf_w2f_` database on 127.0.0.1 at that port.

A new database-backed board test gives its `#[ignore]` reason the words
`board.boundary`, joins a selection, and the selection joins `CI` or
`NOT_IN_CI` with its reason: `board/test_boundary.py`, which the Rust job
runs on every pull request, reads the daemon source and fails until each
such test is covered, whether it is found by its reason or by its file's use
of the board fixture DSN (`fixture_dsn`, `PL_W2F_BOARD_DSN`).

CI runs `test_norm.py`, `test_run.py` and `test_boundary.py` on Linux and
Windows; the existing daemon checks compile the board unconditionally and
build the `mutants` feature. Since #2251 the Linux `cli-store` parity shard
runs `board.boundary --ci --ci-fixture` through `board/test_boundary_ci.py`
(classified native in `rust/ci/harness-test-selections.json`, so the batch's
harness reader admits it; it fails rather than skips in Actions): hosted on every integration batch
and the master pushes that run that shard, and on the self-hosted Linux
runner in nightlies (`parity-selfhosted` reuses the parity steps), on the daemon
storage test executable the Fixtures job builds (`mutants` feature, which
changes nothing these tests run while `PSEUDOLIFE_DAEMON_MUTANT` is unset;
`board.boundary` never passes it on). The live corpus and its controls ran on
the development test service until the Python daemon left; no hosted lane
ever ran them. The original timing-sensitive goldens remain strict failing
evidence, not CI expectations.

The foundation `tokens` scenario now compares the implemented board routes;
its Console timestamp is checked against the captured request window. The
existing H5 coverage plan excludes this whole scenario for retrieval telemetry
and sequence differences, so that lane cannot validate these board cases.
The board harness CI tests cover their comparator behavior independently.

`--json-keys` registers the serde-reserved capability key, updates the agent,
and checks byte-identical capabilities through roster and Console reads. Board
JSON/JSONB decoding uses the protected HTTP JSON parser for every JSON column.
