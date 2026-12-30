# Native client runtimes

The native runtime installer installs a new Rust CLI beside existing runtimes and
selects it for the next session. The installers selected it by default from
0.26.0 and now install nothing else (the Python client is retired); it does
not change the daemon engine default, and it leaves existing Python runtimes
on disk.

[The move to Rust](python-retirement.md) records how the Python engine was
retired, the constraints it leaves behind and what is still unproved, including
the installed acceptance checks.

## Checkout update wrappers

`ops/update.sh` and `ops/update.ps1` always run the installed native client's
`pseudolife-mcp update --checkout <repo>` and map the checkout update flags
onto it, preserving its exit status. `ops/update.py`, the Python updater, is
deleted; `--native` / `-Native` are accepted and change nothing, and
`PSEUDOLIFE_NATIVE_UPDATE` is not read.

Native path resolution uses `PSEUDOLIFE_NATIVE_CLI`, then
`PSEUDOLIFE_SHIM_LAUNCHER`, then the platform's stable launcher path below.
The wrapper runs that client only after it answers `update
--native-capability` with exactly `pseudolife-mcp native-update-v1`. A
missing client, or one that does not answer so (a legacy Python launcher
or an unrelated executable), is refused with exit 1,
naming `ops/install.sh` (`ops\install.ps1`) or `PSEUDOLIFE_NATIVE_CLI`. This
capability check distinguishes compatible installed launchers; it is not an
executable signature or a new trust boundary for user-supplied paths.
Wrapper argument and runtime refusals leave `ops/.env` unchanged; Bash
normalizes its line endings only after the client answered.

`pseudolife-mcp update --python-runtime`, which asked for the Python updater,
is refused (exit 2) before anything runs. The separate `--engine` option
selects the Docker daemon.

## Layout and completion

The stable command remains:

- POSIX: `$XDG_DATA_HOME/pseudolife-mcp/bin/pseudolife-mcp`, defaulting to
  `~/.local/share/pseudolife-mcp/bin/pseudolife-mcp`.
- Windows: `%LOCALAPPDATA%\pseudolife-mcp\bin\pseudolife-mcp.exe`.

Its sibling `runtimes` directory holds six-digit sequence directories,
preserving the existing `000001` ordering. Native binaries live directly in
the numbered directory, with the root binary name `pseudolife-mcp` or
`pseudolife-mcp.exe`; they do not use a virtualenv's `bin` or `Scripts` directory.
Sequence allocation counts incomplete and legacy directories too, so no prior
install is reused or overwritten.

Each native directory contains `runtime.json`, published last. Usage locks live
beside the directories as `.in-use-000001.lock`, allowing Windows to quarantine
a directory while retaining its exclusive lock. These small lock files are
retained after pruning. The marker has these fields:

| Field | Contract |
| --- | --- |
| `format`, `kind` | `1`, `"native"` |
| `version` | Release version without `v` |
| `installed_at` | UTC timestamp |
| `source` | Pinned release requirement or checkout path |
| `source_commit` | Checkout commit, otherwise null |
| `target` | One of the five R3 Rust target triples |
| `binary` | Exact platform binary basename |
| `binary_sha256` | Lowercase SHA-256 of the installed executable |
| `archive_sha256` | Verified release archive SHA-256, null for checkout builds |

Markers are owner-only files, read using the existing credential/state security
boundary. A native selector rejects redirected paths, malformed markers,
unexpected fields, wrong targets, missing executables, checksum mismatches and
non-executable POSIX files. It verifies candidates newest first and chooses the
first valid native sequence, without hashing older retained binaries on launch.
Legacy Python markers and incomplete or forged records never enter that set.
Verification checks consistency and ownership; it is not a release signature
or protection against a malicious process already acting as the installing user.

Both `PSEUDOLIFE_SHIM_RUNTIMES` and `PSEUDOLIFE_SHIM_LAUNCHER` must be supplied
together when overriding the layout. They must be absolute paths, and the
launcher must use the platform's executable suffix. Custom layouts do not
change PATH or create a user-bin link unless `PSEUDOLIFE_SHIM_USER_BIN` is set
on POSIX. All fixture homes use these overrides.

## Selection, activation and lifetime

