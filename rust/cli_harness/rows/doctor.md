# CLI-DOCTOR contract (native `pseudolife-mcp doctor`)

Oracle: `pseudolife_memory/doctor_cli.py` and its helpers from the selected
oracle source. Legacy line numbers below refer to `35b8f5d2` unless named;
the Codex plugin runtime section describes the current helper contract.

## Canonical argv

Producers: README "pseudolife-mcp doctor", docs/guide/configuration.md
"Coordination diagnostic quickstart" (`doctor --host codex|claude-code`,
`--agent-state <file>`, `--disposable-proof`), docs/guide/providers.md,
ops/install.* ("run doctor from that command's environment").

Answered: `doctor`, with `--host codex|claude-code|claude-desktop|generic`,
`--timeout N` (finite positive seconds up to 4294967295, including exponent
notation) and `--agent-state FILE`, in any order. Options accept `--name=value`;
repeated options take the last value, and `-h`/`--help` prints local help.
An empty agent-state path, unknown or abbreviated option, missing value,
invalid host or unrepresentable duration is a usage error with its fix (exit 2).
Option diagnostics never repeat user-supplied values.
`--disposable-proof` without a nonempty `PSEUDOLIFE_TEST_DATABASE_URL`
keeps the existing refusal (:562-566, exit 2).

`--disposable-proof` with a nonempty explicit fixture DSN creates a new bank,
starts the native daemon on loopback, and drives the actual native adapter.
It requires a sibling or PATH-resolved `pseudolife-daemon` and the host's
provisioned default models. Missing prerequisites produce a repair instruction
before any database connection. It carries the resolved model directory and
`ORT_DYLIB_PATH` into an otherwise isolated child environment; it never
provisions models or reads saved client registrations. Empty runtime overrides
use ort's default library, daemon-relative paths keep executable-directory
precedence, and bare names retain the OS loader search. On Linux, that directory
belongs to the resolved executable, including when PATH discovery finds a
symlink. An existing caller-relative path with no daemon-relative match is made
absolute before the child changes its working directory. Windows drive-relative
paths are also resolved before the child loses the caller's drive context.
The daemon verifies model checksums before loading them.

The fixture DSN's resolved user and password are bound before changing its
database name or the child environment. URI query escaping is preserved.
CREATE and DROP have client deadlines as well as server statement limits,
so a lost reply reaches owned-bank cleanup or an explicit recovery report.
DROP retains Python's 300-second checkpoint allowance, with a 315-second
client deadline and a second connection attempt. `connect_timeout` and
`application_name` are preserved. TLS modes requiring encryption and explicit
certificate options are refused before CREATE because the sibling daemon's
database transport cannot honor them end to end.
The proof recognizes libpq's `requiressl` alias and URI-only `ssl=true` in input
order, so required encryption receives the same TLS refusal as `sslmode=require`.
`requiressl=0` preserves `prefer`; unknown keyword `ssl` remains a parser error.
Queued adapter file writes are drained before removing the fixture directory;
if both bank and directory cleanup fail, the report names both resources.
Signal receivers remain installed through cleanup. A Windows job owns the
daemon tree; POSIX cleanup kills its process group before releasing the
leader's PID. Linux parent-death signaling also kills the direct daemon if
the CLI is forcibly terminated. Raw child diagnostics remain private: only
bounded classification into model, runtime or listener repair messages is
returned.

The proof checks enqueue, hint and ring signal, receive, explicit ack and an
empty mailbox after ack. It stops its owned child and removes its fixture
directory and database on success, failure, timeout or handled interruption.
The selected DSN supplies only the fixture server; its database is never reset.
The new database name derives from that database's namespace plus a UUID.
Host delivery and model acknowledgement stay explicitly unverified.

