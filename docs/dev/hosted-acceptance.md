# Hosted release acceptance

Use **Actions → Hosted release acceptance → Run workflow** to exercise the
published native client on Linux arm64, macOS Intel, or macOS Apple silicon.
Select the columns and enter a published release tag. The default is
`v0.25.0`. The workflow runs only when dispatched.

Each selected runner checks out the release tag, verifies the native archive
and Compose bundle against the release's `SHA256SUMS`, and calls
`bash ops/install.sh` from that checkout with the client the `engine` input
names:

| `engine` | The installer runs with |
| --- | --- |
| `native` (the input's default) | `PSEUDOLIFE_SHIM_ENGINE=native` |
| `default` | `PSEUDOLIFE_SHIM_ENGINE` unset, as for a user who sets nothing; since 0.26.0 that is the native client |

There is no `python` choice: the Python client is retired, and the
installer of every release since then refuses `PSEUDOLIFE_SHIM_ENGINE=python`.
Every row's scenario expects the release's native client. So on a release
whose default is still the Python client, a `default` run fails at its
native-runtime checks. The legacy start installs (v0.23.1, v0.24.0) still
install their own Python client from their own checkout, and their rollback
stays on it; the update hand-off from them stays the explicit `native`
opt-in, whatever the input says.
The release API's asset digests also check `SHA256SUMS` itself. When the
anonymous API refuses the request, which shared hosted addresses hit, the
job takes `SHA256SUMS` from the public release download alone. Every
receipt records which check applied as `release_verified_by`.
With `native` and `default`, the installer and native client run with
Python and pip off their PATH.
Legacy start and rollback operations use Python in a separate environment.
The jobs use signed-out Codex CLI 0.171.0 installations and disposable bank
credentials. A full dispatch uses up to four hosted slots across the platform
jobs and the summary, with a maximum of 75 minutes per platform job.

## The test peer

Every client row needs a daemon, and hosted jobs cannot reach each other or
a private daemon. Each macOS job therefore builds the daemon from the tagged source
(`cargo build --locked --bin pseudolife-daemon` with Rust 1.94.0), starts it
on a loopback port with its own PostgreSQL 18 and pgvector, and provisions its
pinned models. This daemon is a test peer, not the published daemon image:
only the client steps are evidence about the published release. Each receipt
from it carries that statement as `peer_note`.

| Column | PostgreSQL | ONNX Runtime |
| --- | --- | --- |
| macOS Intel | PostgreSQL 18.7 and pgvector 0.8.7 built from their source archives, checked by SHA-256, because Homebrew has no Intel bottle | 1.23.2 PyPI wheel, the last with an Intel macOS build |
| macOS Apple silicon | Homebrew bottles | 1.27.0 PyPI wheel |

Every wheel is checked against its PyPI SHA-256 before use. Setup shares one
time budget per job: 25 minutes on Apple silicon, 35 on Intel. Model provisioning is retried up to three times inside that budget,
without rebuilding the daemon. A job whose peer cannot come up still runs the
offline refusal probes and leaves the daemon rows pending with the setup
step's reason.

Every home used with the test peer has a Codex home folder before the
install, as after a first Codex start. Without it the published v0.25.1
installer's Codex setup fails. The client rows therefore do not cover a
never-started Codex, and each of their receipts says so. [Issue
#1897](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/1897)

The Linux arm64 job starts with the tagged stock Docker installer and
checks that the runner has no amd64 emulator. For a release whose verified
`RELEASE-READY.json` lists both platforms, both running images must be
Linux arm64. The Rust daemon must match the marker's index digest.
PostgreSQL must match the marker's digest too, or be the local build that
the installers of release 0.35.0 and earlier make. The job checks its OS
release, libc, ICU and PostgreSQL major against the release baseline.

After the first session the job runs `update --daemon-only --reinstall`
at the same version. It checks the backup dump and requires a new
PostgreSQL container where the installer had built one, and the same
container where it already ran the release's image. Both running images must now match the repository
digests in the marker and serve an authenticated read through the daemon.
The job uses that stack for ordinary use, failure and retry, and bank
recovery. A missing or mismatched image fails the stock check.

Without a verified two-platform marker, only the original clean install
and upgrade witnesses run. The upgrade starts with the stock v0.24.0
Python install. Neither a checkout build nor the Mac test peer establishes
that Docker Desktop selected a native release image on Apple silicon.

The Mac receipts record GUI launchd availability. The published native
update scheduler supports Linux and Windows. [GitHub runner
specifications](https://docs.github.com/en/actions/reference/runners/github-hosted-runners#standard-github-hosted-runners-for-public-repositories)

## What can pass

Clean install can pass on both Mac columns. Upgrade and rollback can pass on
Apple silicon. After the hand-off it runs the native installer twice with the
inputs of the legacy install. The first run may change only the Codex settings
the harness expects for that starting release, each the expected way. For
v0.23.1 and v0.24.0 that is the `memory_message` approval those installers
lost, added as `"approve"` ([issue
#1903](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/1903)). A
candidate that carries the fix for [issue
#1908](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/1908) must keep
the token-file setting on Codex's own token copy; a candidate up to v0.25.1
predates it and re-points that setting once. The second run must leave
every fingerprinted file byte-identical and print the installer's "nothing
changed" line. On Intel the upgrade cannot start: the v0.23.1 Python client
it upgrades from no longer installs there, because one of its dependencies
has no Intel macOS build. The legacy clients install with the job's Python
3.12, which those releases supported. The other rows record their observed steps
and stay pending, each with one sentence naming what is missing:

- Ordinary use needs an observed board registration and wake step, which
  the harness does not yet record.
- Failure and retry needs the launch and interruption fault probes, which
  the harness does not yet inject.
- Bank recovery on the stock ARM stack exercises backup and restore.
  Move and legacy import-state observations are still missing. The Mac
  test peer can exercise backup only because restore needs a Docker bank.

For releases affected by the fresh-bank pairing bug, the harness makes an
MCP board update through the installed shim and waits for the bank fingerprint
before issuing a disposable invite. [Pairing issue
#1864](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/1864)

## Reading the results

The summary opens with a verdict. It reads "pass" only when every selected
cell passed. Otherwise it reads "no pass", with separate counts of passes,
fails, cells that cannot run and missing receipts. A green job with pending
cells is still "no pass". Below the table, each cell without a pass has its
one-sentence reason.

Under the verdict the summary names the client the run asked for. A
clean-install cell also names the client the install left in the home:
`client native` when it is the release's verified native client, `client
other` when a launcher is installed but is not that client (a Python client
or another runtime), and `client none` when no launcher is installed. That
is read from the home, never from what the installer printed.

Download an `acceptance-<platform>` artifact for the receipts. Each one has
the fixed command labels, observed exit codes, deciding assertions, daemon
kind and engine, and the requested client as `client_engine_requested`. The
clean-install receipt, the Linux `default-install.json` and the Mac
`peer-setup.json` owner install also carry `client_engine`: the requested
client, whether `PSEUDOLIFE_SHIM_ENGINE` was set, the installer's own lines
about its choice in fixed words (the native client announced; an older
candidate's fallback to the Python client or recorded Python choice), and
that installed client.
`peer-setup.json` records every setup step and the free disk around the
build. A failed setup or product step also keeps a `failure`
entry with its step, exit status, error class and its last output lines.
Those lines pass through `ops/acceptance/sanitize.py` first. That removes every
token, password and pairing code the job generated, URL credentials and
query strings, private keys, secret-shaped values, user names in home paths,
host names and non-loopback addresses. Raw output never reaches a receipt
or the job log unfiltered.

The `ledger/` folder contains version 1 records for the selected column.
These records are for the [installed acceptance
ledger](../../ops/acceptance/README.md#ledger), which describes how to record
them against the release commit and manifest. The adjacent receipts retain
partial observations when a ledger row needs more evidence.

The workflow records the daemon kind and engine on observed rows. It does not
count a pass with a source-built or checkout-built peer as a pass against the
published daemon.
The Linux x64 and Windows x64 columns come from their separate disposable-host
runs.
