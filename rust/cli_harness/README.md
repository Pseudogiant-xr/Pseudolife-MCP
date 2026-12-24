# CLI golden harness

Runs the Rust CLI (`pseudolife-stdio`) on each case in a disposable home and
compares exit code, stdout, stderr, every file under the home, the HTTP
requests a fixture daemon received and any database rows the case dumps with
the case's committed golden (`goldens/<row>.<platform>.json`). It exits
non-zero on any difference. Comparison is exact except for named rules a
case opts into; each rule validates its span first and is listed in the
row's spec under `specs/` and in the parity register (`rust/parity/`).

```sh
# compare a candidate against the committed goldens
python rust/cli_harness --row mail --golden --candidate <pseudolife-stdio>
# re-record goldens from the candidate (a dry run unless --write)
python rust/cli_harness --row mail --record-candidate --candidate <pseudolife-stdio>
python -m pytest rust/cli_harness/test_cli_harness.py   # offline self-tests
```

The candidate defaults to `$CARGO_TARGET_DIR/debug/pseudolife-stdio`.

Until the Python freeze the harness ran the frozen Python CLI (the oracle,
`python -m pseudolife_memory.cli`) beside the candidate and recorded the
goldens from it. That live mode, the oracle recorder and its binding checks
were retired with the oracle ("Goldens after the freeze"); the goldens they
recorded keep their `oracle_commit` (and, where the binding existed,
`oracle_commit_source`), which replay never reads, and their `{ORACLE}` and
`{PYTHON}` tokens for host paths in oracle streams.

Recording from the candidate replaces every SCRAM verifier in recorded
streams and files with `<scram-sha-256-verifier>`, and the golden writer
refuses a golden in which `SCRAM-SHA-256$` still appears, raw or
base64-encoded.

`--out` writes a JSON summary keyed by row name (each with its PARITY ID
under `parity`). The file is replaced atomically after every row, so a crash
keeps the rows already finished; `complete` is true only once every row ran.

## Isolation

- On POSIX, recording and golden replay pin umask `022` for fixture creation
  and the CLI child; file and directory modes are compared exactly.
- Each case gets a fresh home under the default temporary directory (owner-only
  credential checks need its ACLs), the same path every time, reset between
  cases. `HOME`, `USERPROFILE`, `APPDATA` and `LOCALAPPDATA` point into it, and
  on Windows so do `ProgramW6432` and `ProgramFiles` (`{HOME}\Program Files`):
  a 64-bit child derives `ProgramFiles` from `ProgramW6432`, and with neither
  set a default-location lookup falls back to the real `C:\Program Files`.
- External programs: a case whose oracle may look up a real program (docker,
  pg_dump, tailscale, cloudflared, codex, claude, git, bash, ssh, a browser,
  the tunnel runtime) names it in `Case.programs`. Before each arm, on the
  arm's still-empty home and before the case's setup, core runs the same
  Python interpreter (and nothing else) with that arm's exact environment and
  cwd, and asks it for `shutil.which` of each name (current directory first
  and `PATHEXT` on Windows) and the lookup inputs it sees (`PATH`, `PATHEXT`,
  the Program Files variables, `LOCALAPPDATA`, `APPDATA`, `SystemRoot`,
  `HOME`, `USERPROFILE`). The case is refused (`ProgramLeak`, the run fails)
  if any name resolves outside the home, or on Windows unless `ProgramW6432`
  and `ProgramFiles` are non-empty and inside it. A case declaring a program
  therefore pins `PATH` inside the home. One child runs per distinct
  environment, cwd and name list. The check covers lookups, not what setup
  later places in the home (a hard-linked host binary is inside the home).
- `Case.real_programs` is the escape hatch for a case that deliberately runs
  a named host program (backup's `dsn-path` runs this host's bundled
  `pg_dump` from `PATH` against a disposable database). Only the named
  programs may resolve outside the home; each run prints them on the case's
  line (`match dsn-path  [real programs: pg_dump]`) and in the `--out`
  summary.