The launcher is a copy of the native executable. `runtime::maybe_launch` runs
before normal CLI dispatch. At the stable launcher path it verifies/selects a
runtime and passes through every argument, the environment, working directory
and standard streams. A runtime path pins itself and proceeds with ordinary
dispatch; selection uses executable paths, not an environment flag that could
cause recursive launches or bypass verification.

POSIX uses `exec`, retaining signal delivery, exit status and terminal ownership.
The usage-lock descriptor survives this one exec; the runtime acquires its own
pin and marks the verified inherited descriptor close-on-exec before dispatch,
so detached children cannot retain an old session's pin.
Windows starts the child suspended, assigns its job before execution, and uses
kill-on-close ownership.
Explicitly detached daemon and updater launches can break away from that job;
ordinary child processes remain owned by it. The launcher waits for the child and preserves its Windows process exit code;
console cancellation reaches the child rather than abandoning it. Per-runtime
shared usage locks remain held for the native child's lifetime.

Release installation downloads the platform release archive and `SHA256SUMS` over
HTTPS from the GitHub release `v<version>`, or from the directory URL in
`PSEUDOLIFE_NATIVE_ARCHIVE_URL` (`http://` or `https://` with a host and no credentials,
query or fragment; any other value refuses before downloading, and every later download
or checksum error names the variable). Its `SHA256SUMS` comes from the same
directory, so the check proves integrity, not origin: use `http://` only on
loopback or a trusted network. The checksum must name the exact versioned asset once, using lowercase
hex and two spaces. Downloads and decompressed data are bounded. Archives may
contain exactly one regular root binary; links, traversal, additional files,
special entries and oversized payloads are refused. A checkout install builds
the Rust CLI using Cargo in its own temporary target directory, then installs
the artifact without executing Python, pip or pipx.

Installation holds `.native-update.lock`, reserves a fresh sequence, writes and
syncs the executable, activates the stable launcher, then atomically publishes
the marker. Windows renames the old stable executable aside rather than
overwriting a running image. If activation fails, its rollback guard restores
the previous launcher by atomic rename and the new sequence is removed. A
successful activation deletes its displaced launcher copy when the OS permits
it; a locked legacy image or failed rollback retains `*.old-native-*` for
recovery. Activation also invalidates the sibling Python launcher `.json` cache
record, restoring it only if the original launcher is restored on rollback.
Python's compatibility updater retains native and unreadable runtime directories
and allocates subsequent venv sequences beside them; it never selects native
markers as Python environments.

The frozen Python client's `ensure_launcher`, runtime installation and
`client_updates.update_shim` preserve an active native launcher by default,
including unattended calls. A compatibility update can install a newer Python
venv without activating it. Only that Python code selects the Python runtime,
with `PSEUDOLIFE_SHIM_ENGINE=python`: the Python client's own `update` (its
checkout runner, `ops/update_clients.py`, was deleted with the package on
3 December 2026). The installers refuse the variable,
and `ops/shim_runtime.py`, which also took it, is deleted. The
update command's `--engine` option selects the Docker daemon. `ensure_launcher` returns `kept`
when preserving the launcher, alongside its existing `written`, `replaced` and
`current` results. It emits one stderr notice when keeping or explicitly
replacing a native or unverified launcher. Its `current_runtime` helper reports the
newest complete Python candidate, which can
remain inactive while the stable launcher is native.

Detection reads executable bytes without starting either runtime. POSIX ELF
and Mach-O signatures identify native launchers. On Windows, MZ alone is
ambiguous: Python recognizes its stored distlib `__main__.py` selector rather
than trusting a stale adjacent cache record. Unknown or malformed launchers
are retained unless Python is explicitly selected; unreadable launchers are
retained even with that selection. Native runtime directories and
`*.old-native-*` recovery copies are preserved during Python pruning.

An empty numbered directory is also retained: the native installer reserves
its sequence before writing an executable or marker, so age alone cannot
identify it as an abandoned Python install. Only unfinished directories with
Python venv structure are eligible for Python's age-based cleanup.

## Pruning and client state

