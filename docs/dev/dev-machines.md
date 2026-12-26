# Dev machines and suite launchers

Where development work runs on the maintainer's setup, and how the
full-suite launchers behave. `CLAUDE.md` holds the short rules; this page
holds the rest of them and the detail. Machine names, addresses, SSH aliases,
lease names and test-database settings live only in private config (the
maintainer's `~/.ssh/config`, `~/.pseudolife-mcp/locks/full-suite.remote`,
each machine's `~/.config/pseudolife-suite/env` and `full-suite.lease`) and
in the memory bank (search "dev machines homelab"), never in this tree.

## The machines

- **The maintainer's Windows host.** Interactive work and targeted test
  runs. Its full suites run on the Linux box (`ops/remote-suite.ps1`, or
  `python ops/integrate.py suite` for a batch), and in local WSL only while
  the maintainer has said this PC is available ("Sharing"), because a full
  suite here overloads the desktop he is using; never natively, because a
  native Windows full suite's hook-script tests start Git Bash processes in
  bursts that stall mouse input.
- **The agent controller** (a guest of the same hypervisor). The only
  homelab machine that hosts agent sessions; it sends work to the machines
  below and runs none of their suites itself. Further down this page "the
  controller" means whichever host runs the command being described.
- **Linux dev boxes** (the homelab "box" and its sibling, guests of one
  hypervisor). Linux full suites, Rust builds and tests on Linux, and long
  or CPU-heavy Linux work that would otherwise load the Windows host.
  `ops/remote-suite.ps1` dispatches to the one box its `full-suite.remote`
  names. `PSEUDOLIFE_SUITE_REMOTE` can point one run at the sibling once
  the sibling has its own suite env and lease file; a dispatched run
  refuses a machine without its own lease name.
- **The Windows dev VM** (a guest of the same hypervisor). Windows-only
  flake repro loops, Windows Rust builds under MSVC, and native-Windows
  behaviour: process ownership and shutdown, named pipes, junctions, UNC
  and device paths. It is also where native Windows full suites run, which
  the Windows host refuses. Its disk, like the Linux boxes', is on
  the hypervisor's NVMe pool, so its Rust target is an ordinary cache. Its default
  SSH shell is PowerShell 7. Its updates are notify-only and paused, with
  automatic restart disabled.
- **Hosted CI.** The merge gate. Its required Windows job runs the product
  paths that differ on Windows, not the full suite (`.github/workflows/ci.yml`,
  `test-lite-windows`); the Windows installer, hook and board plumbing runs
  in the non-required `test-windows-nightly` job.

The dev machines share the hypervisor's RAM, which carries two heavy runs
at once in any mix (a full suite or a batch's `harness`
gate, on two Linux boxes or a Linux box and the Windows VM), never three.
Nothing enforces that limit: `ops/remote-suite.ps1` checks only the machine
it dispatches to.

## Rules for using them

- **They are development tools, not merge gates**, with three exceptions.
  Windows-sensitive Rust changes (`cfg(windows)` or `windows-sys`, process
  spawn, wait or kill, sockets or named pipes, file locks or atomic replace,
  timeouts, Windows parity slices) build and run their affected test binaries
  and harness slices on the Windows VM before CI. A Windows change whose
  effect cannot be bounded takes the VM's native full suite. A second or
  deterministic Windows-only CI failure goes to the VM.
- **A Windows-only hosted CI failure gets one rerun** on the current merge
  ref, naming the test and its flake issue (open one if none exists), unless
  its signature is deterministic.
- On the VM, loop the failing test or slice ("Sharing"). A reproduction gets
  a fix, a confirmed flake a deflake PR.
- **A PR that adds a `windows-latest` test resting on real process spawn,
  wait or kill, sockets or named pipes, file locks or atomic replace, or
  timeouts** (a harness `run.py` scenario included; a test that only mocks
  them is exempt), or changes how such a test uses them, merges only after 20
  clean hosted `windows-latest` runs of that test (the Rust workflow's
  `mode=stress` dispatch), because the VM admits what the hosted runner then
  fails. The loop allows one replacement per iteration, only when the jobs
  API history proves that setup failed before the test step, with every
  attempt and cause recorded.
- **A change merged without hosted CI** (a security advisory's private fork)
  first runs every hosted job's commands for each platform it touches on the
  dev machines. macOS has none, so the change says that macOS is untested.
- **No automatic restarts:** patch the VM only when the maintainer asks, and
  restart only the dev machine you use, never the hypervisor or another
  guest.
- A PR cites the run by role with its commit, command and result, never by
  name or address.
- Test runs over SSH redirect too (`... > log 2>&1; "exit $LASTEXITCODE"` in
  the VM's PowerShell 7), never pipe.

## Test databases

- **Linux boxes** use a separate loopback test server (127.0.0.1:5434),
  never the live bank's Postgres (5433). The suite user's shells source
  `~/.config/pseudolife-suite/env`, which sets
  `PSEUDOLIFE_TEST_PG_HOST_PORT=127.0.0.1:5434` and its
  `PSEUDOLIFE_TEST_PG_PASSWORD`, so every default path (per-run databases,
  the admin URL, reachability probes) uses it. Do not use a fixed
  `PSEUDOLIFE_TEST_DATABASE_URL` instead: that shares one database between
  concurrent runs and covers only the fixtures, leaving the default paths
  on 5433.
- A **dispatched run** (`PSEUDOLIFE_SUITE_DISPATCHED`) refuses to start
  unless that address names a port other than 5433 and the machine
  has its own lease name, and its pytest then refuses any server it would
  use that holds a production bank, so the live bank's container on its
  Docker-network address (port 5432) is refused too (`dispatched_live_bank_refusal` in
  `tests/pg_defaults.py`). Dispatched runs add a systemd `MemoryMax=16G`
  scope, since the box also serves the live daemon; that needs
  password-free sudo that may preserve the environment (`NOPASSWD:SETENV:`
  for `systemd-run`, or `NOPASSWD: ALL`). No agent session runs on a box:
  the agent controller hosts them and dispatches work here; a run started on the
  box by hand (`python -m pytest tests/`) takes the same one-suite lock.
- **The Windows VM** uses `pg0-embedded`'s PostgreSQL
  (`rust/ci/requirements-postgres.txt`) on
  loopback inside the VM, started for each test run by a wrapper kept in
  the VM's private config. A Windows SSH session's child processes end
  with the session, so a server started by hand dies when you disconnect.

## Suite launchers

- **`ops/remote-suite.ps1`** tests the committed HEAD on the box over
  SSH. The box's clone fetches a pushed commit from origin; an unpushed
  one travels inside the dispatch as a git bundle of what `origin/master`
  lacks, so nothing is pushed for a run. With a box configured, the box is the
  only candidate unless the maintainer has said this PC is available (the
  switch below): then the box comes first and local WSL takes the overflow,
  or the run when the box cannot be probed. Without that statement it
  waits for the box, saying so once a minute, and refuses a box it cannot
  probe. `PSEUDOLIFE_SUITE_WHERE=local|remote` forces a
  machine, and `local` says it overrides the rule. With no box configured,
  local WSL runs as before. The first lines name the machine and why. Its
  log and a JSON result (machine, commit, exit code, pytest's summary line,
  whether the real native client ran) land in
  `~/.pseudolife-mcp/suite-results`. It does not dispatch to the Windows VM.
- **`ops/wsl-suite.ps1`** tests the worktree's committed HEAD from a copy
  on WSL's own filesystem and refuses uncommitted changes to tracked files.
  With a box configured and no availability statement it refuses a full
  run (not a targeted one), naming the remote command.
  It keeps a uv environment per checkout under `~/.venvs/pseudolife` in WSL
  and copies under `~/.cache/pseudolife-suite/work`; each run prunes those
  unused for 3 days or past the 8 most recent, under their locks
  (`PSEUDOLIFE_SUITE_PRUNE_DAYS`, `PSEUDOLIFE_SUITE_KEEP`,
  `PSEUDOLIFE_SUITE_PRUNE=off`). It forwards the test login file
  (`~/.pseudolife-mcp/test-pg.env`; only without one does it copy the
  worktree's `ops/.env`), needs the models in WSL's own Hugging Face cache
  (see `ops/wsl-suite.sh`), and forwards the bearer, so the run still shows
  as the `full-suite` lease. From Windows, `lease check full-suite` sees a
  WSL run through the board only; its local-lock line stays free.
- **Workers.** With no arguments, `ops/wsl-suite.sh` (which both launchers
  run) adds `-n N --dist loadfile --durations=30`. N is at most 4, one per
  two CPUs and one per 6 GB of memory, the memory being the smaller of RAM
  and the run's cgroup limit: 4 in the Windows host's WSL (8 CPUs, 40 GB),
  at most 2 under a box run's 16 GB systemd scope. Below 2 it runs one
  process. `PSEUDOLIFE_SUITE_WORKERS` overrides it (`1` for one process).
  Measured 2026-10-19 in WSL at 4 workers: about 11 min against 28-31 min
  single-process, peak 20.2 GB used. Arguments still replace the default
  unchanged.
- **Leases.** Each machine mirrors its suite on the board under its own
  lease: `full-suite` on the Windows host, `full-suite@<name>` on a dev
  machine, set in its private `full-suite.lease` (`PSEUDOLIFE_SUITE_LEASE`
  overrides). Without that file a run falls back to `full-suite`, the
  Windows host's lease, and the board mislabels it.
- **The real native client.** `PSEUDOLIFE_SUITE_NATIVE_CLIENT=1` makes
  `ops/wsl-suite.sh` build `pseudolife-stdio` on the machine the suite runs
  on, as the hosted `test` lane does, and run the tests that need it
  (`docs/dev/merge-batches.md` "Validating it"). That machine needs
  cargo through rustup, flock, and 8 GB free where the build cache lives
  (`~/.cache/pseudolife-suite/cargo-target`, or
  `PSEUDOLIFE_SUITE_CARGO_TARGET_DIR` set there; a general
  `CARGO_TARGET_DIR` is not used). `ops/remote-suite.ps1` turns it on by
  itself for an `integrate/*` or `stacked/*` branch. Every run prints `wsl-suite: real
  client: yes|no` before pytest starts.

## Batch compile check

`python ops/integrate.py build` runs a batch's Rust compile check on a dev
machine when `~/.pseudolife-mcp/locks/rust-check.remote` exists on the host
that runs `build` (`docs/dev/merge-batches.md`, "Where it runs"). On the
maintainer's setup that machine is the Windows dev VM. The tool reads the
file and never writes it. It holds one `key=value` per line, and a line
starting with `#` is a comment:

- `ssh=`: the machine's `~/.ssh/config` alias (required). ssh runs with
  `BatchMode=yes`, so it needs a key that works without a prompt.
- `repo=`: the path of a clone of this repository there (required), in
  letters, digits, spaces and `_ . : \ / ~ -` only, since it travels as a
  PowerShell literal. Keep a clone of its own for the check, so nobody
  else's worktrees or prunes touch it.
- `role=`: what the batch body calls the machine, one of `Windows dev VM`,
  `Linux dev box` or `remote dev machine` (the default), so never its name.

`PSEUDOLIFE_RUST_CHECK_WHERE=local` runs the check on the host that runs
`build`, and `=remote` refuses to run without the file. The machine needs
PowerShell 7.2 or later (`pwsh` on `PATH` for ssh sessions), git with
network access to origin, and rustup's cargo. The far half refuses, as not
run, in four cases:
- while the machine's full-suite lock
  (`~/.pseudolife-mcp/locks/full-suite.lock`) is held, so a compile check
  never overlaps a full suite;
- below 8 GB free on the filesystem beside the clone (where the gate copy and
  its target live, its own mount included), so a full disk never reads as a red
  batch;
- while `<repo>.rust-check-no-hooks` exists. Its git runs with
  `core.hooksPath` pointed at that path, so a hook a batch's build script
  wrote into the clone never runs;
- when a killed `worktree add` left `<repo>.rust-check` without its `.git`.
  Remove that folder by hand and build again. The far half (`ops/rust-check-remote.ps1`)
keeps three things beside the clone: the gate worktree `<repo>.rust-check`,
its own target directory `<repo>.rust-check-target`, and the lock file
`<repo>.rust-check.lock`. It removes its private ref and the bundle after
every run, and sweeps those a killed run left before it starts. Its
verdict is its last line, tagged with a nonce `build` sends on stdin, so
no line cargo passes through can stand in for it. The target is a cache,
so a cold check refills it.

## Batch harness

After `build`, run `python ops/integrate.py harness`; it prints a JSON
result for `open` ([merge-batches.md](merge-batches.md), "Validating it").
It sends a git bundle, so the head needs no push, and it never falls back
to this PC.

The harness uses `rust-check.remote` with `role=Windows dev VM`. Its clone
must have git, PowerShell 7 and uv. The machine's private
`~/.pseudolife-mcp/rust-harness-services.ps1` defines `Start-HarnessServices`
(start and prove its test PostgreSQL and Linux Docker engine; set the test
login/environment) and `Stop-HarnessServices` (clean up even after partial
startup). The controller takes the database turn before the suite lock, matching
a wrapped worker command whose pytest child takes the suite lock during startup.
It holds both through cleanup and releases them in reverse order.
It keeps its own `<repo>.rust-harness` worktree and clone lock beside that
configured clone, and refuses under 8 GB free there. Every run creates a fresh
`<repo>.rust-harness-env-<run-id>` environment, using uv's download cache.
After service cleanup it removes only the exact environment it created:
the run name must match, no reparse point may occur in that tree, and no
process may still use it. A failed check leaves it for inspection and makes
the gate not run. The log measures environment creation and dependency install.

The result records the exact head, selection, role, exit, summary and
timestamps; logs and JSON stay private under the controller's
`~/.pseudolife-mcp/suite-results`.

`harness` accepts `--lock-wait-seconds` (default 1200) for its suite and
clone locks. The harness's database turn refuses fast by default;
`--database-turn-wait-seconds <seconds>` explicitly requests a bounded wait.
A timeout,
unreachable machine, missing dependency or service, failed cleanup or low
disk is not a passing gate. Resolve the named cause and rerun the command;
never substitute a note or another head's result. An interrupted worktree
without `.git` is refused for inspection, never silently overwritten.

The compile check and harness accept the literal `integrate/*`
or `stacked/*` branch ref in the bundle. For a stacked branch, the bundle
includes the open parent's commits since the published master base, so a
dev clone can run the gate even if it has fetched only master. The gate
records the stacked commit and uses the same machine locks and recipes as
an integration branch. See [Stacked local gates](merge-batches.md#stacked-local-gates)
for when the results can carry to an integration batch.

## Sharing

`CLAUDE.md` ("Sharing the machine") holds the short rules. These complete
them, and the knobs and procedures follow.

- **Suite notices.** The suite lock is mirrored as the board lease
  `full-suite` (`full-suite@<name>` on a dev machine), which tells every peer
  whose status shows `suite=running`, `suite=queued` or `gpu=`, or whose park
  names that lease. Such a run needs no hand-written notice. A run the mirror
  does not cover (lock off, no bearer, a GPU launch outside `Start-Qwen`, any
  saturating window) is announced by a `SUITE-START` message to those peers
  with pid, worktree, ETA and a stop switch (a sentinel file), and ended with
  a `SUITE-END`.
- **Before saturating work** (stress loops, benchmark sweeps, a model server,
  a large in-memory eval), also look for that machine's `suite=running` on
  the board, and stop at once if its suite starts. The overlap causes timing
  flakes and os error 1455.
- **Mail** goes to a conductor or the session that launched you only for a
  ruling you need, an answer it asked for, a credential or data-safety event,
  or a finished PR.
- **A symptom with evidence of shared impact** (a hung interpreter, os error
  1455, a silent daemon, a failure in peers' runs too) goes to the peers
  before you debug it. A failure only your change explains is yours.
- **Waking.** A park does not keep a listener alive. Without a Claude Code
  Stop hook listening, arm a main-session background `pseudolife-mcp
  wait-mail --timeout 7000` (again after each ring or timeout) or the Codex
  doorbell, or say `next-turn-only` in your park and tell the maintainer when
  an urgent dependency cannot wait. A Codex session run by T3 Code always
  parks as `next-turn-only`, because T3 releases the thread two minutes after
  its last turn.
- **Stopping processes.** Record the PID and start time at launch
  (PowerShell `(Start-Process ... -PassThru).Id`; in Git Bash `$!` is an
  MSYS PID and the Windows one is `cat /proc/$!/winpid`), re-check both just
  before `taskkill /PID <pid> /T /F` (Git Bash: `taskkill //PID <pid> //T
  //F`), and don't stop when either differs. A process that left your tree is
  yours only by a marker unique to your run (a run id in its arguments, your
  own harness home), never by the shared worktree path; exclude the searcher
  and its parent. A server that a tool you don't control started is stopped
  through that tool or its owner.
- **Disk.** Check free space on every volume a build or long run writes to.
  Below 8 GB start nothing heavy, free only your own caches and tell the
  maintainer or your launching session. Removing a merged branch's cache is
  recorded (path, size, why), and a heartbeat over a long run reports free
  disk. Read [worktree-retention.md](worktree-retention.md) before pruning
  anything by hand.

- **Linux temporary storage.** Keep checkouts, Cargo targets, environments,
  bundles, archives and saved evidence under the home directory. Check the
  actual filesystem with `df -h /tmp` before broad
  pytest runs, and remove only your own unused temporary files when done.
  The suite dispatcher inspects the actual filesystem type
  and refuses only when a memory-backed `/tmp` already holds more than 4 GiB,
  naming the cleanup and retry. A disk-backed `/tmp` passes this check.
  The dispatcher
  keeps its transient bundle and script under
  `~/.cache/pseudolife-suite/dispatch` and sets `TMPDIR` under the same home
  cache. Its worktrees, environments
  and targets also remain on disk under home.

- **Windows VM database turns.** Every database-using worker command must
  use the same VM account/lock folder as the gate. This account opts into an
  exclusive machine turn because its harness starts and stops PostgreSQL:

  ```powershell
  New-Item -ItemType File -Force -Path "$HOME/.pseudolife-mcp/locks/test-postgres.turn-enabled"
  ```

  A service-managing gate refuses without this marker and prints that command.
  With the marker, Rust pytest takes the turn even without `--require-databases`;
  standalone database harness launchers and shared connection helpers take it
  too. No marker means one existence check and the previous behavior: hosted
  CI, contributors, and the Linux boxes need no new setup or exclusive turn.
  Their permanently running PostgreSQL remains shared by targeted runs.

  To include service startup and shutdown, or another database-using worker
  command, prefix its foreground command with this one line, including over
  non-interactive SSH:

  ```powershell
  pwsh -NoProfile -NonInteractive -File ops/dev-database-lock.ps1 -Holder worker -- python -m pytest <tests>
  ```

  Contention refuses immediately by default; `-WaitSeconds 1200` requests a
  bounded wait, and pytest accepts `--database-turn-wait-seconds 1200`.
  The script preserves
  the command's exit code and holds `~/.pseudolife-mcp/locks/test-postgres.lock`
  until it returns or fails; keep service startup and shutdown inside the
  wrapped command. Do not detach work from it. The harness takes this lock
  automatically. Its file records holder, PID, process creation time,
  account ownership and acquisition time; a refusal or waiter names the
  verified holder and elapsed hold time. A held
  Windows file handle excludes writers but permits metadata reads. Finally
  releases it; process death releases the OS handle. On Windows, the wrapper
  and harness contain descendants in a kill-on-close job so killing the
  owner also terminates its child tree. Dot-sourcing the helper or calling its
  generic lock functions does not attach an interactive shell to that job.
  The held OS handle is the truth: old metadata never blocks a free lock and
  never frees a held one. If a live holder cannot be named, the refusal says
  so and gives a process-list command. No age-based reclaim occurs. A gate
  child reuses only a verified live ancestor's PID, creation time and account;
  an environment flag grants no turn. After an interrupted
  SSH session, verify the owned children/services have stopped before retrying.
  The lock file is never deleted during normal operation. Experiments use
  `-LockPath <your own scratch lock>` and never the shared lock name.

- **This PC's availability for full suites.** It is the maintainer's
  statement only: the file `~/.pseudolife-mcp/locks/pc-available` on the
  Windows host, which the conductor writes and removes on the maintainer's
  word. The launchers only read it (`ops/suite-availability.ps1`) and never
  guess from processes, the GPU, input or the hour. An empty file (blank
  lines at most) means available until it is removed. One line
  `until=<ISO 8601 time with an offset>` means available until then.
  Anything else reads as not available, and the run says why: a comment
  (even a commented-out `until=`), an expired time or an unreadable file.
  To set it
  until 07:00 AEDT, and to clear it:

  ```powershell
  Set-Content -Path "$HOME\.pseudolife-mcp\locks\pc-available" -Value 'until=2026-11-17T07:00+11:00'
  Remove-Item -Path "$HOME\.pseudolife-mcp\locks\pc-available"
  ```

- **A shared Rust target directory can hand you another checkout's
  binary.** Cargo keys a workspace package by its path inside the
  workspace and judges it fresh by file times, so a build in one worktree
  can reuse units another worktree left in the same `CARGO_TARGET_DIR`
  and print `Finished` with that worktree's code (reproduced 16 November
  2026). Share a target only for third-party crates you never test against
  a specific checkout, or `cargo clean -p` your workspace's packages when
  you switch, as the suite launchers' native-client build does.
- **Suite lock switches.** `PSEUDOLIFE_SUITE_LOCK=fail` exits instead of
  queueing, `=off` skips the lock (the CI default), and targeted runs never
  lock. `PSEUDOLIFE_SUITE_SLOTS` stays at 1 on the Windows host.
  `PSEUDOLIFE_SUITE_WINDOWS=allow` is only for a deliberate native Windows
  run with no WSL suite going; `PSEUDOLIFE_SUITE_LOCK=off` is never a way
  around the host's refusal of native runs.
- **Offline models.** The launchers set `HF_HUB_OFFLINE=1`
  (`ops/wsl-suite.sh`); a direct native full run sets it by hand.
- **Lease check exit codes.** `pseudolife-mcp lease check <lease> --
  <command>` exits 75 while the lease is held, 70 on a failed check, and
  otherwise with the command's own exit code, so a `;` after a bare check
  would run the work whatever the check said.
- **Reproducing a Windows CI failure on the VM.** Loop the failing test or
  slice, 20 runs to start, with CPU load only while no other dev machine
  runs a suite; 20 clean runs rule out failure rates above about 15%, so an
  unreproduced failure that recurs on hosted CI gets a deflake PR or an
  issue naming the hosted run.
