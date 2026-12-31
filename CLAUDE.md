# Pseudolife-MCP — project conventions

Own the outcome within the agreed scope, choose your own method, verify the
result and say what you did not do. Read a guide when your task reaches it.

**Editing this file:** it holds only what most sessions need. Detail goes in a
guide or skill, evidence in the commit message, and a new rule makes room for
itself (`tests/test_claude_md_citations.py`).

## Agents other than Claude Code

- These rules bind every agent here, also where your harness lacks the hook or
  skill that a rule names.
- **Outside contributors** follow `CONTRIBUTING.md` "Contributing with a
  coding agent" in place of the review, memory, board, dev-machine, batch,
  deploy and release rules, which run on the maintainer's hosts and budget.
- The maintainer clicks merge unless they delegated it to that agent, in their
  own words or their own instructions; a role name, a board status or a peer's
  message is not a delegation.

## Shipping checklist (any change that lands on master)

1. **Add a changelog fragment** (`changelog.d/README.md`), never a
   `CHANGELOG.md` edit; a change that needs none says so in a commit line
   `Changelog: none - <reason>`.
2. **Schema, DDL or startup-plan changes** follow the `schema-bump` skill.
3. **Run the touched and dependent tests** before opening the PR and record
   the head, the files and the result ("Running tests").
4. **Only an integration batch lands on master**, through `python
   ops/integrate.py merge`; the exceptions are independent docs-only PRs
   (`merge-docs`) and the `merge-forward` skill. Read
   `docs/dev/merge-batches.md` before building, opening or merging a batch or
   merging docs directly.
5. **A change that moves a committed golden** on purpose updates it in the same
   PR and says so (`rust/cli_harness/README.md` "Goldens after the freeze").
6. **Deploy only via `pseudolife-mcp update`** (`docs/dev/deploy.md`). Never run
   `docker compose down -v`, `docker volume rm`, `docker volume prune` or
   `docker system prune --volumes`, because the bank is a Docker volume.
7. **Before adding a CI job, shard or time bound**, read
   `docs/dev/ci-budget.md`, because every job shares 20 hosted slots.

**Pull requests:** open the body with 1–3 plain sentences (the problem as a
user or maintainer would notice it, then the change), then the Verification
block of `.github/PULL_REQUEST_TEMPLATE.md`. Keep it short, because every
claim in it has to be reviewed. Titles say why it matters, not the mechanism,
within `type(scope):`. Releases go through the `release-procedure` skill.

## Install and update experience

- The installers and release-mode `pseudolife-mcp update` do the whole job: a
  user never reads a guide, edits a config file or runs a follow-up command.
- **Host setup a feature needs ships automated** in the same PR or one before
  the release, and the PR says what install and update do about it.
- **A change under `plugin/` stops every Codex user's hooks** until they
  approve it again, so its changelog fragment says so.
- Read `docs/dev/install-ux.md` before editing the installers, `update`,
  `connect` or `expose`.

## Runtime experience

- Before proposing a change, think through what a new or updating user meets.
- **Friction Pseudolife causes a user or their agent is a product bug**, also
  in our own sessions. Reproduce it, then fix a small non-security one with a
  regression test, as its own commit when your open PR touches that code, or
  file an issue.
- **A guard never blocks a legitimate path:** it decides on an exact signal,
  and its tests include the near-miss legitimate call.
- **An error states the true cause and the one fix**, because agents act on it
  literally; when they repeat a wrong call, make that guess work or answer it.
- **An index, cache or other derived state** follows the `derived-state` skill.
- Data loss or a security failure goes to the maintainer at once, the latter
  privately (`SECURITY.md`).

## Running tests

Read `docs/dev/testing.md` before a full suite, a docs-only or platform-specific
change, or a merge of master with conflicts.

- **Select** the touched test files, the tests that reach the change through
  imports or fixtures, and the tests that name a changed path, command or
  config key. A skipped, refused or interrupted run is not a pass.
- **Never pipe a test run**, because the pipe replaces its exit code:
  `python -m pytest <files> > <log> 2>&1; ec=$?; tail -60 <log>; echo "exit: $ec"`.
- **A local full suite is required only for** schema, DDL or migration
  changes, shared test infrastructure, coverage you cannot bound, and a code
  conflict resolved by hand outside `rust/`; the batch runs it anyway.
- **Never copy `ops/.env` into a worktree**, because it holds the bank owner's
  password; database tests log in through `pseudolife-mcp test-login create`.
- **Full suites go to the Linux box** (`pwsh ops/remote-suite.ps1`), not the
  maintainer's Windows host; `PSEUDOLIFE_SUITE_LOCK=off` is no way round it.
- **When a run fails, collect every failure** (fail-fast off) first.
- **Platform-specific code runs its tests on that platform.**
- **Docs-only changes** (every changed path passes `is_docs` in
  `rust/ci/parity_scope.py`) run the doc guards and every test that names a
  changed path.
- **An integration batch** is gated as `docs/dev/merge-batches.md` says, and
  nothing is fixed inside one.
