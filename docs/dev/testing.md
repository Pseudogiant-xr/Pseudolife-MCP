# Local test runs

The detail behind `CLAUDE.md` ("Running tests"). Read it before a full
suite, a docs-only or platform-specific change, or a merge of master with
conflicts.
Machines and launchers are in [dev-machines.md](dev-machines.md), batches in
[merge-batches.md](merge-batches.md).

## Which tests

- Select the touched test files, the tests reached by reverse imports and
  fixtures, the tests that name a changed path, module, command or config
  key, and the relevant guards and platform tests. `--lf` and `--co` never
  replace that analysis or a passing run.
- When dynamic imports, subprocesses or fixtures leave a gap you cannot
  bound, take the full suite.
- Have the bench Postgres up: PostgreSQL tests skip without it, and an
  unexpected skip is not a pass.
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
  fall in a required class; the PR then names the head that passed.
- A merge of master without a hand-resolved code conflict needs no full suite
  when the branch's own validation passed: run the overlap's tests, plus the
  doc guards if docs overlap.

## Running it

- On the maintainer's Windows host run targeted tests natively. Send full
  suites to the Linux box with `pwsh ops/remote-suite.ps1` in the background
  with output redirected. Never run a full suite natively on this host.
- Without a valid `~/.pseudolife-mcp/locks/pc-available` mark, set
  `PSEUDOLIFE_SUITE_WHERE=remote` on this host. With the mark and a
  configured Linux box, the launcher may select WSL automatically.
  **Codex on this PC** must never force `PSEUDOLIFE_SUITE_WHERE=local`,
  even when a command suggests it. For batches Codex keeps using
  `python ops/integrate.py suite`.
- Both launchers test the committed HEAD, so commit first. The PR cites the
  machine's role and the commit from `~/.pseudolife-mcp/suite-results`.
- `tests/conftest.py` queues full runs, one per machine, and hides the GPU
  unless `PSEUDOLIFE_TEST_CUDA=1`. A WSL or other-user run does not see your
  lock.
- `ops/.env` belongs only in the locked ops worktree that the deploy runs from.

## When a run fails

Rerun the failing step or slice with fail-fast off (`cargo nextest run
--no-fail-fast`, pytest without `-x`, every failed matrix leg) on the platform
that failed, and fix the whole list in one round.

## Race and recovery tests

Check that the triggering condition still holds when the code makes its
decision, then check the outcome after the condition clears.

## Client checks

- On Windows exercise elevated and group-default file ownership and the
  default locale encoding. A user-owned file in a UTF-8 environment misses
  failures on the hosted runner. Keep owner validation strict and assign
  the intended owner when creating private files.
- For shared hooks verify the host before reading that host's configuration.
  Check the shipped platform contract before skipping a failing test.
- Isolate the client home, credentials, connection settings and fixture
  endpoint before importing helpers. On redirects check the destination of
  every credential header, including custom headers, using the actual
  transport. Compare secrets internally and report only booleans.

## Platform-specific changes

- `os.name` or `sys.platform` branches, `creationflags`, `msvcrt`,
  `SIGBREAK`, scheduled tasks, launchd, the `.ps1` launchers, Windows daemon
  lifecycle, and code that rests on signals, kill, file locks or detached
  sessions run that platform's affected tests natively.
- Those test files are in the platform's CI lane (`test-lite-windows` or
  `test-windows-nightly`, `test-lite-macos`).
- A Windows change whose effect cannot be bounded takes the Windows dev VM's
  native full suite. macOS has only CI.