Pruning considers only verified native directories. It retains the newest,
the updater's own runtime, process-held runtimes, registered paths and saved
tunnel snapshot dependencies. It also checks the native usage lock before
quarantining an old directory. Unknown registration or tunnel evidence removes
nothing. A process whose image cannot be read does not veto pruning when the
exclusive runtime usage lock can be acquired, since a native runtime started
from its own directory holds the shared side of that lock: on Windows a
process that refuses `OpenProcess`, on Linux one whose `exe` link refuses this
account (a non-dumpable process), on macOS one that `ps` names without a path.
On Windows a readable image that is not an absolute path, and on macOS a
pathless name that is the runtime's own file name, remove nothing. A readable
process referencing a runtime still retains it. Legacy Python runtimes, incomplete
directories and malformed markers are always retained for explicit recovery.

Registration migration backs up each changed file privately, preserves unrelated
entries and credentials, follows a dotfile symlink to its target, retains POSIX
permission bits and validates Windows ownership, accepting normal inherited
SYSTEM/Administrators access while rejecting other users' write access. A concurrent change detected
before publication is left in place. Publication
preserves the actual displaced file in an owner-only recovery directory, using
atomic file exchange on POSIX and `ReplaceFileW` with a backup on Windows.
Windows stages replacements through a private sibling link so inherited
permissions are resolved beside the target, then removes the redundant link.
If the displaced file differs from the observed input, the updater reports the
conflict and recovery location; it never rolls back over another writer. Cleanup
retains the three newest verified successful backups for each exact target.
Conflicted, unreadable, changed and unrecognized recovery evidence is retained;
failed cleanup may leave a `.client-native-pruning-*` quarantine directory. An
incomplete registration migration retains all runtimes. The only migrated
arguments are
the leading `-m pseudolife_memory[.cli]` pair; mode arguments remain. Native
updates inspect legacy venv distribution metadata without running an
interpreter. Editable, spawning and unverified installs remain in place.

## Integration API

Export `pub mod runtime;` from the shim library. Call
`pseudolife_stdio::runtime::maybe_launch()` at the beginning of `main`, before
episode hooks or any other early dispatch, returning its `Some(u8)` as an exit
code. The Windows launcher preserves wider native exit codes internally.

```rust,ignore
runtime::maybe_launch() -> Option<u8>
runtime::run(args: Vec<OsString>) -> u8
runtime::default_layout() -> Result<Layout, String>
runtime::current_runtime(layout: &Layout) -> Option<Runtime>
runtime::running_runtime(layout: &Layout) -> Option<Runtime>
runtime::update_shim(source: &str, repo: Option<&Path>, reinstall: bool) -> Value

```

`Layout` exposes `root`, `launcher`, `user_bin: Option<PathBuf>` and
`user_path: bool`. `Runtime` exposes `path`, `sequence`, `version`, `source`,
`source_commit`, `marker`, `executable()` and `name()`. These are the lifecycle
and installer seams; they require no dispatch changes inside their consumers.

Installers can hold `runtime::UpdateLock::acquire(&layout)` while calling
`install_archive(&layout, version, source, archive_bytes, sha256sums_text)` or
`install_binary(&layout, version, source, source_commit, binary_path)` and then
migrating its registrations. Low-level install and prune functions require the
caller to retain that guard. `install_binary` is for trusted checkout artifacts;
release consumers must use `install_archive` for archive checksum verification.

The installer-facing command is:

```text
pseudolife-mcp runtime install --archive <archive> --sha256sums <SUMS-file> --version <version> [--json]
```

`runtime::run` receives arguments after `runtime`; the CLI dispatches this mode
directly. It takes the same update lock and calls `install_archive`. The
archive and SUMS files are retained for installer retry/recovery. An installer
rerun reuses the newest verified runtime when its version, release source and
archive checksum match exactly; it repairs the launcher if needed.
The low-level installer still allocates a fresh sequence for explicit updater
reinstallation. There is no
`--binary` release bypass. A successful JSON report has `state: "installed"`,
`runtime`, `version` and `launcher`; installation failures return a
`state: "failed"` report and exit 1. Invalid/missing/repeated options exit 2
before filesystem mutation. Setup owns the subsequent registration step:

```text
pseudolife-mcp installer migrate-registrations [--client <name>]... [--installer sh|ps1] [--daemon-url U] [--token-file T] [--json]
```