`test_doctor_proof.py` contains prerequisite checks and an opt-in live parity
cell (`PSEUDOLIFE_DOCTOR_LIVE_PROOF=1`, `PSEUDOLIFE_PROOF_CANDIDATE`, explicit
`PSEUDOLIFE_TEST_DATABASE_URL` with an `r2_` database name, and the native model
and ONNX Runtime environment). It invokes the Python doctor entry point and
native CLI, validates both proofs, and compares their complete reports after
checking and substituting UUIDs and the instrument name. The Python oracle's
bank context uses the test host's `r2_` namespace; its schema, API, adapter and
proof stay unchanged. The transport substitution is
`disposable_asgi_actual_adapter` versus `disposable_http_actual_adapter`.
Neither arm claims real host or model delivery. This cell is live acceptance,
not a replayable golden; ordinary refusal cells remain in the doctor row.
The POSIX interruption cell starts a sleeping fixture executable after bank
creation, sends SIGTERM to the owned CLI, and checks its child, files and bank
are gone. Database-admission cases also compare the oracle's error bytes.
Loopback PostgreSQL wire cases lose CREATE/DROP replies and check bounded
exit and recovery; the live proof also covers environment and password-file
authentication (password-file isolation is POSIX-only). At `9a2a2ee2`, the
production code passed 14 Linux proof cases and nine Windows admission/wire
cases, with zero owned banks left on Linux. The seven private cleanup and
authentication tests also compile into `cli_doctor_proof_contract` for hosted
stress. The test helper accepts `PSEUDOLIFE_RUST_BINARY`, as supplied by the
stress runner. Hosted stress remains pending.

No input defers the command. A saved `--agent-state` with the proof is a usage
error and does not read that file. Non-Unicode proof DSNs receive a named
refusal. Runtime construction failures receive a report with the OS error kind.

Local reads report the setting or check, cause and fix without parser excerpts
or secret values. JSON uses native finite-number/Unicode syntax, arbitrary-size
integers and a 256-level nesting bound. Invalid TOML, unsupported setting types,
non-Unicode environment values, invalid PATHEXT and filesystem failures are
findings; the other checks still run. Windows path prefixes and drive-relative
paths use native path handling. Non-Unicode saved-state paths use the OS path.
Codex home and executable settings expand `~/` using the configured home;
named-user forms such as `~other/` receive an absolute-path repair instruction.
Plugin hook verification uses a shared verifier that does not expand
`CODEX_HOME`; when a plugin is found through a tilde path, doctor reports
that limitation and asks for the expanded absolute directory. It does not
misreport the plugin as absent. A malformed Claude registration is reported
while credential discovery continues with the independent Codex registration.
Missing registration files are distinct from unreadable or non-UTF-8 files.
Each unreadable file is named with a repair; a bad Claude settings file keeps
known registration evidence and Git Bash's environment/default/PATH checks.
All native client JSON/TOML readers accept one UTF-8 byte-order mark, including
both credential discovery and wake checks. Console uses the same independent
credential search but keeps its existing interface without per-file findings;
doctor is the diagnostic that reports those findings.

Saved-state parent components and trusted directory links are supported.
A leaf link or an unsafe private file is reported with a remedy; the file is
never changed. Missing, malformed, oversized or unreadable saved state is named
even when the board is offline. A malformed Codex saved connection suppresses
network checks and is reported while local checks run; an explicit daemon URL
remains a legitimate way to select the intended connection.

Duplicate/non-ASCII board headers, unsupported response encodings, wrong
maintainer field types, incomplete refusals and unsupported health redirects
are named findings. Error strings omit response contents; URLs with userinfo,
queries or fragments are redacted. Tunnel and autostart check semantics are unchanged.
HTTP error pages name the endpoint/status and daemon-side repair; a proxy's
non-JSON health error is availability evidence. A valid degraded health object
remains readable on HTTP 503. Native identity and credential-source paths,
including credential recovery text, use the same safe path display as launcher
paths. Disposable-proof cleanup receipts also redact credential-bearing paths.

