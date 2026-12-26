# Local test runs

The detail behind `CLAUDE.md` ("Running tests"). Read it before a full
suite, a platform-specific change or a merge of master with conflicts.
Machines and launchers are in [dev-machines.md](dev-machines.md), batches in
[merge-batches.md](merge-batches.md).

## Which tests

- Select the touched test files, the tests reached by reverse imports and
  fixtures, the tests that name a changed path, module, command or config
  key, and the relevant guards and platform tests. `--lf` and `--co` never
  replace that analysis or a passing run.
- Say which dynamic imports, subprocesses or fixtures you could not follow.
  When the gaps cannot be bounded, take the full suite. Never split a broad
  selection to dodge the suite lock.
- Have the bench Postgres up: PostgreSQL tests skip without it, and an
  unexpected skip is not a pass.
- **Test-only changes** (only `tests/test_*.py`, non-code test data and docs)
  skip the local full suite unless they touch a shared fixture, module-level
  state, conftest, suite admission or an imported helper, or their effect on
  other files is uncertain.
- **Docs-only changes** run the doc guards (`tests/test_release_ux.py`,
  `test_llms_txt.py`, `test_atlas_currency.py`, `test_eval_evidence.py`,
  `test_i18n_readme.py`) and every test that names a touched path (`git grep
  -l <basename> tests/ rust/ evals/`). List the paths with `git diff
  --no-renames --name-only origin/master...`. Packaging is never docs-only.

## When a full suite is needed

- Required for schema, DDL and migration changes, shared test infrastructure
  (conftest, fixtures, imported helpers, the suite lock), coverage that
  cannot be bounded, and a code conflict resolved by hand when master is
  merged in. A conflict only in files under `rust/` takes that code's test
  binaries and harness slices instead, on the Windows dev VM too when it is
  Windows-sensitive, because the suite never collects `rust/`.
- Daemon lifecycle changes count as ordinary code on Linux.
- Finish review fixes and targeted runs first, because a run on a moving head
  proves nothing. Review fixes after a passing run need no rerun unless they
  fall in a required class; the PR then names the head that passed and the
  targeted runs since.
- A merge of master without a hand-resolved code conflict needs no full suite
  when the branch's own validation passed: run the overlap's tests, plus the
  doc guards if docs overlap.
- A changed imported tree needs a fresh run, except for review fixes as
  above.

## Running it

- On the maintainer's Windows host a full suite goes to the Linux box with
  `pwsh ops/remote-suite.ps1`, in the background and redirected. It runs in
  WSL only while `~/.pseudolife-mcp/locks/pc-available` says that he made the
  PC available; without that mark set `PSEUDOLIFE_SUITE_WHERE=remote`.
- Both launchers test the committed HEAD, so commit first. The PR cites the
  machine's role and the commit from `~/.pseudolife-mcp/suite-results`.
- One full suite runs per machine at a time, because two exhaust memory and
  kill test daemons. `tests/conftest.py` queues full runs (`tests/`, or at
  least half its files) on `~/.pseudolife-mcp/locks/full-suite.lock`;
  targeted runs never lock, and a WSL or other-user run does not see your
  lock.
- The suite runs on the CPU (`CUDA_VISIBLE_DEVICES=-1`, never `""`, which
  leaves the GPU usable on Windows); `PSEUDOLIFE_TEST_CUDA=1` opts in.
- When the bench Postgres rejects a full run, follow the fix its preflight
  names. Never copy `ops/.env`, which holds the bank owner's password, into a
  worktree other than the locked ops worktree the deploy runs from.

## When a run fails

Rerun the failing step or slice with fail-fast off (`cargo nextest run
--no-fail-fast`, pytest without `-x`, every failed matrix leg) on the platform
that failed, and fix the whole list in one round.

## Platform-specific changes

- `os.name` or `sys.platform` branches, `creationflags`, `msvcrt`,
  `SIGBREAK`, scheduled tasks, launchd, the `.ps1` launchers, Windows daemon
  lifecycle, and code that rests on signals, kill, file locks or detached
  sessions run that platform's affected tests natively.
- Those test files are in the platform's CI lane (`test-lite-windows` or
  `test-windows-nightly`, `test-lite-macos`).
- A Windows change whose effect cannot be bounded takes the Windows dev VM's
  native full suite. macOS has only CI.
