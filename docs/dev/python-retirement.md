# The move to Rust: a record

The Python engine is retired. The frozen `pseudolife_memory` package was
deleted on 3 December 2026 (#2128), and the native client (`rust/shim`) and
the Rust daemon (`rust/daemon`) are the only engine. This page records how the
move was made, the constraints it leaves behind and what was never proved. It
no longer assigns work: the rules in force are in [CLAUDE.md](../../CLAUDE.md),
and the command-by-command state is in [CUTOVER.md](../../rust/CUTOVER.md).

## What landed, in order

| When | Change |
|---|---|
| 0.23.0, 11 November 2026 | The Rust daemon became the default Docker engine. |
| 14 November 2026 | The Python package was frozen: behaviour changed in Rust only, under the `Python freeze` check (#1546). |
| 0.24.0, 15 November 2026 | Every release carried the native client archives; a person could move a machine to the native client with `PSEUDOLIFE_SHIM_ENGINE=native`. |
| 0.25.0, 22 November 2026 | The opt-in native client installed without host Python and moved Docker banks; a legacy bank is imported through the archived 0.23.1 image (#1778). 0.25.1 is the last release that publishes the Python daemon image. |
| 0.26.0, 28 November 2026 | The installers and an attended `update` set up the native client by default, and an attended release update moves every Docker host to the Rust daemon. |
| 0.27.0, 29 November 2026 | The last wheel. PyPI and the MCP Registry stay at 0.27.0. |
| 29 November to 3 December 2026 | The frozen package's own tests, the in-process Python evals, the oracle tooling and the stress loop's live-oracle selections were deleted; the Python daemon image's build files went; releases stopped publishing a wheel; the installers stopped installing or falling back to the Python client; the tunnel (#2121) and update's shadow mode were retired. |
| 3 December 2026 | The package, its packaging and the `Python freeze` check were deleted (#2128), with the tests' last uses of it (#2127). |

The changelog sections of those releases and the pending `changelog.d/`
fragments hold the detail.

## Constraints that outlive the move

**Legacy banks need the archived 0.23.1 image.** The native release updater
checks the bank and the selected Rust image before it replaces the daemon.
When a bank needs an import, the updater uses the target's verified Compose
bundle to run the archived 0.23.1 Python image by digest. It verifies the
schema, counters and any Chroma import before switching to the selected Rust
image. The archived image is available for Linux amd64 Docker engines. Keep
its digest available: nothing else imports those banks.

**A Python daemon's bearer handover stays on Python.** It names `--tag 0.25.1`,
the last release that publishes the Python daemon image
(`LAST_PYTHON_RELEASE` in `rust/shim/src/cli/update/release.rs`); a Python
daemon built from a checkout newer than that takes the checkout handover from a
checkout at its own version tag
([configuration guide](../guide/configuration.md#changing-daemon-bearer-settings)).

**PyPI is a frozen release index.** Older Python clients still read its JSON
endpoint, which stops at 0.27.0. The release workflow has no wheel, PyPI or
registry job; the images and the readiness marker wait for the `approve` job
([release-assets.md](release-assets.md)). The `pypi` environment and Trusted
Publisher stay, unused.

**Lite, embedded and file mode stay retired.** The native client refuses them
and names the Docker install; an old bank upgrades through a release that
still opens it (0.23.x), and its state is never discarded.

**No new consumer of the package.** `rust/ci/test_package_consumers.py` fails
on a new reference to `pseudolife_memory` that has no reason in
`rust/ci/package_consumers.toml`.

## Installed acceptance matrix

The matrix was the proof planned for the native default. It has not been
run on real release archives on every platform; `ops/acceptance/` prepares
its disposable fixture, and a result from that fixture leaves the matrix
pending. Use disposable homes, credentials, client registrations, schedules
and Docker banks, never a personal client configuration or the live bank.

| Scenario | Windows x64 | Linux x64/arm64 | macOS Intel/Apple Silicon |
|---|---|---|---|
| Clean install with Python and pip absent from the executable search path | Real archive, installer, registration, first MCP session | Both supported archives; supported Docker host for a local bank | Both archives; compile/version alone is insufficient |
| Upgrade from 0.23.x and from a Python client; native rerun | Old runtime remains readable; ownership, locale and long paths | Existing registrations, umask/group ownership, links | Existing registrations, user paths and scheduling |
| Ordinary native use | Board registration/wake, connect, doctor, Console, update | Same, with ordinary browser and user-service paths | Same; exercise browser and launchd paths natively |
| Bank recovery | Backup/restore and failure recovery on a supported disposable Docker host | Backup/restore, move interruption/rollback, old-bank upgrade route | Client-to-Docker operation; document actual host/target coverage |
| Failure and retry | Corrupt/missing archive, cancellation, locked files, interrupted refresh | Same plus child cleanup and interrupted publication | Same plus native cancellation and launch failure |

For each result record the commit, archive checksum, OS/architecture,
command, exit code, actual outcome and cleanup. A missing platform is **not
yet run**, not an inferred pass.

## Left open

- The installed acceptance matrix above.
- Proof of the legacy import on disposable copies: old schema, pending
  counters, a failed import and an already imported bank.
- A real-process kill of a move's source client after its commit marker
  (`moved.json`) reaches the source and before its move record says
  committed: only the engine model tests cover that window.
- A real Console launch on macOS.
- Proof that existing Python extractor-shim autostart registrations migrate.
- Marking the frozen MCP Registry listing deprecated with a pointer to the
  native install, and a native registry bundle.
- Hosts that still carry a shadow-mode companion or a tunnel autostart from an
  earlier release: [run-rust-beside-python.md](run-rust-beside-python.md) and
  the [tunnels guide](../guide/tunnels.md) list their manual cleanup.
- Kept separate from the retirement: performance profiling and Python-quirk
  cleanup ([#1533](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/1533))
  and the Unicode refresh
  ([#1357](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/1357)).

## Reading old references

Goldens, committed eval artifacts, changelog sections and comments
legitimately name Python files. A frozen-Python score is a measurement of the
Python engine, not of Rust. The production prompt assets under
`evals/prompts/` are Rust inputs (Rust embeds them and the Docker builder
copies them), not leftover Python.