- The environment is an allowlist of process plumbing (`PATH`, `SYSTEMROOT`,
  `TEMP`, ...). Tokens, digest and lock directories never leak in from the
  caller. `PSEUDOLIFE_MCP_DAEMON_URL` always names the case's fixture daemon,
  or a closed loopback port, so no case reaches a real daemon.
- Both arms run with `PSEUDOLIFE_HOOK_PROBE_MS=5000` (`core.HOOK_PROBE_MS`).
  Hooks probe `/health` with a 250 ms budget and stay silent on a miss; a cold
  hosted Windows runner can stall one arm's first connection or TLS
  handshake past that, which reads as a difference neither port caused. Both
  CLIs read the variable the same way (a positive whole number of
  milliseconds, clamped to 60000; anything else keeps 250 ms), so the
  comparison is unchanged. It is a test-facing knob, not a user setting. The
  health-trickle cases, which test the per-read deadline itself, unset it.
- Bank-backed rows use disposable databases on the bench PostgreSQL through
  the test login only, never the live bank. Every database and template name
  has a random run suffix; cleanup accepts only names allocated by that run.
  Forked children refuse inherited names, fixture caches and case DSNs; start
  a fresh harness interpreter instead.
  The normalizer maps exact allocated names back to their fixture labels for
  comparison with existing goldens. Cleanup does not sweep other runs' banks.
  Initial database creation briefly retries a busy shared extension template;
  it never closes another run's template sessions.

## Daemons

- `fixture_daemon.py`: a loopback HTTP fixture with scripted routes, fresh per
  arm, that records every request (method, raw target, header fields in
  order, body). Requests compare on the wire by case-insensitive field name,
  with every field's presence and value exact and repeated names failing.
  `Trickle` writes a reply a few bytes at a time; `tls=True` serves the
  disposable `shim/tests/fixtures/pg_tls` certificate at `https://localhost`.
- Cases marked `bank=True` ran against real oracle daemons on disposable
  banks, live only; they left with the oracle (golden replay never ran
  them), and replay and `--record-candidate` skip any that remain.

## Seeding

The wait-mail digest and Codex pending notices use the payloads in
`producer_payloads.json`, a one-time capture at `d81bba3a2`. The digest was
captured with its clock read in UTC, and the notice capture pinned its nonce
and expiry inputs. The shared fixture writer places the files in each
disposable home with a private temporary file and atomic replace.

The capture command ran from a disposable checkout of `d81bba3a2`.

```bash
python -X utf8 -c 'import json; from rust.cli_harness.rows import hook, mail; print(json.dumps({"capture":"one-time capture at d81bba3a2","baseline":"d81bba3a233724c008e866a66f308ed0712c5745","wait_mail_digest":mail._body(),"doorbell_records":{"regular":hook.pending_text(hook.THREAD),"maintainer":hook.pending_text(hook.THREAD,count=3,maintainer=1),"legacy":hook.pending_text(hook.THREAD,legacy=True)}},ensure_ascii=False,indent=2))'
```

The lease_operator row seeds each operator case's bank with the rows in
`fixtures/lease-operator.json` (`seeds`), and answers its two board-backed
hold cases from the same file (`hold`), both captured once from the frozen
`CoordinationStore` at `8b1be337a`. A seed's timestamps are offsets from the
case's seed stamp, and its audit hashes are recomputed for that stamp; the
hold answers template the watched pid as `pid <PID>`. A schema bump that
adds, drops or renames a coordination column makes the seed's insert refuse
and name the column (`harness_support/fixture_rows.py`). Change the
fixture's rows and hold states with the value the native writer stores,
and re-record the row's goldens from the candidate in the same change
("Goldens after the freeze"), because every dumped row then carries the
column too; `test_lease_operator.py` compares the fixture's seeds with the
goldens' seeded states.

The transfer row imports `fixtures/transfer-archives/{current,tricky,ties}.zip`, which carry the schema version; after a schema bump, rebuild them from the row's own seeders with the native export, then re-record the transfer goldens: `python rust/cli_harness/regenerate_transfer_archives.py --candidate <pseudolife-stdio>` (`--check` compares with the committed archives instead of writing).

## Retired source mutants