The removed `doctor-agent-path-unnormalized` source mutant is replaced by
`native_agent_json_cells_and_private_path_near_misses`; the removed Windows
`doctor-pathlib-keeps-dot-parts` mutant is replaced by
`review_round2_leading_dot_is_normalized` and `pathlib_strings`; the leading-dot
test is also run against removal of the CurDir filter. The obsolete
`doctor-toml-bom-accepted` mutant is replaced by
`review_round2_utf8_bom_credentials_and_wake_agree`. The maintainer-skip mutant
uses the diagnostic error type. The obsolete platform exclusion and now-empty
`doctor-4` weekly shard are removed.

## Disposable-proof differences from Python

- The native proof admits one explicit TCP host and the `host`, `port`, `user`,
  `password`, `dbname`, `sslmode`, `connect_timeout` and `application_name`
  connection options. Hostless or socket connections and other options such as
  `service`, `options` or `target_session_attrs` return
  `NativeProofDsnUnsupported` before opening a connection, with the admitted
  domain in the recovery text. Python's libpq accepts those forms. Malformed
  DSN syntax and unknown keywords remain `ProgrammingError`; required TLS and explicit certificate
  settings retain their separate `NativeProofTlsUnsupported` refusal. Encoded
  URI option keys are resolved before constructing the isolated child's DSN.
- Native `TimeoutError` reports an operation-specific recovery instruction;
  Python uses the generic fixture-server and CREATE/DROP-permission recovery.
- A handled interrupt returns JSON `KeyboardInterrupt` with exit 1 after owned
  cleanup. Python instead unwinds with a traceback or terminates by the signal.
- Unsupported ambient `PG*` connection controls return
  `PostgresEnvironmentUnsupported`. Psycopg honors those environment controls;
  the native proof requires its admitted connection authority explicitly.
  The supported password and password-file resolution remains unchanged.

Server CREATE rejections preserve psycopg's SQLSTATE class names, including
`InsufficientPrivilege` (42501) and `QueryCanceled` (57014), without returning
raw server diagnostics. Loopback wire fixtures cover both rejections and assert
that a rejected CREATE does not cause DROP. Opt-in Linux tests run the actual
native daemon with a real ONNX library and provisioned CPU models. They require
a complete hint/ring proof and fixture cleanup for empty, daemon-relative,
bare, caller-relative and absolute runtime overrides; a conflicting file in
the caller directory also checks daemon-relative precedence. Symlink cases load
a caller-relative library beside a PATH link in the caller's working directory,
and verify that the resolved daemon's library wins over an invalid caller-relative
file. A library beside a link elsewhere is not a Linux loader search location.
These load tests
require `PSEUDOLIFE_DOCTOR_LIVE_PROOF=1`, an explicit `r2_*` fixture DSN,
`ORT_DYLIB_PATH` naming the source library, and the provisioned model directory.
The ordinary `cli_doctor_proof_contract` target also starts a native fixture
child through the real proof launcher and records its received override and
readable file bytes after environment clearing and the directory change. It
covers unset, empty, bare, caller-relative and absolute inputs on both platforms,
plus Windows drive-relative inputs, without a database, models or a compiler
on the runner. This child wiring contract does not claim actual ORT loading;
real-library loading on Windows is not covered by the Linux matrix.
A Linux unit regression also checks both symlink lookup branches in ordinary
CI, without changing the test process's working directory. macOS retains its
prior executable-directory lookup; this follow-up does not claim macOS testing.

## Exact contract items

