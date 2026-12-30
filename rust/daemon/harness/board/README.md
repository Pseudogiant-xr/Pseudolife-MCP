# Board database tests (`board.boundary`)

Runs the coordination board's tests that need a real PostgreSQL, each selection
on its own disposable bank (`pl_cf_w2f_*`, created through the test login). The
contract is the "coordination board" section of `../../spec.md`.

```
cd rust/daemon/harness
python -m pytest board/test_boundary.py
python -m board.boundary
python -m board.boundary --shared-clock
python -m board.boundary --select host-identity json-keys
python -m board.boundary --ci
```

The scripted scenarios that compared this board with the Python daemon's
(`run.py`, `scenarios.py` and the modules beside them) are gone: the Python
daemon was deleted, one scenario had a recording, and no CI job ran any. They
stand at commit `d473cac44`; #2547 lists those that had no Rust test when they
were compared, and the tests written for them since.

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
`--mail` takes over what the recorded `mail` scenario checked (#2547): whom a
message reaches, refusals, paging, waiting, delivery attempts, acknowledgement,
history and the audit log. The recording compared whole answers and tables,
these tests check only what they name.

The server is the Linux dev boxes' test PostgreSQL on 127.0.0.1:5434, or,
with `--ci-fixture`, the loopback server a GitHub Actions job started for
itself (`rust/cli_harness/lease_ci.py`; its login file under the job's
`RUNNER_TEMP`). The tests read the admitted port from `PL_W2F_BOARD_PORT`
(`rust/daemon/src/board/fixture_dsn.rs`) and still refuse any DSN that is
not a `pl_cf_w2f_` database on 127.0.0.1 at that port.

A new test that takes the board's database (`board/fixture_dsn.rs`) is
`#[ignore]` and joins a selection, and the selection joins `CI`, or `NOT_IN_CI`
with its reason. The Rust job asks the built test programs for their ignored
tests on every pull request that builds Rust, and fails on one that no script
of CI's runs, unless `KNOWN` in `rust/daemon/harness/ignored_tests.py` lists it
with a reason.

CI runs `test_boundary.py` on Linux and Windows; the existing daemon checks
compile the board unconditionally and build the `mutants` feature. Since #2251 the Linux `cli-store` parity shard
runs `board.boundary --ci --ci-fixture` through `board/test_boundary_ci.py`
(classified native in `rust/ci/harness-test-selections.json`, so the batch's
harness reader admits it; it fails rather than skips in Actions): hosted on every integration batch
and the master pushes that run that shard, and on the self-hosted Linux
runner in nightlies (`parity-selfhosted` reuses the parity steps), on the daemon
storage test executable the Fixtures job builds (`mutants` feature, which
changes nothing these tests run while `PSEUDOLIFE_DAEMON_MUTANT` is unset;
`board.boundary` never passes it on).

`--json-keys` registers the serde-reserved capability key, updates the agent,
and checks byte-identical capabilities through roster and Console reads. Board
JSON/JSONB decoding uses the protected HTTP JSON parser for every JSON column.

`goldens/mail-activity.json` records the exact unparked activity boundary.
The archived rows were reproduced byte-for-byte from the frozen Python
baseline at `32fc652c6`. The archive has no regeneration path. Edit it only
with a stated reason. `test_boundary.py` checks each input and decision;
the Rust wake test (`rust/daemon/src/board/wake.rs`) includes the file and
checks the implementation against it.
