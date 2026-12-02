# CLI-TUNNEL-STATUS spec (the retired `tunnel` command)

Candidate: `rust/shim/src/cli/tunnel.rs`. Harness row: `tunnel`
(`rust/cli_harness/rows/tunnel.py`). Binary contract:
`rust/shim/tests/cli_tunnel_retired.rs`.

## Contract

`pseudolife-mcp tunnel` was retired: the client no longer sets up, runs,
checks or updates a Secure MCP Tunnel for a ChatGPT developer app. Every argv
after `tunnel` (none, `--help`, any command, option or value, and the vendor
client's hidden `tunnel shim` bridge) gets the same answer:

- exit 2, nothing on stdout (a vendor client reading `tunnel shim`'s stdout
  gets no protocol bytes);
- on stderr, the retirement notice, "Nothing was changed.", and this
  platform's manual cleanup of a setup an earlier release left, in order:
  revoke the restricted runtime key, the tunnel and the ChatGPT developer
  app on their OpenAI and ChatGPT pages; remove the autostart with the
  platform's service manager (systemd user and root units plus `loginctl
  disable-linger` on Linux, the LaunchAgent on macOS, the scheduled task on
  Windows); stop a tunnel still running in a terminal; delete the profile
  directory; then the guide's URL;
- no file read, written or created, no process started, no network use. The
  text is fixed, so it is the same on every machine whatever the home holds.

`doctor` and `update` name a non-empty `~/.pseudolife-mcp/tunnel` as one
`retired` entry pointing at this command, from the directory listing alone
(`rows/doctor.md`).

## Free items

None: every byte of stdout, stderr and the home is compared.

## Harness

`python rust/cli_harness --row tunnel`. No rules: nothing in any output
depends on the clock, the home path or the daemon port. Cases cover the bare
command, help, a command per former family (`status --json`, `run`, `stop`,
`update`, `setup`, `service remove`, `shim`), and `status --json` and `run`
over a seeded default store (a profile naming the arm's listener, a key and
a process record whose process is gone). Each observation carries the home
as seeded (`before`, home and daemon tokens applied) beside the home after
the arm, so the golden shows nothing changed.

Guards, every arm:

- Before it runs, the child's environment is checked: `PATH` empty,
  `COMSPEC` and `PATHEXT` removed, and every program-directory variable
  (`HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, the `ProgramFiles`
  family, `CODEX_HOME`, `CLAUDE_CONFIG_DIR`, XDG dirs, the shim runtime and
  launcher overrides, `PYTHONHOME`, virtualenv/conda prefixes) inside the
  disposable home or absent. `SYSTEMROOT`/`WINDIR` and `TEMP`/`TMP` stay.
- The daemon URL, in the environment and in the seeded profile, is the
  arm's own loopback listener, which records every connection, including
  any still in its backlog after the arm exits; the golden's `requests` is
  empty.
- The caller's real `~/.pseudolife-mcp` is compared before and after the arm
  by `lstat` metadata only: names, size, mtime_ns, mode, inode, link count
  and Windows attributes. Directories are listed; no file is opened or
  read; links and junctions are recorded, never followed. Excluded
  subtrees: `digests`, `locks`, `suite-results`, `handshake-cache`,
  `agent-state`, `overnight` and `ledgers`, which other live sessions write
  during any run. Everything else is compared strictly, `tunnel/` included.

## Hosted CI and goldens

Both Parity lanes replay `goldens/tunnel.<os>.json`, recorded from the
candidate with `--record-candidate`. The cases of the former read-only
subset (status, update, verify and setup preflight over seeded profiles)
were removed with the command, and with them the frozen writers that seeded
them (`rows/_tunnel_profiles.py`) and the rules `tunnel-dpapi-key` and
`tunnel-near-expiry`.