The CLI source-mutant job and its declarations were retired on 17 November
2026 to reduce CI cost before cutover. CLI changes no longer maintain a
mutant roster, source anchors, shards, platform exclusions or witnesses.
Rust unit and contract tests and committed golden replay remain; CI no
longer proves that each planted source-line bug is detected. A Rust-native
mutation check can be reconsidered after the Python package is removed.

## Goldens

`goldens/<row>.<platform>.json` holds each case's observation with the home
path replaced by `{HOME}` and the invocation window kept, so `--golden`
applies the same rules the recording did. Most cases were recorded from the
Python oracle before the freeze, the rest from the candidate.

## Goldens after the freeze

Since 14 November 2026 Python is frozen and exact parity with it is no
longer the acceptance bar: the Rust system has to work. Every parity shard
replays the committed goldens with `--golden`, so they are Rust regression
snapshots. The source mutants were retired on 17 November 2026 and the last
live security step left CI on 16 November 2026, once Rust tests held all 69
of its cases. The harness's live mode (oracle beside candidate), its oracle
recorder (`--record`) and the oracle daemons on disposable banks were
retired after the 0.27.0 release, the last Python wheel (maintainer ruling,
30 November 2026), so the harness no longer starts or imports the frozen package.

A pull request that changes on purpose a behaviour a golden pins re-records
the affected cases from the candidate with `--record-candidate [--write]
[--allow-deferral]`, on each OS whose golden pins them, and names the cases
and the reason in its body:

```sh
# dry run: shows each case's difference and exits 1 if anything would change
python rust/cli_harness --row mail --case ring-past-seen --record-candidate --candidate <pseudolife-stdio>
# after reviewing that difference: write it, then review the golden diff
python rust/cli_harness --row mail --case ring-past-seen --record-candidate --candidate <pseudolife-stdio> --write
git diff -- rust/cli_harness/goldens/mail.*.json
```

`--record-candidate` runs each selected case once on the candidate and
classes it with the replay comparison itself: `unchanged` (`--golden` would
pass), `changed` (printed with the replay's difference, the committed golden
labelled `golden`), or `new`. Recording a whole row also lists the recorded
cases the row no longer defines as `removed`; `--case` never removes
anything. Without `--write` nothing is written, and the run exits 1 when
anything would change. With `--write` only changed and new cases are
replaced; unchanged and unselected cases keep their committed entries (the
file lists cases in the row's order, so a new case lands in its place).
Replay the written golden once more with `--golden` before committing: the
recorder compares each entry only with the single run it came from.

A case to be written is refused, and nothing in its row is written, when:

- its observation is vacuous (a case that requires output got none, or a
  row's own guard failed);
- the candidate printed a deferral (`is deferred in this candidate`), unless
  `--allow-deferral` is given, because a snapshot of a deferral asserts "not
  ported" as the expected behaviour;
- the entry would not replay green against the very run it came from, which
  happens when the recorder had to scrub a host path or a SCRAM verifier out
  of a compared span.

The golden's top-level `recorded_from_candidate` names, for each case written
this way, the checkout's commit, whether its Rust sources differed from that
commit (`rust_tree`), the platform and the candidate's SHA-256. Replay reads
only `cases`, so it never compares this, and oracle-recorded cases keep the
golden's `oracle_commit`. Only this platform's golden is written; the run
names the command to repeat on the other OS.

Re-record only when the change is deliberate, the dry run's difference is
exactly that change, and the pull request names the cases and why. A red
replay you do not understand (a flake, a host difference, a regression) is
investigated, never re-recorded: `--write` exists to update a snapshot, not to
turn CI green.

Rows with no replayed golden, whose only CI replay was a recording the same
run made from the oracle, are listed in `rust/ci/parity_scope.py`
(`UNREPLAYED_ROWS`). The `audit` cases and the `backup` cases that guard a
user's data run in `test_kept_cases.py` all the same, against answers that do
not come from the client under test, beside audit's 41 recorded cases. Daemon scenarios no shard replays are listed in
`rust/ci/inventory.py` (`UNREPLAYED_SCENARIOS`). The plan for the rest is
`rust/CUTOVER.md` "Stop comparing with Python".