| Item | Oracle |
|---|---|
| Report key order and insertion semantics (`ok` first, later `ok`/`recovery` reassignments keep position, late `error` appended) | :579-682 |
| `json.dumps(report, indent=2)` + newline (ensure_ascii, `": "`, CRLF on Windows text stdout); exit 0 iff `ok` | :681-682 |
| Credential borrowing: shell token or token-file presence = `environment`; else Claude Code `.claude.json` (`CLAUDE_CONFIG_DIR` or home, utf-8-sig) then Codex `config.toml` (`CODEX_HOME` or `~/.codex`) `mcp_servers.pseudolife-memory.env`; URL only when the shell has none; a block for another address than the shell names is left out and named in `saved_login` (a Codex block without an address is for the default one unless `env_vars` forwards it, a Claude Code block for the shell's); label `"<client> registration (<pathlib str>)"` | :144-185, :586-590 |
| Board line: no token = `missing_bearer`; `GET /api/hook/coordination-start` with `Bearer`, no redirects; HTTP error states 401/404-405/other; `X-PL-Board` on / served body / `reason=` table / unrecognized / unsupported | board_status.py:46-73, :340-354 |
| Maintainer passkeys only when the board is on; `GET /api/maintainer`; 200 on-line with active-key count, 404/405, 409 unset/invalid(+recovery)/older, other `HTTP n code`; not-checked when the board is off | :380-443, :594-596 |
| Git Bash (Windows only): settings env block over process env, `CLAUDE_CODE_GIT_BASH_PATH` name check, default install dirs, `git` on PATH two levels up; `bash` on PATH and WSL-launcher test; both recovery texts | :26-101, :598-599 |
| `GET /health` (redirects followed by `Location`, else `URI`; where urllib's redirect handler raises HTTPError instead, with no target, a scheme other than http/https/ftp or past its repeat limits, the 3xx body is parsed as `e.read()` is; an error status's JSON body counts); `daemon_status` (`unreachable` for none or `{}`); `BearerRejected` / `DaemonUnavailable` / `BearerMissing` and their recovery text | shim.py:436-451, :600-614 |
| `daemon_version` (`or "unknown"`), `codex_hooks` (`bundle-present`, `not-configured`, `unknown` without digest, `unknown (UnicodeDecodeError)`) | :615-617, client_updates.py:1528-1592 |
| Handshake: own shim with `PSEUDOLIFE_MCP_NO_SPAWN=1`, `PSEUDOLIFE_AGENT_COORDINATION=0`, the overridden environment; SDK initialize, `tools/list` (one page); `instructions_present`, `tool_count`, `tools_missing_annotations`, `coordination_tools_present`; `ok` rule and recovery; version mismatch rule and recovery text; `TimeoutError` (whole handshake incl. shutdown under `--timeout`) and `ExceptionGroup` (anything raised inside the client) with their recovery text | :104-125, :618-646 |
| Wake report: Claude Code Stop hook (registration substring, installed_plugins, settings env block over process env, enabledPlugins false), Codex doorbell (TOML env table, `env_vars` forwarding, writer, bearer, CLI lookup), `_wake_state` texts, caps filter (known keys, JSON integers >= 0, daemon order) | :197-324, codex_doorbell.py:125-172 |
| `--agent-state`: probed only when the host is not claude-desktop and the board is on; `exists()`, `read_legacy` (no symlinked ancestor, `open_private` owner-only regular file, 16384-character text read, object with `bank_url` == daemon URL and non-empty `agent_id`/`credential`), missing bearer; for a version-2 record first `POST /api/coordination/context` `{read_only: true}` (no mailbox: the daemons refuse another principal's mailbox before answering), its 200 field check and binding (`bank_identity_mismatch` for another bank, `principal_changed` for another principal on the same bank), then `{agent_id, nonce, read_only: true}`, each with the bearer, no redirects, no proxies; 200 field check, a binding that moved between the reads, version not None/2, HMAC-SHA256 nonce proof over Python's ASCII compact JSON, non-ASCII proof; 401, 404/405, 400/403 error-code map, >=500, other statuses; transport errors; `ok` false unless authenticated | :446-503, :648-653, :658-659, coordination_identity.py:95-118, private_state.py:36-75 |
| Coordination snapshot fields, order and `next` texts (registration-dependent branches included) | :505-541, :654-657 |
| GitBashMissing and MaintainerPasskeysInvalid finalization; natively, a missing Git Bash fails only where Claude Code has the plugin installed (`git_bash_required`, #1865) | :660-674 |
| `path_resolution`: CPython 3.11 `shutil.which("pseudolife-mcp")` (cwd first and PATHEXT on Windows), launcher from `PSEUDOLIFE_SHIM_RUNTIMES`/`_LAUNCHER` or the default layout, realpath/normcase comparison, warning text | :690-707, runtimes.py:127-154 |
| Request bytes per probe, every header field compared: the GETs carry urllib's fields exactly (`Host` as written, `User-Agent: Python-urllib/3.11`, `Accept-Encoding: identity`, `Connection: close`, an optional `Authorization`, no `Accept`; sent through `cli::hook_http`, which also gives urllib's per-receive timeouts and redirect limits); the context POST carries httpx's (`Host`, `Accept: */*`, `Accept-Encoding: gzip, deflate`, `Connection: keep-alive`, `User-Agent: python-httpx/0.28.1`, `Authorization`, `Content-Type`/`Content-Length`) and its body (compact JSON, nonce tokenized) | board_status.py:51-55, :390-395, shim.py:438, :470-473 |
| Body reads stop where Python's do: board `read(65536)` on success and no read on an error status; maintainer `read(1 << 20)` / `exc.read(65536)`; health reads the whole body. A bounded `read(amt)` of a length-delimited body cut short returns what arrived, none included (`HTTPResponse.read`, http/client.py 3.11); reading to the end, or a chunked body, fails as `IncompleteRead` does. A failed board or maintainer success read is the probes' `except Exception` (unreachable); a failed health read is `None` | board_status.py:55, :393-397, shim.py:438-447 |
| The context POST's answer is decoded as httpx decodes it: `Content-Encoding` codings split on commas, `gzip` and `deflate` (zlib, else raw deflate) applied in reverse, `identity` and unknown codings left alone, a truncated stream yielding what decoded, a corrupt one `unavailable` (DecodingError) | httpx `_decoders.py` |
| The bearer is snapshotted afresh for the maintainer probe and the `--agent-state` check, as each builds a new provider; a failed re-read is `not checked - no usable credential or URL` / `unavailable` | :432-443, :648-653 |
| `json.loads` refusals Python makes and serde would not: integer literals over 4300 digits (CPython 3.11 `int_max_str_digits`), a leading U+FEFF; the context answer's RecursionError past nesting depth 978 (measured on CPython 3.11.9 against the oracle doctor) is `unavailable` | :476-503 |
| No incidental mutation in read-only diagnostics: the only file a run leaves is the handshake shim's own `~/.pseudolife-mcp/handshake-cache/<sha256(url)[:16]>.json` (CLI-SHIM's file, written by the Python shim too). Explicit disposable proof owns and removes a separate fixture bank and directory. | shim.py:708-725, coordination_proof.py |

## What an install set up and does not have (native only)

Findings the Python doctor did not have. Those in the second column make the
report not ok; an earlier `error` or `recovery` stays.

| Line | Not ok | Ok |
|---|---|---|
| `dreams` | `/health` says `extractor: stalled`, or it says `configured` without a stall and `GET /api/dream/status?extractor=check` answers `unreachable` or `none` (the mode allows only an extractor that is not set) | `none`, `disabled` on `/health`, a fallback that serves, a stall for a refused connection, a host that did not resolve or was not reached, or a sign-out, once the check answers `answers`, an answer the check cannot judge (`unclear`, named), an older daemon that does not answer the question |
| `claude_code_hooks` (only where Claude Code's own registration holds the server) | the plugin is listed and none of the folders it names is there | installed; the plugin switched off, `disableAllHooks` or a `CLAUDE.md` that names Pseudolife (`none, by choice`); no plugin and no Pseudolife hook in the settings (a note with the way on) |
| `codex_hooks` | an enabled server entry in `config.toml`, no bundle and no plugin, and either the recorded answer `yes` or hook entries that name only files in the bundle's folder, which is not there | hooks off under `[features]`, the recorded answer `no`, the note that `--codex-hooks skip` leaves (`pseudolife/hooks-skipped.json`, which `update` does not read) or an `AGENTS.md` that names Pseudolife (`none, by choice`); no hooks and no answer (a note with both ways on); hooks that await approval |

A file that cannot be read is no finding here; its own line names it. With no
other error, `error` is `SetupIncomplete` and `recovery` holds the steps. An
update that did not finish comes first: `error` is then `UpdateUnfinished`,
`unfinished_update` names its release and `recovery` is its next run, whatever
else is missing.

`antigravity` is a note that leaves `ok` alone: Google Antigravity is here, on
its own or through T3 Code, and has no Pseudolife entry.

`way_back` is a note of the same kind: the file with the commands that bring
the previous server back, while the release that they lead back from runs or
the server does not answer.

## Free items

- The interpreter identity values (declared substitution below).

## Harness rules and comparison scope

- Requests are compared in full except traffic positively tagged as the
  handshake shim's: `/mcp` (any method), `/api/episode/*`, and every
  `GET /health` after doctor's single one (doctor_cli.py probes health once,
  :601, before it starts the shim). That traffic is CLI-SHIM's contract and is
  summarized as one entry naming the JSON-RPC methods it proxied; any other
  request a doctor makes is compared request by request.
- `doctor-runtime-identity`: see below. Applied when the observation is
  taken (the row's `after` hook), where the launched target and the arm's
  files are known; a golden therefore carries tokens, never the recording
  host's interpreter or checkout paths.
- `doctor-context-nonce`: the context request's `uuid4().hex` nonce, only
  that span of that body.
- `python-proactor-self-pipe-abort` (oracle only): one exact block closing the
  Python side's stderr. CPython 3.11's ProactorEventLoop prints it when its
  self-pipe receive completes with WinError 995 during the handshake shim's
  teardown, which happened on a self-hosted Windows worker for
  `healthy-host-claude-code` (run 41210925170). The native CLI has no event
  loop to print it. Any other traceback, a second block, later output, or
  the block on the native side is still a diff.
- The handshake shim's cache file is compared byte for byte (the
  connect leaf's `cache.rs` writes `json.dumps`'s bytes: spaced separators,
  ASCII escapes, `url` first). Its content differs between runs only in the
  fixture URL, which the harness's daemon token replaces (exact URL forms).
  The earlier `shim-handshake-cache-semantic` rewrite, which compared it as
  parsed JSON, is gone (review of #678): mutants
  `doctor-cache-compact-separator`, `doctor-cache-url-last` and
  `doctor-cache-raw-utf8` (case `healthy-non-ascii-instructions`) escaped
  it and were then caught. Those automatic source-mutant checks were retired
  on 17 November 2026; the cache bytes remain compared by the harness.
- `shim-handshake-cache-name` (`rows/_handshake_cache.py`): the handshake
  shim names its cache `sha256(daemon url)[:16]`, and the fixture's port
  differs per run, so a golden and its replay name the same file apart.
  Only a cache file named by that hash of the observation's own fixture URL
  (recorded by the `after` hook) is renamed `<fixture-url-hash>.json`; the
  rule touches the name only, never the content.

## Declared substitutions and divergences

- `doctor-runtime-identity` (harness rule; substitution accepted, maintainer
  decision 2026-10-09): `interpreter`, `source` and `pseudolife-mcp`
  describe the running runtime. The oracle reports its Python interpreter,
  package directory and installed distribution version; the native doctor
  reports its own executable, the directory it resolves into and its Cargo
  version. Python's `mcp` key (its MCP SDK version) has no native
  counterpart and the native report omits it entirely, by the same decision:
  after cutover a placeholder such as `not installed` would read as a broken
  install. The rule binds each arm's report to the target the harness
  launched for it (`Case.during` records the executable): the candidate's
  `interpreter` must be an existing file resolving to the launched binary,
  its `source` the existing directory that binary resolves into, its
  version the Cargo version, and it must carry no `mcp` key; the oracle's
  `interpreter` must be an existing file resolving to the launched
  interpreter, its `source` the existing package directory of the oracle
  checkout on its PYTHONPATH, its version that interpreter's installed
  `pseudolife-mcp` version, and its `mcp` a real version string. Only
  then is the oracle's `mcp` line deleted (its line break and trailing
  comma, exactly once) and the three shared fields tokenized, with that
  arm's own version where the report or the shim's mismatch warning
  repeats it. Every other byte, key order included, must equal Python's.
  A candidate report that does not bind keeps its raw values and the
  comparison appends the reason; an oracle report that does not bind stops
  the run. A native report carrying Python's identity or naming a nonexistent same-basename
  executable in another directory with a consistent source and the right
  version stays a difference. The historical `doctor-identity-claims-python`
  and `doctor-identity-wrong-path` controls demonstrated this before the
  automatic source-mutant checks retired on 17 November 2026; the earlier
  basename-and-consistency check accepted the latter (review of #669).
  `tests/test_shim.py::test_doctor_checks_registered_runtime_handshake_without_bank_writes`
  asserts `interpreter == sys.executable` and can never hold for a native
  runtime.
- Timeouts are observable: a small `--timeout` (or the 2-second probe cap)
  races startup and response speed differently in each runtime, and the
  native doctor bounds connect and each read the way sockets do, not
  urllib's exact sequence of socket operations. Cases use budgets far from
  either arm's latency. Native `--timeout` accepts finite positive durations
  through 4,294,967,295 seconds; an unrepresentable duration is a usage error.
- Proxies: urllib honours `http_proxy`/`https_proxy` and, without them, the
  Windows registry (WinINet) and macOS `_scproxy` settings. The native probes
  connect directly and the platform settings are not consulted. A set proxy
  variable is reported by name only in `proxy`; whether the shim proxies the
  daemon URL is decided with the shim's own rules (scheme-aware, `NO_PROXY`
  applied, never for a loopback address), and only then does a handshake
  failure name `NO_PROXY`.
- https daemons: TLS trust is the native shim's reqwest/rustls
  configuration, not CPython's default `ssl` context.
- Closed stdout: the oracle's print raises and CPython exits 120 after a
  shutdown flush trailer; the native doctor exits 1.
- Context answers after the handshake cannot defer: a 200 or 400/403
  `/api/coordination/context` body that only Python's decoder admits
  (UTF-16/32, encoded surrogates, NaN or Infinity) is answered as a JSON
  failure (`unsupported_capability`); a malformed body whose nesting passes
  978 before its first error is answered by the error, not RecursionError.
  The daemon's `_send_json` never produces one.
- The nesting threshold 978 is the oracle's recursion limit (1000) less the
  frames above the decode in doctor's call path, measured on CPython 3.11.9
  on Windows; another interpreter build can move it by a few levels. On
  Linux (CPython 3.11.15 under WSL, 2026-10-09) the oracle parses depth 978,
  so the threshold differs there and is not measured: the three threshold
  cases run on Windows only. Their automatic source-mutant check was retired
  on 17 November 2026. No daemon answer nests this deep.
- The context POST advertises `gzip, deflate` because the oracle
  environments (Windows CPython 3.11, the WSL venv) have httpx 0.28.1 and
  none of brotli, brotlicffi or zstandard; with one of those installed httpx
  also advertises and decodes `br` or `zstd`, which the native doctor
  neither sends nor decodes.
- A maintainer error status whose body fails to read (a timeout, a reset, a
  truncated chunked body): Python's `exc.read(65536)` runs inside `except
  HTTPError` (doctor_cli.py:396), so the failure escapes and doctor ends in
  a traceback with exit 1. The native doctor reports the probe as
  `not_checked` and the run continues.
- `python-httpx/0.28.1` is the oracle environment's httpx; another httpx
  version sends another agent string.
- Missing Git for Windows (`GitBashMissing`) is not reachable through the
  harness on a host with Git in its default directory: doctor_cli.py
  hard-codes `C:\Program Files\Git\bin\bash.exe` and the x86 variant with
  no environment override. Rust unit tests in `rust/shim/src/cli/doctor/`
  pin the finalization instead, with throwaway homes: a Codex-only client
  passes, and Claude Code with the plugin, alone or beside Codex, fails
  with `GitBashMissing` (#1865).

## Codex plugin runtime trust

A Codex plugin copy matching the daemon's `hooks_digest`, with a file/config
verdict of `current` or `needs-approval`, is answered natively. The effective
runtime's `hooks/list` verdict distinguishes trusted handlers, enabled handlers
requiring approval, intentionally disabled handlers and an unloaded hook set.
Only `needs-approval` offers the approval command. Disabled handlers point to
`/hooks` if the user wants them enabled; an unloaded set points to the plugin
manager. If runtime verification is unavailable, the previous file/config
verdict remains the answer, without new approval advice.

The five `codex-hooks-plugin-matching-*` cases cover these answers against
Python. Their matching hook copy is synthetic and never executed. The oracle's
Python interpreter carries a Codex stdio protocol fixture in the disposable
cwd; it answers only setup RPCs and records the exact `initialize`, `initialized`,
`hooks/list` sequence. Each arm independently checks its expected diagnostic,
so a failed fixture cannot make both arms match by falling back. No real Codex
installation, model turn or client configuration is used.

Doctor shares the update client's Codex hook checks. The parity scope map
therefore includes this row for update changes and the mapped dependencies
that update imports, so changes to those helpers also run doctor parity.

## Native findings and refusals

Doctor never hands a command to Python. Help and supported argument spellings
are native; malformed arguments return a usage error naming the repair.
Saved registration paths support parent components, trusted directory links
and native Windows path prefixes. A missing, unsafe or unreadable saved file
adds an `agent_state` finding, including while the daemon is offline.

An environmental input the native reader cannot interpret is named in the
report with its cause and repair while independent checks continue:

- `PYTHONINTMAXSTRDIGITS` is ignored (a Python-only setting); an absent PATH
  on POSIX searches the platform's CS_PATH.
- A proxy variable: the `proxy` line (above).
- An invalid daemon URL: `DaemonUrlInvalid`, nothing requested.
- A credential provider error (missing, unsafe or malformed token file, an
  invalid inline token, a token variable that is not text):
  `CredentialUnavailable`, with the reason and recovery chosen by source
  (file, inline token, client registration).
- A bearer outside printable ASCII: `BearerUnsendable` (the native shim
  sends it as UTF-8 and the daemon reads the header as Latin-1).
- With either credential error the board, maintainer and handshake are not
  run and the token is never sent.
- A store the retired tunnel command left: a non-empty
  `~/.pseudolife-mcp/tunnel` is one `tunnels` entry, state `retired`, whose
  detail points at `pseudolife-mcp tunnel` for the cleanup; only the
  directory listing is read, and an absent or empty one adds nothing.
- Client JSON/TOML syntax errors, unsupported setting types, undecodable
  text environment values and filesystem failures: the affected field reads
  `could not read <input>: <cause; repair>`, and a registration search that
  stopped adds `registrations`. Standard JSON supports nesting through 256
  levels and arbitrary-size integers. Current-user tilde expansion and
  Windows UNC, device and drive-relative paths are native; named-user tilde
  expansion asks for an absolute path instead.
- After the read-only GETs:
  - A non-object health body or a non-string `status`: `DaemonUnrecognized`.
    Invalid health JSON or an unsupported redirect also carries a finding
    naming `GET /health` and the repair.
  - A non-string `version`: `unknown`.
  - A health `stall` object: `dreams` names its kind.
  - A Codex-plugin `hooks_digest` in any file state: `<state>: <detail>`.
  - A maintainer or board answer the native reader does not decide (a body
    that fails to read, a duplicate or non-ASCII `X-PL-Board`, a non-string
    `rp_id`/`origin`, bodies only Python's decoder admits): that probe is
    `not checked`.