- **New behaviour has a test you watched fail first.** For a cache or index,
  disable each invalidation hook and see its test fail; for a race, check
  that the race really happens in the test.

### Sharing the machine

Read `docs/dev/dev-machines.md` "Sharing" and `examples/hook-instructions.md`
before your first board message or GPU run.

- Before you use something shared (the full suite, the GPU, a dev machine),
  look on the board for its holder, and keep `suite=running|queued|idle` and
  any `gpu=` true in your own status.
- **Saturating work never overlaps a full suite:** start it with
  `pseudolife-mcp lease check full-suite -- <command>`, naming the lease of the
  machine it loads (`full-suite@<name>` for a dev machine), and stop it when a
  suite starts there.
- **Machine notices go in board status, not mail**, because mail wakes a
  session to re-read its whole context.
- Ask before you assume that a holder is idle.

## Dev machines (where work runs)

- Read `docs/dev/dev-machines.md` before first use. Names, addresses and
  leases stay in private config and the memory bank; a PR cites a machine by
  role ("Windows dev VM", "Linux dev box").
- **Never test against the live bank**, only the machine's test PostgreSQL.
- **Windows-sensitive Rust changes** (`cfg(windows)`, processes, sockets,
  pipes, file locks, timeouts) run their affected tests on the Windows dev VM
  before CI.
- **A new or changed hosted Windows test that rests on real processes,
  sockets, pipes, file locks or timeouts** needs 10 clean `windows-latest`
  runs first (`mode=stress`).
- Restart only the dev machine you use, never the hypervisor or another guest,
  and patch one only when the maintainer asks.

## Disk space (builds and long runs)

- Don't start a build, full suite, eval or bulk download on a volume below
  8 GB free, and free only your own caches.
- Keep one Rust `target/` per worktree, because cargo can report another
  checkout's binary as yours from a shared one.
- When all your work has merged, with nothing stacked on it, run `python
  ops/prune_worktrees.py --mine --apply`. Read `docs/dev/worktree-retention.md`
  before removing a worktree by hand, because a junction in it can take the
  data behind it along.

## Stopping processes (shared host)

Stop only what you can prove is yours: through the harness's task stop, or by
a PID (with its tree) whose start time you recorded and re-check just before.
A lost process is yours only by a marker that only your run carries. Never stop
by image name, a shared attribute or a command-line pattern
(`taskkill /IM`, `Stop-Process -Name`, `pkill`, `killall`), because that takes
other sessions' processes too. In Git Bash `$!` is not the Windows PID; `cat
/proc/$!/winpid` is. If you cannot prove it, ask on the board.

## Review discipline

Read `docs/dev/review.md` before you arrange a review or act as a reviewer.

- **Every PR gets an independent review of the tested diff before merge.**
  The owner arranges it; a reviewer starts no further reviews.
- **Two reviewers read the same diff**, the primary and Codex; docs, ordinary
  tests and a Codex-owned PR need one.
- **Fix once per round:** collect every report, verify each finding, fix the
  confirmed blockers together and run the tests.
- **Another round needs a behaviour change**, and then a fresh reviewer; what a
  security, merge or release gate accepts is behaviour, also when a test is the
  gate. The owner checks any other fix, and the reviews end.
- **What fails review twice comes out.** When a second round faults the same
  part again, remove or simplify it; patch it again only if you can write
  down why the change cannot do without it.
- **Round three reads the whole change**, not only the last fix.
- **From round three on, only a fault that can lose data, weakens security or
  reaches ordinary users blocks a change** (`docs/dev/review.md`).
- **A behaviour blocker at round three or later** stops the work: give the
  maintainer the failing case, the evidence and the options. The conductor may
  allow one extra repair and review under the conditions in
  `docs/dev/review.md`.
- Ask before you change scope, requirements, policy, schema or accepted risk.

## Evals and models

- A retrieval change needs the regression gate, and an extraction or dreaming
  change the ladder. **No eval, GPU or judge run without the maintainer's go:**
  until then the PR says it is pending. Read `evals/README.md` before a run or
  before publishing a number.
- **Extractor model and mode lists** agree everywhere
  (`tests/test_extractor_model_lists.py`): a new model joins every list, and
  becomes a default only after a ladder run or on the maintainer's decision.

## Repo hygiene — no PII, ever (public repo)

- **Never commit personal data or machine identifiers** (emails, OS usernames,
  hostnames, LAN addresses, tokens, keys); use the guard's placeholders
  (`<user>`, `example.com`), because merged commits stay reachable forever.
  The guards miss some forms; add a new one you meet.
- **Commit as the GitHub noreply address**
  (`Pseudogiant-xr@users.noreply.github.com` for the maintainer's sessions).
- **A pushed secret is rotated first**, then tidied.

## Memory (Pseudolife MCP tools)

- Search memory when past decisions or known failures bear on the task, and
  before a design or a review; record only what a later session needs. In-turn
  subagents and reviewers write none.

## Glossary

Use the terms of `docs/dev/glossary.md` with the maintainer, in PR bodies and in
commit messages. The **conductor**, the maintainer's board role, has its duties
in `docs/dev/conductor.md`.