It refuses (exit 1, nothing changed) until a verified native runtime and the
stable launcher exist, holds the update lock, and moves `managed` and `legacy`
registrations (pipx, `pip --user`, a Python runtime venv) with `migrate`
above; one that names a numbered runtime directly moves also when that runtime
is no longer on disk. `editable`, `spawning` and unrecognised registrations are
reported and left alone. Any other one whose `pseudolife-mcp` is no longer on
disk is left alone as `gone`. For the bank of the installer's run the report
gives the two commands that replace it (`--installer`, `--daemon-url` and
`--token-file` say how that installer runs), if Docker publishes this
computer's bank at that address; for any other address it gives the path to set
as `command`, because the installer could refuse the second command after the
first has removed the entry. Numbered directories holding a
Python venv are named as the old client left on disk. A rerun that changes
nothing prints one line.

## Installers

`ops/install.sh` and `ops/install.ps1` install only the native client: unset
or with `PSEUDOLIFE_SHIM_ENGINE=native`. The Python client is retired, so
`PSEUDOLIFE_SHIM_ENGINE=python` is refused with exit 2, and any other value
too. A Python choice an earlier install recorded in
`~/.pseudolife-mcp/client-engine` (on Windows under `USERPROFILE`, where
Python's `Path.home()` looks too; it counts when its text, trimmed at both
ends, is exactly `python`) is refused with exit 1 unless
`PSEUDOLIFE_SHIM_ENGINE=native` is set; that run moves the machine and the
native installer removes the record. Each refusal comes before anything
changes.

Every case the native client cannot serve is a refusal that keeps its cause
and fix: no target for the platform, a release whose `SHA256SUMS` is not
published or names no archive for the target, a client that does not run
there (including the missing Visual C++ runtime on Windows), a release older
than the installer's protocol, and the tunnel check's exit 3. Before the
host changes, the refusal says nothing changed (or names the download it
keeps); after the first host change, `native_refuse` (`Stop-NativeInstall`)
says the install stopped part way and that a rerun finishes once the cause
is fixed. There is no hand-back to the Python client.

