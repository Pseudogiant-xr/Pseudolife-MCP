# Local Rust parity loop

Run these commands from the repository root in the checkout's development
Python environment. The [CLI harness](cli_harness/README.md) compares exit
status, streams, files, requests and bank state; live mode uses the Python
oracle, while golden mode uses the committed record for the current OS.

Keep Cargo output on E: and reuse the same target directory between iterations.
Give concurrent worktrees separate subdirectories. Keep test TEMP at its
default location so Windows credential fixtures retain the expected ACLs.

```powershell
$env:CARGO_TARGET_DIR = 'E:\rust-target\port-dev'
# The check runs the build only while the lease is free; 75 means it is held.
pseudolife-mcp lease check full-suite -- pwsh -NoProfile -Command 'Set-Location rust; cargo build --locked --bin pseudolife-stdio -j 3; exit $LASTEXITCODE'
if ($LASTEXITCODE -eq 75) { throw 'Wait for the full-suite lease before building' }
if ($LASTEXITCODE -eq 70) { throw 'The lease check itself failed; the build did not run' }
if ($LASTEXITCODE -ne 0) { throw 'Cargo build failed' }
$candidate = Join-Path $env:CARGO_TARGET_DIR 'debug/pseudolife-stdio.exe'
```

The check runs from the repository root, so Python imports this checkout's
CLI; building inside `rust/` selects its pinned toolchain. On Linux, use a
separate Linux target directory and the `debug/pseudolife-stdio` filename.
Gate a sequence of steps as one command, so that every step waits on the
check (`lease check full-suite -- pwsh -NoProfile -Command 'Set-Location rust;
cargo clippy && cargo nextest run && cargo build'`); a bare check followed by
`;` runs the steps whatever it said.

Run a single row, live or against its golden:

```powershell
python rust/cli_harness --row mail --candidate $candidate -v --out mail-live.json
python rust/cli_harness --row mail --golden --candidate $candidate -v --out mail-golden.json
```

For one case, add `--case ring-past-seen`. Other rows are listed by
`python rust/cli_harness --help`. Bank-backed rows need the disposable bench
PostgreSQL and test login described in [CLAUDE.md](../CLAUDE.md); the harness
refuses production database names and non-test logins.

The goldens (`goldens/<row>.<platform>.json`) were first recorded from the
frozen Python oracle, whose recorder left with it. A deliberate Rust
behaviour change re-records its golden from the candidate. The first
command is a dry run that
prints each case as unchanged, changed (with the replay's difference) or new
and exits 1 if anything would change; `--write` then replaces only the
changed and new cases of this platform's golden:

```powershell
python rust/cli_harness --row mail --case ring-past-seen --record-candidate --candidate $candidate
python rust/cli_harness --row mail --case ring-past-seen --record-candidate --candidate $candidate --write
```

Repeat it on the other OS when that golden pins the case too, and replay the
written golden once more with `--golden` before committing: the recorder
checks each entry only against the single run it came from, so a value that
varies between runs shows up only on a second run. It refuses a vacuous
case, a deferral (unless `--allow-deferral`) and an entry that would not
replay against its own run. Re-record only a difference you can name as the
intended change; a red replay you cannot explain is a finding, not a golden
to rewrite ([Goldens after the freeze](cli_harness/README.md#goldens-after-the-freeze)).

The daemon harness records whole scenarios the same way, through the golden
replay's own Rust-only path: `run.py golden --record-candidate` is a dry run
unless `--write` is given and selects scenarios with `--only`. It reports
each scenario as unchanged, changed or new, and refuses a deferral (the
declared 501 body, no override), a run that fails a check the replay makes
whatever the golden says (a boot's warmup probe, the extractor stub table, a
read-only bank), and a golden that would not replay against its own run. All
`run.py` goldens except the `static-*-windows`/`-linux` pairs are shared by
both OSes, so replay a written one on the other OS before landing it. The 42
w2e scenario recordings under `rust/daemon/harness/goldens/w2e/` and `w2e.py
golden` (including `--record-candidate` and `--mutant`) were retired in
December 2026 (#1378); when they were retired, Rust tests under
`rust/daemon/src/` covered 32 of the 42 scenarios and part of 5 more, and the
cases left uncovered are recorded in #2444 and #2456 to #2460. The scenarios
that compared Rust with the Python daemon live were removed the same month
(#S22ISSUE).

CLI source mutants were retired on 17 November 2026. Run the Rust unit and
contract tests and committed golden replay; CLI changes no longer maintain
source-mutant declarations or witnesses.

The [daemon harness](daemon/README.md#the-harness) has equivalent `live`,
`golden`, `live --record` and `mutants` modes, with `--only <scenario>` for a
single scenario. Its README names the model/runtime and disposable-bank setup.

Command sources, verified at `049863c9`: [CLI runner](cli_harness/runner.py)
(`_default_candidate`, `record`, `main`), and [bank guards](cli_harness/rows/_bank.py)
(`_login`, `url`, `_connect`). The existing commands need no wrapper.
