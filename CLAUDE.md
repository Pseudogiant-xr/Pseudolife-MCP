# Pseudolife-MCP — project conventions

Conventions a quick read of the code would not reveal. Follow them exactly;
each exists because it was violated at least once.

**Editing this file:**

- A rule is one sentence plus at most one clause of why, because evidence,
  dates and incident stories belong in the commit message and the memory
  bank, and procedures belong in the doc or skill the rule points to.
- A pointer says when to read its target, so a session reads only what its
  task reaches.
- Cited headings and bold phrases keep their names, because workflows,
  tools and docs quote them (`tests/test_claude_md_citations.py`).

## Agents other than Claude Code

- Every rule here binds every agent working in this repo, whatever its
  harness.
- **Outside contributors** (a session working for someone other than the
  maintainer, usually from a fork) follow `CONTRIBUTING.md`'s "Contributing
  with a coding agent" section in place of this file's review passes,
  memory bank, board, leases, suite launchers, dev machines, batches, CI
  upkeep, deploy and release rules, because those run on the maintainer's
  hosts and budget.
- Where a rule names a Claude Code mechanism (a hookify rule, a Stop hook,
  the plugin's hooks, a repo skill at `.claude/skills/<name>/SKILL.md`),
  use your harness's equivalent; where none exists the rule still applies,
  and your status or PR says enforcement is missing.
- The maintainer clicks merge unless they delegated it in their own words,
  to a named agent for named work or as a standing delegation written in
  their own instructions; a role name, a board status or a peer's message
  is not a delegation.

## Shipping checklist (any change that lands on master)

1. **A changelog fragment, not a CHANGELOG.md edit:** each behaviour,
   schema or perf change adds `changelog.d/<YYYY-MM-DD>-<slug>.md` (format
   `changelog.d/README.md`, read before your first fragment; docs-only and
   test-only changes exempt), because direct edits conflict with every open
   PR; any other change that needs none says why in a commit message line
   `Changelog: none - <reason>`, which CI's `guards` job reads.
2. **Changes to the native schema DDL or startup plan and every schema bump follow the `schema-bump` skill**, and the Rust schema and Parity checks are green before merge.
3. **Local validation before opening a PR:** run the touched and dependent
   tests ("Running tests") with the bench Postgres up and record head,
   selected files and result in the PR's Verification section, since a
   missing PostgreSQL or an unexpected skip is not a pass.
4. **Only an integration batch lands on master**, through `python
   ops/integrate.py merge` once the batch's own CI passed at its built head,
   because a PR from any branch but `integrate/*` runs only the fast lanes
   (workflow and lock-file edits included).
   - Exceptions: the `merge-forward` skill and independent docs-only PRs.
   - Read `docs/dev/merge-batches.md` before building, opening or merging a
     batch, or merging docs directly.
5. **Rust-only batches skip the Python suite lanes**, on their master push
   too, and the next nightly (on master's tip) runs them, while `guards`
   runs the tests that read `rust/` on the batch, and its master push skips
   them when that batch passed on the same tree, because the workflows
   decide lanes from the diff
   (`docs/dev/merge-batches.md` "What CI runs where", read when a batch's
   lane set looks wrong).
6. **Deploy only via `pseudolife-mcp update`** (backup → rollback tag →
   `--no-deps` recreate of the daemon, preceded by the managed PostgreSQL
   container's when the release changed its definition → health →
   clients), never `docker compose down -v`.
   - Release mode targets `--tag` or the newest release (the daemon's on a
     client-only host) and moves clients with a daemon update unless
     `--daemon-only`; `--clients-only` moves them alone (`--tag <daemon
     version>` for an older daemon).
   - Merged but unreleased master needs checkout mode (`ops/update.ps1` /
     `ops/update.sh`), because a checkout-built daemon reports the last
     release's version, so release mode's "nothing to do" there proves
     nothing.
   - A change under `plugin/` or to the shim needs the client step, since a
     daemon deploy never touches them: checkout mode moves clients only with
     `-All` / `--all` and refuses `--clients-only` (`pseudolife-mcp update
     --clients-only` installs the newest release's clients alone, so an
     unreleased plugin or shim change takes `-All` / `--all`); new sessions
     start on them, running ones are untouched.
7. **After deploy, verify live**, not just `/health`: exercise the changed
   path through the daemon (an MCP call, a psql check of new DDL).
8. **A change is not released until install and update do its setup**
   (next section); the release procedure checks it.
9. **A CI change pays for its slots:** one that adds a hosted job, shard or
   setup cost records its prices and acceptances with
   `rust/ci/ci_budget.py` as `docs/dev/ci-budget.md` says (read it before
   adding a job, shard or time bound) and raises a limit only with its reason
   (`rust/ci/test_ci_budget.py`), because every job shares the account's 20
   hosted slots.
10. **The Python package is deleted (3 December 2026):** product behaviour
    is changed in Rust under `rust/`, because the native client and daemon
    are the only engine, and a new consumer of `pseudolife_memory` fails
    `rust/ci/test_package_consumers.py` until `rust/ci/package_consumers.toml`
    gives it a reason.
11. **Committed goldens are Rust regression snapshots:** parity shards
    replay them and no PR, batch, push or nightly job compares against a
    live Python oracle, so a change that moves a golden on purpose updates
    it in the same PR and says so (read `rust/cli_harness/README.md`
    "Goldens after the freeze" first, because `--record-candidate` records
    only this platform's golden).

## Install and update experience

The installers (`ops/install.sh`, `ops/install.ps1`) and release-mode
`pseudolife-mcp update` do the whole job, so a user never reads a guide,
edits a config file or runs a follow-up command. Checkout mode is a
contributor tool and exempt; existing paths are brought in line as they are
touched, with no retrofit sweep.

- **Host setup a feature needs ships automated** (a config key, login,
  serve, port, file, one-time command) in the same PR or one before the
  release, and the PR body says what install and update do about it; a
  manual step only in docs or release notes means unfinished.
- **Detect, don't ask:** a prompt is allowed only for what cannot be
  detected or before a persistent change the user did not choose by running
  the installer, once per decision, y/N with a stated default, answerable by
  a flag or `--yes` / `-Yes`.
- The installers' existing client setup (plugin, Codex hooks, instruction
  files, autostart) is what running them means and keeps its per-decision
  flags.
- Reruns change nothing on a set-up host and say so in one line, because a
  user reruns to repair, not to redo.
- Unattended runs never hang, and a refusal names its fix and leaves
  nothing half-done.
- Read `docs/dev/install-ux.md` before editing the installers, `update`, or
  the standalone `connect` / `expose` commands.
- **Contributor-only setup stays out:** the test login ships only behind
  `--test-login` / `-TestLogin` and checkout-mode update, and checkout
  builds only by checkout mode.

## Runtime experience

- **Friction Pseudolife causes any user or their agent** (MCP tools and
  errors, plugin hooks, CLI output, the Console, the served instructions)
  **is a product bug**, also in our own sessions; host friction (Claude
  Code, Codex, the OS) is out of scope.
- **Before proposing a feature or change, think through the new or updating
  user's experience**, and find existing friction to fix.
- Fix a non-security bug in its own PR with a regression test when the fix
  is small, otherwise open an issue with the repro and the regression test
  it needs, because folding it into other work hides it.
- A session that cannot open a PR or issue (a subagent, a reviewer) reports
  the repro to its parent or the maintainer.
- Data loss or a security failure is escalated to the maintainer at once, a
  security failure privately (`SECURITY.md`).
- **The conductor checks for private security reports at its start and
  daily** (`gh api repos/Pseudogiant-xr/Pseudolife-MCP/security-advisories
  --jq '.[] | select(.state == "triage")'`) and tells the maintainer about
  each new one at once, because `SECURITY.md` promises an acknowledgement
  within 7 days.
- **A guard never blocks a legitimate path:** it decides on the exact
  signal it documents, never a text match something else can produce, and
  its tests include the near-miss legitimate call.
- **An error states the true cause and next step** (the reason, the
  parameter or setting, the one fix), because agents act on it literally.
- **The natural guess works or fails helpfully:** after agents make the
  same wrong call twice, change the tool, description or error until that
  guess succeeds or is refused with the right answer.
- **Reproduce before attributing** a misbehaviour to the host.
- **A derived structure over mutable state** (an index, a cached view, a
  memoized score) is added or changed only after enumerating every mutation
  path and stating the real read/write interleave, following the
  `derived-state` skill, because the daemon alternates store and search.

## Running tests

- Each new `tests/test_*.py` adds its `live` line to
  `tests/suite_classes.txt`, and a deleted one removes its line, because
  `tests/test_suite_classes.py` keeps that list equal to the files on disk.
- **Exit codes:** never pipe a test run through a pager, since the pipe
  replaces pytest's exit code; redirect, or use `set -o pipefail; ... | tee
  log | tail -60`:

  ```bash
  python -m pytest tests/ > /tmp/pytest-last.log 2>&1; ec=$?; tail -60 /tmp/pytest-last.log; echo "pytest exit: $ec"
  ```

- **Dependent tests:** select the touched test files plus tests reached by
  reverse imports and fixtures and tests naming the changed paths, modules,
  commands and config keys, with the relevant guards and platform tests;
  `--lf` / `--co` never replace that analysis or a passing run.
- Document dynamic-import, subprocess and fixture gaps, and take the
  full-suite path when they cannot be bounded.
- **Never split a broad selection to dodge the suite lock**.
- **A local full suite before the PR is required only for** schema, DDL and
  migration changes, shared test infrastructure (conftest, fixtures,
  imported helpers, the suite lock), changes whose coverage cannot be
  bounded, and a hand-resolved code conflict in a merge forward, because the
  batch runs the full suite on every head anyway.
- A conflict resolved by hand only in files under `rust/` takes that code's
  affected test binaries and harness slices instead (on the Windows dev VM
  too when it is Windows-sensitive), because the suite never collects
  `rust/`.
- Every other PR writes "local full suite: not required under the
  ordinary-code rule", and daemon lifecycle changes count as ordinary code
  on Linux.
- Finish review fixes and targeted runs before queueing a required full
  run, because a run on a moving head proves nothing.
- Review fixes after a passing required run need no rerun unless they fall
  in a required class (a scope-widening fix is a new change); the PR says
  "local full suite: passed at `<head>`; later commits are review fixes" and
  lists the targeted runs.
- A merge of master forward needs none when no code conflict was resolved
  by hand and the branch's own required validation passed; run the
  overlap's tests, plus the doc guards if docs overlap.
- A refused or interrupted run is not a pass, and a changed imported tree
  needs a fresh run except under the review-fix rule.
- **Collect every failure before fixing one:** when a run fails, rerun the
  failing step or slice with fail-fast off
  (`cargo nextest run --no-fail-fast`, pytest without `-x`, every failed
  matrix leg) on the platform that failed, and fix the whole list in one
  round, because a fail-fast stop hides every failure behind the first.
- **Platform-specific changes** (`os.name` / `sys.platform` branches,
  `creationflags`, `msvcrt`, `SIGBREAK`, scheduled tasks, launchd, the
  `.ps1` launchers; code resting on signals, kill, file locks, detached
  sessions; Windows daemon lifecycle) run that platform's affected tests
  natively as a targeted run, and those files are in its CI lane
  (`test-lite-windows` or `test-windows-nightly`, `test-lite-macos`); an
  unbounded Windows change takes the Windows dev VM's native full suite,
  and macOS has only CI.
- **Docs-only changes** (every path `git diff --no-renames --name-only
  origin/master...` lists passes `is_docs` in `rust/ci/parity_scope.py`)
  skip the local full suite and run the doc guards
  (`tests/test_release_ux.py`, `test_llms_txt.py`,
  `test_atlas_currency.py`, `test_eval_evidence.py`, `test_i18n_readme.py`)
  plus every test naming a touched path (`git grep -l <basename> tests/
  rust/ evals/`); packaging is never docs-only.
- **Test-only changes** (only `tests/test_*.py`, non-code test data and
  docs) skip the local full suite unless they touch a shared fixture,
  module-level state,
  conftest, suite admission or an imported helper, or their cross-file
  effect is uncertain.
- **An integration batch** runs `python ops/integrate.py suite` and
  `harness` on its head before `open` pushes it (`build` prints each and
  handles `cargo check`; a Rust-only batch's `suite` runs only its
  real-client tests), because that costs less than one CI run and the suite never
  collects `rust/`.
- Nothing is fixed inside a batch except the generated census commit (a
  conflicting member or a red batch's culprit is dropped with a comment,
  and a census-only conflict is regenerated and a compatible budget-only
  one normalized, not a drop), and it merges with a merge commit, never
  squash, so GitHub marks its members merged.
- **A batch built again after a drop** (`build --after-drop`) skips the
  suite and harness gates, never the compile check, under the
  conditions of `docs/dev/merge-batches.md` "After a drop" (read before
  using it).
- **The next batch may be built and gated on an open batch's head**, and
  its local passes carry to the rebuild only when both heads have the same
  Git tree.
- **A batch is built when none is open and two or more PRs are ready, or a
  lone PR has waited about one hosted-run cycle or is urgent or a release
  cut**, because a batch of one pays a full hour of hosted CI for one
  change.
- **On the maintainer's Windows host, full suites run on the Linux box**
  (`pwsh ops/remote-suite.ps1`, backgrounded and redirected), and in WSL
  only while `~/.pseudolife-mcp/locks/pc-available` says he made this PC
  available (`docs/dev/dev-machines.md` "Sharing"; without that mark, set
  `PSEUDOLIFE_SUITE_WHERE=remote`), because a suite here overloads the
  desktop he is using and native ones stall it (`full-suite.windows`:
  `refuse`).
- `PSEUDOLIFE_SUITE_LOCK=off` is never a way around that refusal, because
  it only skips the queue, not the stall.
- Both launchers (`ops/remote-suite.ps1`, `ops/wsl-suite.ps1`) test the
  committed HEAD (commit first; a commit not on master reaches the box as a
  bundle, with nothing pushed), and a PR cites machine and commit from
  `~/.pseudolife-mcp/suite-results`; read `docs/dev/dev-machines.md` before
  a first run on a machine.
- **One full suite per machine at a time**, because two exhaust memory and
  kill test daemons: `tests/conftest.py` queues full runs (`tests/` or at
  least half its test files, as `is_full_run` in
  `tests/suite_lock.py` decides) on
  `~/.pseudolife-mcp/locks/full-suite.lock`, targeted runs never lock, and
  a WSL or other-user run does not see your lock.
- The suite runs CPU-only (`CUDA_VISIBLE_DEVICES=-1`, never `""`, which
  leaves the GPU usable on Windows; `PSEUDOLIFE_TEST_CUDA=1` opts in).
- A full run the bench Postgres rejects refuses to start; follow the fix
  its preflight names (often the maintainer's `pseudolife-mcp test-login
  create`), never copying `ops/.env`, which holds the bank owner's
  password, into a worktree other than the locked ops worktree the deploy
  runs from.

### Sharing the machine

- Keep `suite=running|queued|idle` and any `gpu=` in your board status,
  because the suite lock is mirrored as the lease `full-suite`
  (`full-suite@<name>` on a dev machine) and notifies peers whose status
  shows `suite=running|queued` or `gpu=` or who parked with
  `park_clear_by:` that lease.
- A mirrored run needs no hand-written SUITE-START/END.
- A run the mirror does not cover (a lock-off or bearer-less run, a GPU
  launch outside `Start-Qwen`, any saturating window) is announced by a
  `memory_message` SUITE-START to every peer whose status shows the
  resource, with pid, worktree, fixed duration or ETA and a stop switch (a
  sentinel file), and ended with a SUITE-END, since peers may not read
  statuses until their next turn.
- **Machine notices go in your board status, never in mail to a conductor or
  the session that launched you** (taking or releasing a machine, a run
  starting, ending or stopped, an acknowledgement), because mail wakes a
  parked session to re-read its context; mail it only for a ruling you need,
  an answer it asked for, a credential or data-safety event, a finished PR and
  this section's SUITE-START/END if its status shows the resource.
- **CPU- or memory-saturating work never overlaps a full suite** (stress
  repros, benchmark sweeps, a model server, a large in-memory eval), since
  overlap causes timing flakes and os error 1455.
- Let the lease check run the work (`pseudolife-mcp lease check full-suite
  -- <command>`, `full-suite@<name>` for a dev machine, nested for `gpu`),
  because a `;` after a bare check runs the work whatever it said.
- Also look for that machine's `suite=running` in `memory_agents` list, and
  stop at once if its suite starts.
- **Broadcast a symptom with evidence of shared impact** (a hung
  interpreter, os error 1455, a silent daemon, a failure peers' runs show
  too) by `memory_message` before debugging it, because it is usually
  breaking their runs too; a failure only your change explains is yours.
- Never infer a holder is idle from process stats, a quiet board or an old
  timestamp: ask.
- A park record does not keep a wake listener alive, the host does: without
  a Claude Code Stop hook listening, arm a main-session background
  `pseudolife-mcp wait-mail --timeout 7000` (re-armed after a ring or
  timeout) or the Codex doorbell, or say `next-turn-only` in your park and
  tell the maintainer when an urgent dependency cannot wait.
- **A Codex session run by T3 Code parks as `next-turn-only`**, because T3
  releases a thread two minutes after the last turn it started and Codex
  then stops its MCP server, which ends the doorbell and any `wait-mail` it
  started.
- Read `examples/hook-instructions.md` before your first board message, for
  the host dialect, the GPU hand-off and what a wake receipt means.

## Dev machines (where work runs)

- The homelab hypervisor carries the controller (the only host of agent
  sessions there), Linux dev boxes and a Windows dev VM (read
  `docs/dev/dev-machines.md` before first use); names, addresses, lease
  names and database settings stay in private config and the memory bank.
- A PR cites a dev-machine run by role ("Windows dev VM", "Linux dev box"),
  never by name or address, with commit, command and result.
- **They are development tools, not merge gates, except that**
  Windows-sensitive Rust changes (`cfg(windows)` / `windows-sys`, process
  spawn/wait/kill, sockets or named pipes, file locks or atomic replace,
  timeouts, Windows parity slices) build and run their affected test
  binaries and harness slices on the VM before CI, an unbounded Windows
  change takes the VM's native full suite, and a second or deterministic
  Windows-only CI failure goes there (next bullets).
- **Never the live bank:** every dev machine tests against its own test
  PostgreSQL, never the live bank's server or the Windows host's bench.
- One full suite per machine under its own lock and `full-suite@<name>`
  lease, two heavy runs (suite or `harness`) per hypervisor,
  never three, and your board status says which you hold.
- **A Windows-only hosted CI failure gets one rerun** on the current merge
  ref naming the test and its flake issue (open one if none exists), unless
  its signature is deterministic; a second failure, or a deterministic one,
  goes to the VM.
- On the VM, loop the failing test or slice as `docs/dev/dev-machines.md`
  "Sharing" says: a reproduction gets a fix PR, a confirmed flake a deflake
  PR, and an unreproduced failure a deflake PR or an issue naming the
  hosted run once it recurs.
- **A change merged without hosted CI** (a security advisory's private
  fork) first runs every hosted job's commands for each platform it
  touches on the dev machines (the Windows dev VM for Windows, a Linux dev
  box for the rest; macOS has no dev machine, so the change notes that
  macOS is untested before merge), because nothing else tests it before
  master.
- **A PR that adds a `windows-latest` test resting on real process
  spawn/wait/kill, sockets or named pipes, file locks or atomic replace, or
  timeouts (a harness `run.py` scenario included; a test that only mocks
  them is exempt), or changes how such a test uses them, merges only after
  20 clean hosted `windows-latest` runs of that test** (the Rust workflow's
  `mode=stress` dispatch), because the VM admits what the hosted runner
  then fails.
- The stress loop allows one replacement per iteration only when jobs API
  history proves setup failed before the test step, with every attempt and
  cause recorded and any test or later failure still failing the loop.
- **No automatic restarts:** patch the VM only when the maintainer asks,
  and restart only the dev machine you use, never the hypervisor or
  another guest.
- Test runs over SSH use the redirect form too (`... > log 2>&1; "exit
  $LASTEXITCODE"` in the VM's PowerShell 7), never a pipe.

## Disk space (builds and long runs)

- **Check free space before** a Rust build, full suite, eval run or bulk
  download on each volume it writes to (`df -h <path>`, `Get-PSDrive`) and
  don't start below 8 GB, because a full disk kills runs mid-step.
- **A Rust `target/` is a cache:** keep one per worktree, or share one only
  between builds that `cargo clean -p` their workspace's packages when the
  checkout changes, and `cargo clean` your own stale profiles before a big
  rebuild, because cargo reuses another checkout's units from a shared one
  and reports its binary as yours.
- **Below the floor, stop starting heavy work**, free only your own caches
  and tell the maintainer or your launching session; others' worktrees,
  evidence and caches are not yours, and removing a merged branch's cache
  (by its owner or with the maintainer's go) is recorded (path, size, why).
- **When all of a session's work has merged and nothing is stacked on it,**
  it runs `python ops/prune_worktrees.py --mine --apply` before it ends
  (read `docs/dev/worktree-retention.md` before pruning anything by hand).
- **Watchers include disk:** each heartbeat over a long run reports free
  disk.

## Stopping processes (shared host)

All sessions here share one process table, so stop only processes you can
prove are yours.

- **By the PID recorded at launch, with its tree**, while it still runs: the
  harness's task stop, or `taskkill /PID <pid> /T /F` (Git Bash: `taskkill
  //PID <pid> //T //F`, and the Windows PID is `cat /proc/$!/winpid` because
  `$!` is an MSYS PID; PowerShell: `(Start-Process ... -PassThru).Id`).
- Record the start time at launch or discovery (`(Get-Process -Id
  <pid>).StartTime`) and re-check PID and start time just before stopping,
  because PIDs are reused and command lines repeat; if either mismatches or
  can't be read, don't.
- **By a marker unique to your run** once it left your tree (a run id in
  argv or your own harness home; the shared worktree path is not unique):
  exclude the searcher and its parent, check the matches, stop them by PID.
- A server started by a tool you don't control is stopped through that
  tool, or by asking its owner on the board.
- **Never by image name, shared attributes or a non-proving command-line
  pattern:** `taskkill /IM` or `/FI "IMAGENAME eq ..."`, `Stop-Process
  -Name`, `Get-Process <name> | Stop-Process`, `wmic ... where name=...`,
  `pkill` / `pkill -f`, `killall`, or patterns like `pseudolife_memory.cli
  serve`, `pseudolife-daemon`, `run.py`.

## Review discipline

- **Recall precedes review:** `memory_search` and `memory_lesson_search`
  the target area first and report memory-vs-file mismatches as findings;
  the session that owns the work corrects memory (`memory_fact_set` +
  `memory_outcome`), a reviewer only reports.
- **Every PR gets a review pass before the merge click** (`/code-review`
  medium, or a reviewer subagent over the branch diff); green CI does not
  replace it.
- **Every review pass of a diff touching anything but docs and ordinary
  tests** (source in any language, scripts, hooks, workflows, dependency
  and lock files, `tests/conftest.py` and shared test helpers) **also runs a
  Codex second review** in the background over the same diff, `codex exec
  review --base <its base> -m gpt-6.2-sol -c
  model_reasoning_effort='"high"' -o "$OUT.md" > "$OUT.log" 2>&1` (`$OUT`
  per pass outside the tree, named by the reviewed short sha;
  `--uncommitted` pre-commit, `--commit <sha>` for one commit), because one
  model family misses what another catches; docs-only diffs and test-only
  diffs (ordinary `tests/test_*.py` and test data) skip it.
- Pin model and effort on the command line and check the log header names
  both, and stop a run early only by its own process tree ("Stopping
  processes").
- Verify each Codex finding against the code and record both reviews in
  the PR (or commit body), each finding labelled by source with your
  verdict, disagreements surfaced rather than silently resolved; a missing,
  signed-out or failed Codex run is recorded as a single-reviewer pass.
- A declined or deferred review finding is also recorded in a commit
  message on the branch (cause, effect, reason), because `codex exec
  review` reads the commits, never the pull request body.
- **The review-pass and Codex rules bind only the session that owns the
  PR** (the opener,
  the forwarder, or the maintainer's session taking up an outside PR): a
  reviewer of any kind reviews the diff it was given, starts no other
  review, subagent or Codex run, and does not call its own pass
  single-reviewer.
- When Codex authored and owns the PR, one fresh `gpt-6.2-sol` review at
  high effort or above meets both passes, since a second same-model pass
  adds little independence for its cost; a Claude session that owns or
  forwards it still runs both.
- **Under a conductor, the opener owns its pull request to a clean review:**
  it hands over only when a fresh reviewer subagent over the whole diff at the
  final head (after a text-only fix, over that fix alone) reports nothing
  blocking, every fix round included and each fix round's commits also given
  the Codex second review (for a Codex-owned PR, the one fresh review above
  serves as both), because most findings after a first review sit in the fix's
  own code.
- **A finding blocks only when** it breaks something the change must keep
  true, leaves an acceptance point unmet, makes a public statement false or
  lacks required evidence; anything else is a note or a new issue, for every
  reviewer, the Codex second review included, and the conductor alike, because
  a bar that moves never converges.
- **A worker decides its design** inside what its brief says must hold, and
  records each choice and each declined finding in the pull request; it asks
  first only before changing user-visible behaviour, what must hold, policy
  text or the schema, or doing anything that could lose data, because asking
  leave for a recordable choice costs a round and moves the design to whoever
  answers.
- **The conductor checks a handover's evidence, not its code** (what must
  hold, each path that could break it and its test, the clean review at the
  final head, CI), and commissions one independent review of the code, once,
  at the final head and without a further Codex run, only for a change that
  can lose data, crosses a security boundary, acts for the maintainer, changes
  the schema or rests on locking, because a second line-by-line reviewer on
  every round only moves the author's work to the conductor.
- **A send-back names what is broken and one reproducer, never the fix, and a
  second send-back of one pull request goes to the maintainer as a choice**
  (split it, change the approach, reassign it), because a third round of the
  same kind rarely ends differently.
- **A third final review that is not clean stops the worker:** before any
  fix it sends the conductor the findings, their classes and its options, and
  the conductor brings the maintainer the choice (split it, change the
  approach, accept a stated gap), because each fix made under review seeds the
  next finding.
- **The final review starts after hosted checks are green, and a fix that
  only rewords text after a review clean on code gets a review of that diff
  alone,** because a pending check or a second whole-diff read costs a round
  and finds nothing new.
- **A fix commit gets its Codex review only after its touched and dependent
  tests have passed on it,** because a fix reviewed before it was tested buys
  a review round for a defect its tests would have caught.
- **On a second Codex finding in one mechanism, stop patching:** list every
  state it can be in and who else can change it, then cover them in one commit
  or replace it with a refusal that names its fix, because each patch made to
  a reviewer's suggested remedy seeds the next finding.
- **A note saying the code does what a must-hold forbids is not closed by
  rewording docs:** fix it, or ask the conductor to accept a named residual,
  because the next reviewer classes the same fact as blocking.
- **A final review first follows the state:** for each step that reads state
  and acts on it later, and each process or container the change starts,
  stops, pauses or copies, the reviewer says what an interrupt, a second run,
  a scheduled job or the operator can do in between, and where an outside
  system's answer (Docker, the operating system, PostgreSQL) can differ from
  the truth, because an audit of tests and text against what must hold misses
  what another actor does between a check and an action.
- **A guard that acts for the maintainer or marks a security boundary is
  briefed with its threat model** (what must never happen, which gaps are
  accepted) before code, its reviewers get the same brief, and it refuses
  whatever it does not positively recognise, because a list of known-bad
  forms is never complete.
- **A review finding names the class of problem, not only its instances:**
  the fix closes the class and lists the forms it considered, and the next
  round checks the class, because a fix scoped to the named examples leaves
  the next example for the next round.
- **Perf, cache and index changes get an independent review before
  commit** (`/code-review` medium or a reviewer subagent).
- **Codex ties a plugin hook's approval to the whole plugin bundle** (every
  file under `plugin/`, since Codex 0.164), so any `plugin/` change that
  reaches a Codex user stops their hooks until they approve again: say so in
  the changelog fragment, and keep the `hooks.json` pin in
  `tests/test_codex_hook_launcher.py` current, because the definition is
  still part of what Codex approves.
- **New behaviour has a test watched RED before the fix;** for invalidation
  contracts, disable each hook and confirm the test goes red (one that never
  does is decoration: say so).
- **A tuning constant set for a measured reason carries a comment naming
  the measurement** (what, when, scale; see `max_searches_per_hop` in
  `rust/daemon/src/config.rs`), added as files are touched, no
  retrofit sweeps.
- **Eval- or retrieval-affecting changes run `evals/regression_gate.ps1`
  before commit, and extraction or dream-path changes re-run the ladder
  instead**, on Rust, when the maintainer authorises the run; PRs record
  the judged result or pending status per "Eval discipline"
  (`evals/README.md`), read before any eval run.
- **A published benchmark number** commits its artifact with the claim and
  adds its row to `tests/test_eval_evidence.py` in the same change.

## Extractor model and mode lists

- The extractor modes and dreamer models are listed in several places
  (installers, shim autostart help, `docs/guide/dreaming.md`, the Console's
  `DREAMER_MODELS`, the Extractor panel, both shims' `/models`) and
  `tests/test_extractor_model_lists.py` fails while any list or named
  default differs.
- A real new Claude or OpenAI release joins every list in one change, as an
  option, and becomes the default or "recommended" only after a ladder run
  measured it, with the claim it replaces retired at its old site, not
  deleted.

## Pull requests

- **Open the body with 1–3 plain-language sentences** (the problem as a
  user or maintainer would notice it, then the change), then the detail
  and the Verification block `.github/PULL_REQUEST_TEMPLATE.md` asks for,
  because a body that opens with a plan inventory is unreadable six months
  later.
- **Titles say why it matters, not the mechanism**, within `type(scope):`.

## Release / publish procedure

Invoke the `release-procedure` skill for any release, version cut or
publish (GitHub release, GHCR, plugin marketplace; PyPI and the MCP registry
stay frozen at 0.27.0); do not release from memory of it.

## Repo hygiene — no PII, ever (public repo)

- **Never commit PII or machine identifiers** (emails, OS usernames such as
  `C:\Users\<real name>`, hostnames, LAN IPs or subnets, tokens, keys); use
  the placeholders the guard allows (`<user>`, `example.com`, synthetic
  `10.0.0.x`), because merged-PR commits stay reachable via `refs/pull/*`
  forever.
- **Extend the guard, don't just scrub:** a new identifier class joins
  `tests/test_release_ux.py::test_tracked_tree_carries_no_maintainer_identifiers`
  with a watched RED before the scrub, because the guard has known gaps (no
  generic email scan) and supplements the rule.
- **Commit as the GitHub noreply address**
  (`Pseudogiant-xr@users.noreply.github.com` for the maintainer's sessions;
  an outside contributor uses their own), and keep tee'd script output
  (`deploy-*.log`) out of the tree, since it embeds home paths.
- Check an unexpected remote commit with `git show --format=%ae` before
  building on it, because GitHub web-UI edits stamp the real email unless
  "Keep my email addresses private" is on.
- **A real secret in a pushed commit is rotated first**; a rewrite is
  tidiness, not remediation.

## Memory (Pseudolife MCP tools)

- In-turn subagents report instead of writing memory; a session logs
  `memory_outcome` at task end, since outcomes alone feed the lessons shown
  at session start; deploys and eval results get a `memory_store` with
  source `pseudolife-mcp`, status chatter `source="status"`.
- **In-flight work is written, not remembered:** launching long-running
  work writes a `source="status"` entry (what, where, expected finish) and
  another when it ends or is abandoned.
- Questions about current status or other sessions' work are memory
  questions: `memory_search` with `sources=["status"]` before or beside git.

## Glossary

Use these terms, and only these, with the maintainer, in PR bodies and in
commit messages; the full list is `docs/dev/glossary.md`, read before a PR
body or commit message that names a memory concept. The terms this file
uses:

- **bank / daemon / shim**: the durable memory volumes; the HTTP service
  owning them (one process, one bank); the stdio MCP bridge to the daemon.
- **conductor**: the maintainer's board role that acts for them on the
  board, held as the lease `conductor:<project>`.
- **episode**: the session-scoped handle every write is stamped with.
- **dream**: consolidation: pull the unconsolidated stream, extract claims,
  `fact_set`, advance the monotonic cursor.
- **cortex / slot / supersede**: the canonical-fact store; one current
  value or member set per `(entity, attribute)`; replacement that keeps the
  old value as audit history.
- **lessons / outcomes**: `memory_outcome` signals distilled into the
  guidance shown at session start.
