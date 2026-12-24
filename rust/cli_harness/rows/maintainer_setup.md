# CLI-MAINTAINER-SETUP

The separate setup row keeps maintainer administration's existing harness
ownership unchanged. The Python oracle and native candidate both execute
`maintainer setup`; the native host implementation uses Rust and Docker.

Bank-free local cases exercise help, tokenless refusal, noninteractive consent,
real configuration writes, exact original backups, invalid-name replacement,
and read-only `--check`. Five invalid retained-limit cases also prove no config
or backup is written. All 30 Linux goldens were recorded under umask `022` from
the verified oracle at `7dcd738f` and replayed; all 30 Windows recordings use
the same verified oracle. Eighteen transport cases
exercise active and pending keys, stopped containers, fresh setup, restart
failure and retry against Rust, Python and unlabelled images. The fixture checks
the exact engine-specific helper command before recording any logical effect.

`maintainer-setup-config-values` compares decoded configuration values instead
of YAML/JSON presentation and replaces a validated random backup basename.
Before normalization, the observer verifies every unrelated value, the target
name, and the backup's exact original bytes. Exit codes, diagnostics, request
fields, Docker effect order, and all other files remain compared.

Native tests additionally cover a write refused before backup creation, retry
after refusal, YAML 1.1 scalar preservation, unreadable-bank state after saving
the name, unchanged configuration on unsafe rewrites, HTTPS serve ownership,
Funnel/foreground refusal, and the distinction between host consent and the
passkey identity check. New keys are revoked on declined verification or an
interrupt at that check; a pre-existing pending key remains pending.

No dependency changes. Setup reuses the native credential provider, bank
connection, maintainer key-prefix, stdout and urllib-shaped
HTTP helpers. Docker selects the installed CLI for Rust images and the existing internal
Python helper for Python or unlabelled images. Native setup names and refuses
an existing lite bank before changing configuration; the lite lifecycle remains
outside this stream. The host helper supports `--host-state` and
`--host-write <rp_id> <origin>`; the Python oracle selects these only for Rust images.

Configuration output is JSON (valid YAML), preserving represented values.
Read-only state accepts safe YAML tags and timestamps in unrelated settings and
resolves merge keys with Python's precedence. Writes escape YAML-sensitive Unicode characters and
both arms validate the retained recipient limit before making a backup. Read-only
validation keeps timestamps and binary values non-string (projected as JSON null),
after non-string mapping keys are filtered, so distinct timestamp or binary keys
in unrelated settings remain inspectable. Internal scalar markers cannot collide
with decoded user strings. Maintainer names cannot become valid through coercion; quoted date-like strings
remain strings. Unbounded integer limits retain their exact value and sign during
read-only checks. Writes also escape U+FFFE and U+FFFF in keys and values.
The native setup regression suite compares these cases directly with the Python
oracle, including merged settings and non-mutating `--check` refusals.
Shared collection aliases, YAML merge keys, timestamps/binary/non-finite values,
non-string mapping keys and integers outside the loader domain refuse before
backup or mutation instead of losing data. This bounded rewrite domain is an
explicit remaining parity limitation; the ordinary valid-name rerun leaves
the file untouched. Real terminal regressions passed both arms on Linux and Windows: interruption
restores the terminal, and enrolment diagnostics retain their merged stream. All 30 live cases passed on Linux and Windows, including checks,
fresh writes, restart failures and retries against all three engine labels.

## One step at a time (24 December 2026, #2554)

`setup` goes on wherever the keys were left, so these recordings moved on
purpose: `--check` names a key that waits for its owner's answer, a stopped
container is named with the command that starts it, the plan opens with a
sentence, and a remembered `--port` stays in the command to run next. Every
recorded case passes `--port`, so none asks Docker for the published port.
`maintainer-setup-port` (record-time) turns the fixture daemon's per-arm port
after `--port` into `{DAEMON_PORT}`, in this row only.

`test_maintainer_setup_terminal.py` holds whole conversations in a real
terminal (a pseudoterminal on POSIX, a console of its own on Windows, both
through `_terminal_dialogue.py`): the link, a line typed before the question,
yes, no, Enter, Ctrl-C and end of input, a key that waited for days, a
container that restarts, another window that answers first, wrong codes, a newer
link, `--replace` with one key and with several, no bearer on the host, and
containers under other names. Ctrl-C no longer removes a new key: it waits.

A question has an answer only when it was printed, what the terminal still held
was thrown away, and a new line was read after that; if one of the first two
fails, nothing was asked and nothing is decided. The private `--host-owner`
tells whether the container's own bearer is the owner's. `n` goes through the
private `--host-reject <prefix>`, which ends a key only while it is pending, in
one transaction (`test_maintainer_setup_native.py`, on a disposable bank); an
image from before it gets a fresh look and then `revoke`.

Validation after integration:

```text
cargo test -p pseudolife-stdio --test cli_maintainer_setup_contract
cargo test -p pseudolife-stdio cli::maintainer::setup
python -m pytest -q rust/cli_harness/test_maintainer_setup_native.py
python rust/cli_harness --row maintainer_setup --candidate <native-binary>
python rust/cli_harness --row maintainer_setup --golden --candidate <native-binary>
```

Windows stress selections: `golden-row:maintainer_setup` and
`cargo:pseudolife-stdio/lib::cli::maintainer::setup::system::tests::timeout_preserves_the_enable_link_and_reaps_its_child`
(20 hosted runs each).

The explicit `--container <name>` option is shared by both engines. Fifteen
additional scoped cases assert the selected container on every inspect, helper
and restart, including active, pending, unreadable and missing state and fresh
setup for all three engine labels. The existing no-flag cases keep the original
default-container commands and output. Updater acceptance additionally changes
the container ID during recreation and verifies the subsequent check uses the
new ID from that same Compose project. Linux `0fd31138` passed all 45 live and golden cases. Its new recording is
Git-bound and used umask `022`; the 29 existing non-help cases match the prior
recording under the unchanged comparison rules. Windows recorded the same Git-bound oracle and passed all 45 live and golden cases; its 29 prior non-help cases also match under the existing rules.