For the native client, the wrappers hand their arguments to
`ops/install-native.sh` / `ops/install-native.ps1`, which install the client
from the release their checkout names (the `[package]` version in
`rust/shim/Cargo.toml`) in their
native-client block, before anything on the host changes: they download that version's
`SHA256SUMS` and the archive for the host target into
`~/.pseudolife-mcp/downloads/<version>/` (kept for a rerun), refuse unless
the sums name it exactly once and its digest matches, extract the one
binary into a private temporary directory, run its `version` command, and
ask it `installer --capability`, each with a deadline (30 s;
`PSEUDOLIFE_NATIVE_PROBE_SECONDS` sets a whole number of seconds from 1 to
99999, read as decimal, and a value it cannot use is named and 30 kept), so a
client that hangs is refused rather than stalling an unattended run. It must answer exactly `pseudolife-mcp
installer-protocol <N>` with N at least the installer's level
(`NATIVE_INSTALLER_PROTOCOL`, the binary's `INSTALLER_PROTOCOL`), because the
installer runs that release's `installer` steps. A release older than the
installer (0.24.0 answers with a usage error; a clone of master ahead of the
newest release is the usual case) is refused, naming the command that checks
out the newest release tag. An
interactive first install stages, verifies and probes the release before its
first question, so a refusal costs no answers; an unattended one stages after
the flag checks. Any failure refuses with its cause and fix; a refusal after
the download names what it keeps for a rerun (the download, or only
`SHA256SUMS`), and nothing else changed. A `SHA256SUMS` the server does not
have (404) and one it could not serve (another HTTP status, with the status)
are told apart, and the shell installer also tells a file it could not write
(curl's write error) and a missing curl from a network failure. The staged
copy is removed however the run ends, also when the PowerShell installer
returns to an open pwsh session, and once the client is installed no later
question stages the release again. There is no
fallback to a Python client. The shim step then runs that staged binary's
`runtime install` with the verified files and registers every client
against the stable launcher; `installer migrate-registrations --client X`
moves a client's pipx, `pip --user` or Python runtime registration, and
`installer expose` adds the POSIX user-bin link. On Windows the launcher's
directory goes first on the user PATH (`ops/add-user-path.ps1`), from the
PowerShell installer and from the shell one under Git Bash alike.
`PSEUDOLIFE_NATIVE_ARCHIVE_URL` (also a local directory, for the installers
only) and `PSEUDOLIFE_NATIVE_TARGET` (one of the five targets) override the
download and the detected target. A rerun whose launcher already matches
says nothing changed.

A contributor who wants the native installer from a checkout no release
carries yet serves it archives built from that checkout: build the client
(`cargo build --release --locked -p pseudolife-stdio` in `rust/`), package it
(`python rust/ci/release_assets.py package --target <target> --binary
<the built pseudolife-stdio> --out <dir>`), write its `SHA256SUMS` (one line
per archive: the lowercase hex digest, two spaces or a space and an asterisk,
then the name, with LF line endings), and run the installer with
`PSEUDOLIFE_SHIM_ENGINE=native PSEUDOLIFE_NATIVE_ARCHIVE_URL=<dir>`. The
version in the archive's name is the checkout's `rust/shim/Cargo.toml` version.

- **Linux, and Git Bash on Windows:** `(cd <dir> && sha256sum
  pseudolife-mcp-*.tar.gz pseudolife-mcp-*.zip 2>/dev/null > SHA256SUMS)`.
  Git Bash's `sha256sum` writes the binary-mode form (`<digest> *<name>`),
  which the installers accept as well.
- **macOS:** `(cd <dir> && shasum -a 256 pseudolife-mcp-*.tar.gz > SHA256SUMS)`.
- **PowerShell:** set the two variables with `$env:PSEUDOLIFE_SHIM_ENGINE =
  'native'` and `$env:PSEUDOLIFE_NATIVE_ARCHIVE_URL = '<dir>'` before
  `ops\install.ps1`, and clear them after with `Remove-Item
  Env:PSEUDOLIFE_SHIM_ENGINE, Env:PSEUDOLIFE_NATIVE_ARCHIVE_URL`, since they
  stay set in that session.

## Recovery and validation

A failed download or checksum leaves the old launcher and runtime active. A
failed registration write retains its private recovery directory and any newer
concurrent content, including the actual displaced file when publication raced
a writer. Review the reported recovery location before retrying. If the stable
executable is locked during activation, release the lock
or retry after the scanner exits; running sessions need not be closed. If an
OS error also blocks rollback, preserve the `*.old-native-*` file and rerun
native setup from a separate CLI artifact; it reconstructs the stable path
from the selected complete runtime. Never repair by deleting runtime markers,
credentials, registrations or tunnel evidence.

The source includes isolated unit tests under `runtime::tests`, plus the
`native_runtime_installed` integration test. The integration test runs a production launcher in an empty PATH and
exercises two installed native sessions while updating side by side, Unicode
stdio and exit propagation. Build/execution evidence must be recorded separately;
formatting success does not prove these tests have run.

CI prepares a real client for the installers' Python tests:
`PSEUDOLIFE_NATIVE_TEST_BINARY` names a native `pseudolife-stdio` built from
the same commit, and `PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED=1` asks a test
that needs it to fail instead of skip. CI's Python lanes that run installer
tests (`test`, `test-lite-windows`, `test-lite-macos`, the Windows nightly)
build one before their tests, smoke-run its `version` and set both
(`tests/test_ci_native_client.py` pins it, and runs the binary in the `test`
lane); on macOS that smoke run is the native client's only CI execution.
The installer tests read it (`tests/native_client_stub.py`,
`tests/test_installer_native_client.py`,
`tests/test_installer_native_client_ps.py`) and use their stand-in or skip
without it. Locally, `PSEUDOLIFE_SUITE_NATIVE_CLIENT=1` makes the suite
launchers (`ops/wsl-suite.ps1`, `ops/wsl-suite.sh`, `ops/remote-suite.ps1`)
build the client as the `test` lane does (`--locked`, the dev profile, in
WSL or on the Linux box) and set both variables. `ops/remote-suite.ps1`
turns it on by itself for an integration batch's gate
(`docs/dev/merge-batches.md` "Validating it"), and every run says
`wsl-suite: real client: yes|no` before pytest starts. It
is Linux only: the macOS and Windows lanes' runs of these tests have no
local equivalent. For a single test file, set both variables to a `cargo
build -p pseudolife-stdio` output.
