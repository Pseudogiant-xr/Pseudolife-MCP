# Sharing one bank across machines

One daemon owns the bank. Every coding-agent session, on this machine or any
other, reaches it through its own stdio shim over streamable HTTP. This page
covers exposing that daemon beyond loopback, giving each remote machine its
own identity, and wiring clients that run no daemon of their own.
Part of the [user guide](../../README.md#documentation).

## How it fits together

```text
machine A (daemon host)                 machine B (client only)
  Postgres (loopback only)                Claude Code / Codex session
  daemon  127.0.0.1:8765  <-- tunnel --   stdio shim (pseudolife-mcp)
  local sessions -> shims                 token file ~/.pseudolife-mcp/
```

The agent board (`memory_agents`, `memory_message`, leases) lives in the
daemon too, so once a remote principal is admitted, sessions on different
machines see each other and exchange mail with no further setup.

What this is not: there is no offline mode and no replica. While the daemon is
unreachable no memory call runs, and the plugin hooks degrade to
"coordination unavailable"; there is one bank and one writer of record. A link
that answers the shim's health check but stalls its board registration leaves
memory working and the registration retrying in the background (see
[configuration](configuration.md)).
Replicating the bank across machines is not part of this feature.

When board registration stops instead, the shim's stderr line says which
side was slow: `Board registration stopped at <step> (<code>): …; check
that disk, then restart the session.` means a file write on this machine
overran (a local disk problem, not the link), while `Board registration
stopped: the daemon did not answer the <request> request within the …
registration budget; check it is reachable (pseudolife-mcp status), then
restart the session.` means the daemon or the link to it
(`pseudolife-mcp doctor` checks that). Memory keeps
working either way; fix that side, then start a new session.

### When the daemon is unreachable

A shim whose daemon is on another machine (or, with `PSEUDOLIFE_MCP_NO_SPAWN=1`,
an external local one) waits up to 5 s for it at startup and then starts the
session anyway, so the client's MCP handshake does not time out. Claude Code
and Claude Desktop never retry a stdio server whose startup failed: before
this, a session started during a few minutes' tailnet outage ran without
memory tools for its whole life unless `/mcp` reconnected it.

- **Handshake.** The shim answers `initialize` and `tools/list` from the last
  handshake it saw from that daemon URL, kept in `handshake-cache/` under
  `PSEUDOLIFE_AGENT_STATE_DIR` (which the installers set per client), else
  under `~/.pseudolife-mcp/` (one file per URL, the 16 most recently written
  kept). With no cache it serves no tools until the daemon answers. The served
  instructions open with a line saying the daemon did not answer at startup.
- **Calls.** Each tool call tries the daemon. One that cannot connect returns
  an MCP error saying the daemon is unreachable and being retried; nothing ran.
  A connection attempt gives up after 5 s.
- **Recovery.** The shim probes `/health` in the background at growing
  intervals: 1, 2, 5, 10 and 30 s apart, then every 60 s. The intervals keep
  growing until a request actually gets through, so a `/health` that answers
  while `/mcp` still fails cannot make the client re-list every second. When
  the daemon answers, or a call gets through, it sends
  `notifications/tools/list_changed`, and the client's next `tools/list`
  returns the live tools. The instructions stay as served: MCP has no
  notification for changed instructions. A daemon that stops answering
  mid-session gets the same treatment.

A loopback daemon the shim starts itself is unchanged: if it never comes up,
the shim still exits with the recovery commands.

## What the daemon allows

- The daemon binds `127.0.0.1` by default and **refuses a non-loopback bind
  without a token** (`PSEUDOLIFE_MCP_TOKEN` or a `PSEUDOLIFE_MCP_TOKENS` map;
  `PSEUDOLIFE_MCP_TRUST_BIND` is the explicit escape hatch for a container
  whose boundary is enforced outside it). See the bind check in
  `rust/daemon/src/main.rs` and `PSEUDOLIFE_MCP_TRUST_BIND` in `rust/daemon/src/config.rs`.
- With a token configured, `/mcp` accepts any `Host` header, so a tailnet
  name, a LAN address or a reverse-proxy hostname works. Without one, `/mcp`
  serves loopback `Host` values only and answers `421 Invalid Host header`
  (`rust/daemon/src/mcp/mod.rs`).
- In the Docker install the container binds `0.0.0.0`, but
  `ops/docker-compose.yml` publishes `127.0.0.1:8765` only. The real exposure
  switch is therefore outside the daemon: a tunnel, a proxy or a port publish.
- The daemon always speaks plain HTTP. TLS, where you need it, comes from the
  tunnel or the proxy. Postgres stays loopback-only on the daemon host.

> [!WARNING]
> **A tunnel to loopback bypasses the bind guard.** Traffic forwarded to
> `127.0.0.1:8765` looks local to the daemon, so the refusal above never
> fires. Before exposing anything, confirm
> `curl -s http://127.0.0.1:8765/health` reports `"auth": true` on the daemon
> host. A default installer run mints the token, and the installer refuses a
> daemon install that would leave the daemon without one. A bank an earlier
> release installed with `--no-token` must not be exposed.

## Exposing the daemon

In order of preference. An installer run on the daemon host that answers
**3** to its first question ("On this machine, and other machines will
connect to it") is a local install that ends by printing a short version of
these steps and the two sections after them.

### Expose the daemon with one command

On the daemon host, with Tailscale installed and logged in:

```bash
pseudolife-mcp expose tailscale
```

It runs the Tailscale Serve TCP forward described in the next section, with
the checks around it:

- It refuses unless `http://127.0.0.1:8765/health` answers `status: ok`
  with `"auth": true`, so an unauthenticated bank is never exposed. A
  redirect or an answer that is not the daemon's `/health` JSON is refused
  as something other than the daemon.
- It refuses when Tailscale is not installed or not running (`tailscale
  up`), and when the tailnet port already serves anything other than a TCP
  forward to `127.0.0.1:8765`, or has Funnel (public internet) switched on:
  it never replaces another serve. If that forward is already there it
  reports "already exposed" and changes nothing.
- It shows the command and the client URL (`http://<tailnet-ip>:8765`) and
  asks once before running it (`[y/N]`, so the default is no): only `y` or
  `yes` goes ahead, and any other answer or the end of input exits 2, and
  Ctrl-C at the question exits 130, each saying nothing changed. `--yes`
  skips the question, and a run with no terminal and no `--yes` exits 2
  without changing anything.
- A user Tailscale does not let change the serve config is refused with
  the fix for the OS. Forwarding a port needs neither root nor an
  administrator shell; it needs a user Tailscale trusts. On Linux, make your
  user Tailscale's operator once with `sudo tailscale set --operator=$USER`
  (the one privileged step; afterwards you change serves without sudo). On
  Windows, run it as the user that owns the device's Tailscale
  configuration (the one signed in to the Tailscale app, or the one that
  turned on unattended mode). On macOS, run it as the user logged in to the
  Tailscale app.
- Afterwards it reads the serve status back and reports what is there. If
  `tailscale serve` failed but the forward appeared anyway, it removes the
  forward again, checks, and exits 5. If no forward appeared, nothing
  changed: exit 4 when `tailscale serve` failed or did not finish, exit 5
  when it reported success. Anything else that appeared on the port is
  named and left alone (exit 5). If the status cannot be read back, it
  exits 5 and says to check `tailscale serve status`. A `tailscale` call is
  stopped after 30 seconds; a serve that waits for Serve to be enabled on
  the tailnet prints a link, and the report names it. Once the forward is
  there, it fetches `<url>/health` through the
  tailnet and compares its `bank` fingerprint with the local one. That probe
  is advisory: a host cannot always reach its own tailnet address, so a
  failed probe says to check from another machine with
  `curl <url>/health` and leaves the forward in place.

`pseudolife-mcp expose status` prints the client URL, or why there is none.

`pseudolife-mcp expose off` removes the forward, and only a forward to
`127.0.0.1:8765`, asking first as `expose tailscale` does, then reads the
serve status back: exit 0 once the forward is gone, exit 4 if it is still
there. Forwards on other ports are untouched. A port open to Funnel is never
reported as exposed and never removed.

All three take `--port` for a daemon on another port and `--json` for a
machine-readable report. Exit codes:

- `0`: done, or already in that state.
- `2`: usage, declined, or no terminal without `--yes`.
- `4`: refused, nothing changed.
- `5`: the result was not the one asked for (undone where the forward was
  this run's, otherwise left alone and named), or could not be verified.
- `130`: interrupted (at the question, or a serve that stopped with nothing
  changed).

Output from `tailscale` it cannot read is answered with `could not read what
tailscale ... printed`: exit 4 when nothing was changed, exit 5 after a change
(`expose off` included), with how to check `tailscale serve status` and undo
it. Only an ASCII dotted quad counts as the tailnet address, and `--port`
takes ASCII digits only. `tailscale` is found only in absolute `PATH`
directories (and its usual install location), never in the current directory.

`/health` reports the bank fingerprint as `bank`, the first 16 hex
characters of the SHA-256 of the bank's coordination identity. The Rust
daemon creates an identity for a fresh writable bank after opening storage.
`bank` is `null` until the identity exists and whenever the database check
fails. If identity setup fails, memory tools can still use the bank and the
daemon retries setup in the background. Check the daemon's startup logs
when `/health` reports `bank_identity_failed: true`.

### 1. Tailscale Serve, TCP mode

No certificate needed; the link is WireGuard-encrypted end to end. On the
daemon host:

```bash
tailscale serve --bg --tcp=8765 tcp://127.0.0.1:8765
```

Clients use `http://<daemon-tailnet-ip>:8765` (for example
`http://100.64.0.2:8765`). Remove the forward with:

```bash
tailscale serve --tcp=8765 off
```

### 2. Tailscale Serve, HTTPS

When the tailnet has HTTPS certificates enabled:

```bash
tailscale serve --bg 8765
```

Clients then use `https://<machine>.<tailnet>.ts.net`, with no port and no
path.

### 3. LAN or reverse proxy

Plain HTTP is acceptable only inside a private network you trust.

- **Docker install:** publish the port on one specific interface address,
  never `0.0.0.0` blindly. Put the publish in the gitignored
  `ops/docker-compose.override.yml`, which `ops/update.ps1` and
  `ops/update.sh` add to every compose call; it sits beside the loopback
  publish, so local clients keep working. If the installer made that file (its
  first line begins with `# pseudolife-mcp install:`), it also rewrites or
  removes it: delete that line, and the file is yours. Put the
  `pseudolife-daemon` part below under the `services:` it has, and take
  its `pseudolife-extractor` part out yourself if you ever want the sidecar back:

  ```yaml
  services:
    pseudolife-daemon:
      ports:
        - "192.168.1.20:8765:8765"
  ```

  Then run the installer again, which applies the file and keeps your
  settings: `ops/install.sh --yes`, or `ops\install.ps1 -Yes` on Windows. A
  plain `docker compose up -d` is not enough on a normal install: it looks for
  an image that only the installer's own compose files name, and fails with
  `pull access denied for pseudolife-daemon`.

- **Reverse proxy:** terminate TLS at the proxy and forward to
  `127.0.0.1:8765`. The token relaxes the `Host` check, so the proxy's
  hostname needs no further configuration. Pass the daemon's error
  responses through unchanged, `Content-Length` included. The stdio shim
  trusts a `503 principals_unavailable` (no tool ran) only in the daemon's
  exact small JSON form; a rewritten one reads as an operation that may
  have completed.

## Adding a machine: `invite` and `pair`

Two commands give another machine its own identity on the bank, with no
daemon restart and no token travelling between machines. This is the way
to add every machine other than the daemon's host. Copying another
machine's token there instead works, but if two machines use one token,
rotating it breaks both and neither can be revoked alone. On the writable
daemon host, run `invite` after [exposing it](#expose-the-daemon-with-one-command).
The Rust daemon gives a fresh writable bank its identity at startup, so
you can invite a machine before any agent connects:

```bash
pseudolife-mcp invite laptop            # prints a code such as 7K3Q-M9XA-2PDF
```

On the new machine, either run the installer, answer **2** ("On another
machine that already runs it"), give the daemon's URL, and paste the code
where it asks for the token (or pass `--pairing-code <code>` /
`-PairingCode <code>`), or, where the shim is already installed (a machine
set up with a copied token included):

```bash
pseudolife-mcp pair http://100.64.0.2:8765 7K3Q-M9XA-2PDF
pseudolife-mcp connect http://100.64.0.2:8765 --code 7K3Q-M9XA-2PDF   # pair, then re-point the registered clients
```

`connect` needs a registered client that it can re-point; the installer
registers them.

`pair` mints the bearer token on the new machine, writes it to an
owner-only `<principal>.token` in the bank's own folder under
`~/.pseudolife-mcp/banks` (never replacing an existing file), prints that
path, and sends the daemon only the token's SHA-256. The token never appears
in a terminal, a chat, shell history or a network response.
`--read-code` reads the code from stdin instead of the command line. When
an answer is lost on the way back, `pair` retries; if the outcome stays
unknown, it keeps the token file and says so (exit 5), because the code may
be spent and that file is then the only copy of the token.

What an invited machine can do: **read and write the whole bank** and use
the agent board (unless invited with `--no-board`), with its own writer
identity and board addresses. It cannot change the daemon's configuration:
`POST /api/config` and `POST /api/daemon-notice` answer
`403 {"error": "operator_principal_required"}` for a stored principal.
Principals in `PSEUDOLIFE_MCP_TOKENS` keep every right they had.

The rules:

- The code is 12 characters (60 bits), single use, and expires after 15
  minutes (`--expires 2h`, at most 24 hours). Case and dashes do not
  matter, and `O`, `I` and `L` read as `0`, `1` and `1`.
- A name is lowercase `[a-z0-9][a-z0-9._-]{0,63}`, never `default`,
  `daemon` or `maintainer`, and never one already in `PSEUDOLIFE_MCP_TOKENS`
  or `PSEUDOLIFE_MCP_TIER_MAP` (the environment always wins). `--tier
  minimal|core|full` sets its default toolset tier; `--board` /
  `--no-board` its board access. `--someone-else` marks a machine that is
  not yours: the bank owner's Console then does not show its board mail
  (schema v59; every other invited machine is the owner's, and so are the
  `PSEUDOLIFE_MCP_TOKENS` principals, unless `coordination.not_owner_principals`
  lists the name). `--mine` undoes a mistaken `--someone-else`. On a paired
  machine either flag alone changes only whose machine it is: no
  `--replace`, no new code, nothing to pair again. Both need the daemon at
  schema v59; an older bank or daemon image refuses them and names the
  update.
  Re-inviting a name keeps all three unless given. A tier sets
  which tools a client sees at first, not what it may call:
  `memory_toolset` expands any session to the full set.
- `invite --list` shows each name, whether it is paired or pending, its
  tier, board access, whether it is the owner's and times: never a token or
  a code. It also lists the
  principals whose tokens live in the daemon's environment
  (`PSEUDOLIFE_MCP_TOKENS`, and `default` for `PSEUDOLIFE_MCP_TOKEN`), and
  gives every principal a "last seen" time: its last request the daemon
  accepted, written at most once a minute (schema v58). Below the list are
  the tokens the daemon refused, each as the first 8 characters of its
  SHA-256 with how often and when. To find which machine holds a refused
  token, run `pseudolife-mcp doctor` there: its `token_sha256_prefix` is
  the same 8 characters for the token that machine sends. A machine that
  stopped connecting shows an old "last seen"; if its prefix is also in
  the refused list, its token is dead (pair it again), and if not, it is
  probably switched off.
  `invite --revoke laptop` takes the token away within 10 seconds, or
  within 60 seconds at worst while the daemon cannot read its database.
  Neither needs a running daemon, so access can be withdrawn while it is
  down; `--bank <fingerprint>` makes them check the database is the bank
  you mean. With a Docker install's daemon container stopped, they run
  through `psql` in the Postgres container, and the list shows `-` for the
  owner of every machine but those invited with `--someone-else`.
  `invite laptop --replace` gives a paired machine a new code; its old
  token keeps working until the new code is redeemed. A revoked name can be
  invited again.
- The daemon must have a token of its own (`"auth": true`): invited
  principals do not turn authentication on. An invite also checks that
  the database it writes is the bank the local daemon serves (`/health`'s
  `bank`). If the daemon is still starting its storage, wait a few seconds
  and retry. If the local daemon serves a read-only bank, use the writable
  daemon host. If `invite` reports that the daemon does not create its bank
  identity at startup, run `pseudolife-mcp update` on that host before
  retrying.
- On a Docker install `invite` runs inside the daemon container, so the
  host never handles the database password; elsewhere it uses
  `PSEUDOLIFE_MCP_DATABASE_URL`.

Invited principals live in the bank's `principals` table (schema v53), with
only the SHA-256 of each token and code. A physical backup carries them; a
logical export (`pseudolife-mcp export`) leaves them out, as it does the
board's instance credentials. The daemon reads the table every 10 seconds
on its own connection. If that read has failed for over 60 seconds, a
bearer that matches nothing in the environment gets `503 {"error":
"principals_unavailable"}` rather than 401, so a valid invited token is
never reported as wrong. A tool call whose bearer stops resolving between
the gate and the tool is never run as the default principal. It gets the
JSON-RPC error `principals_unavailable` (-32003) when the table cannot be
checked, and `unauthorized` (-32004) when the token was revoked or
replaced (`invite --replace`) meanwhile. The stdio shim passes both on as refusals in which no tool
ran.

Redemption (`POST /api/pair`) refuses any request with an `Origin` header,
takes only JSON bodies up to 1 KiB, answers every failure with the same
`400 {"error": "pairing_refused"}`, and after 20 failed attempts in a
minute answers `429` until the minute has passed. Every attempt counts
against that budget the moment it arrives (a success is given back), at
most two redemptions run at once, and a third answers `429` at once. A
code for a name the environment or a reservation uses is refused without
being spent.

The sections below are the hand-made alternative: tokens in the daemon's
environment, admitted in its configuration. Use it where pairing cannot
run; each token you copy to another machine is then shared by every
machine that holds it.

## The fallback: one environment token per remote client

Without pairing, give each remote client its own principal, so its writes,
its board address and its toolset tier are its own. On the daemon host, in
`ops/.env`:

```bash
# token:principal entries, one per client
PSEUDOLIFE_MCP_TOKENS=<token-1>:<machine>-claude-code,<token-2>:<machine>-codex
# principal:tier entries
PSEUDOLIFE_MCP_TIER_MAP=<machine>-claude-code:full,<machine>-codex:full
```

Tiers are `minimal`, `core` or `full`
([toolset tiers](configuration.md#toolset-tiers)). Generate each token with
`python -c "import secrets; print(secrets.token_urlsafe(32))"`.
Keep the existing `PSEUDOLIFE_MCP_TOKEN` line: it is the local sessions'
`default` principal. Then recreate the daemon with the new environment. An
ordinary update refuses a change to the daemon's bearer settings, so use the
handover form, on the daemon host:

```bash
pseudolife-mcp update --env-file <bearer-file> --tag <version> --reinstall --daemon-only --allow-auth-change
```

`<bearer-file>` is the env file you edited. A daemon deployed from a checkout
takes the checkout form instead. Both forms, and what `<version>` must be, are
in [Changing daemon bearer settings](configuration.md#changing-daemon-bearer-settings).

Never put a token in a URL or in shell history. Move it to the client out of
band.
The installer takes one token file per run; see
[With the installer](#with-the-installer-client-only-path) for wiring two
clients on one machine.

## Admitting the new principals to the board

A machine that you added with `invite` and `pair` needs nothing here, unless you
invited it with `--no-board`. A principal from the daemon's environment
(`PSEUDOLIFE_MCP_TOKENS`) is admitted to the board only when it is listed under
`coordination.allowed_principals` in the daemon's `config.yaml`
(`CoordinationConfig` in `rust/daemon/src/config.rs`). In the Docker
install that file is `/data/config.yaml` inside the daemon container. Keep
`default` if the local sessions should stay on the board:

```yaml
coordination:
  allowed_principals: [default, <machine>-claude-code, <machine>-codex]
```

The file is read at boot, so restart the daemon container
(`docker restart pseudolife-mcp-daemon`; while an extractor, fallback or judge
key is set, [the command that recreates
it](dreaming.md#upgrading-the-extractor--bigger-local-models), under *Via
env*, because a container that is only started again keeps the key it was created
with). The key and its defaults are in
[Configuration — turning the board on](configuration.md#turning-the-board-on).

## Setting up a client machine

The client runs no daemon, no Postgres and no Docker: only the shim, the
token file and the agent's registration.

For a new login, run `pseudolife-mcp invite <name>` on the daemon host.
Choose an unused [name and access settings](#adding-a-machine-invite-and-pair)
for each app. For an existing login, see [Troubleshooting](#troubleshooting).

Give the code to the installer below (`--pairing-code` / `-PairingCode`,
or paste it at the token prompt).
With the shim installed, `pseudolife-mcp pair <url> --read-code` writes the
token file. To update an existing registration too, use
`pseudolife-mcp connect <url> --client <app> --read-code` instead.
Choose `claude-code`, `claude-desktop`, `codex`, `gemini` or `antigravity`
for `<app>`. Without `--client`, the apps that connect share the login.

A token pasted or copied from the daemon's environment still
works as the fallback, and the installer's closing lines then say how to
pair if another machine uses the same token. Those lines do not cover Google
Antigravity: to give it a token of its own, run `pseudolife-mcp connect <url>
--read-code --client antigravity` with a code of its own.

### The token file

One file per client, owner-only (mode `600` on Linux and macOS, an
owner-only ACL on Windows). The shim refuses to start when the daemon
requires auth and the file is missing or readable by anyone else. You name
the file you write, for example `~/.pseudolife-mcp/<client>.token`; the
installer and `pseudolife-mcp update` then keep a copy in the folder of its
bank, `~/.pseudolife-mcp/banks/<key>/`, and point the client at that one. A
file you keep outside `~/.pseudolife-mcp` stays where it is.

A paired machine has it already. For a token from the daemon's
environment, the simplest way to write it is the installer's `--read-token`
(`-ReadToken`): it reads the token without echo and writes the
`--token-file` path owner-only on Linux, macOS and Windows, and only when
that file does not exist yet: it refuses an existing file, so delete a bad
one first. The installer then validates the file with the
shim's own owner-only check on every OS, and refuses a file that would fail
at session start.

By hand on Linux or macOS, without the token touching shell history:

```bash
mkdir -p ~/.pseudolife-mcp && chmod 700 ~/.pseudolife-mcp
( umask 077; read -rs -p "token: " t; printf '%s\n' "$t" > ~/.pseudolife-mcp/claude-code.token )
```

By hand on Windows, write the token alone to the file with no byte-order
mark (the installer refuses a file that starts with one), then remove
inherited access:

```bat
icacls <file> /inheritance:r /grant:r "%USERNAME%:F"
```

Run this from a normal shell, not an elevated one: from an elevated shell a
new file is owned by Administrators rather than by you, and fails the
owner-only check. Or let `-ReadToken` write it.

A file the shim refuses (it lost its owner-only permissions in a rotation,
another account owns it, it is a link) is named in the shim's error with the
reason. Fix the file by hand: `chmod 600 <file>` on Linux and macOS, the
`icacls` command above on Windows. A client-only install never rewrites it, so
rerunning the installer does not repair it. Every reason and its fix, and the
Windows rule for folders that grant Modify rather than Full Control: [When the
shim refuses its token
file](configuration.md#when-the-shim-refuses-its-token-file).

### With the installer (client-only path)

Run the installer on the client machine (`ops/install.sh`, or
`ops\install.ps1` on Windows). Its first question is where the bank lives:

```text
Where does the memory bank live?
  1) On this machine (default)
  2) On another machine that already runs it
  3) On this machine, and other machines will connect to it
```

Answer **2**. It asks for the daemon's URL, then, once you have chosen the
agents, for the token: paste the pairing code from `pseudolife-mcp invite`
and the installer pairs this machine, writing its new token to a new
owner-only file (`~/.pseudolife-mcp/<client>.token` by default; it never
replaces an existing file). As the fallback, paste a token from the
daemon's environment there, written to that file the same way, or name a
token file that already holds one. The
client-only install follows: it skips the Docker stack, mints no token,
checks the daemon's `/health`, and sets up the shim, the plugin and hooks
and each client's registration against the remote daemon.

The same install without questions takes flags: a non-loopback
`--daemon-url` implies client-only; pass `--client-only` explicitly for a
loopback URL that is really an SSH tunnel. A run that names the daemon
(the flag, or `PSEUDOLIFE_MCP_DAEMON_URL` in the environment), or has no
terminal, is not asked; one given `--token-file` or `--read-token` without
a URL is asked only for the URL.

**Re-running it re-points what is already registered.** When this machine
already has registrations (from an earlier local install, or a client-only
install against a daemon that has since moved), the installer runs
[`pseudolife-mcp connect`](#moving-a-client-to-a-new-daemon) for the
clients it installs, with that run's token file, before the Codex
credential setup and the registrars: it shows connect's plan, applies it,
and stops if connect fails.
The registrars then create only what is still missing. Entries connect does
not rewrite (a project-scoped Claude Code entry, for example) are named, for
you to change by hand. A shim too old to have `connect` (one a running
session kept in place) only gets a warning: that run leaves existing
registrations as they are, as before. A Google Antigravity entry that names
another address stays as it is too: run `pseudolife-mcp connect <url> --client
antigravity`.

The installer takes one token file per run, so run it once per client, each
with that client's own [pairing code](#setting-up-a-client-machine) and
token file. Use a different name for each client. If the default token
file already exists, pass a new path with `--token-file` (`-TokenFile`).

```bash
ops/install.sh --client-only --daemon-url <url> --client claude --pairing-code <code>
ops/install.sh --client-only --daemon-url <url> --client codex --pairing-code <code>
```

```powershell
ops\install.ps1 -ClientOnly -DaemonUrl <url> -Client claude -PairingCode <code>
```

With tokens from the daemon's environment instead (the fallback), each run
names that client's token file and reads its token without echo:

```bash
ops/install.sh --client-only --daemon-url <url> --client claude --token-file ~/.pseudolife-mcp/claude-code.token --read-token
ops/install.sh --client-only --daemon-url <url> --client codex --token-file ~/.pseudolife-mcp/codex.token --read-token
```

```powershell
ops\install.ps1 -ClientOnly -DaemonUrl <url> -Client claude -TokenFile <path> -ReadToken
```

A run given a token that way, against a daemon on another machine, ends
with one line beside the update command: if another machine uses this same
token, give each its own with `invite` and `connect --read-code` (named
with the installed shim's full path); a machine already paired, or given a
token no other machine uses, has nothing to do. It changes nothing and asks
nothing.

If per-client attribution on the board does not matter, one shared principal
and one token file for every client on the machine is fine too.

The client-only installer can give Codex and its hooks a private copy
under `~/.codex/pseudolife/`.

### Keeping the client up to date

A client machine's shim is not moved when the daemon is updated on its own
host. `pseudolife-mcp update --daemon-url <url>`, with the bank's address, on
the client machine installs the daemon's release as a new shim runtime and
refreshes the plugin cache and the Codex step. Update the daemon first. The
client-only installer offers to have that happen daily (one question, default no; `--client-update-schedule
yes` or `-ClientUpdateSchedule yes` answers it at 04:30, `HH:MM` at that
time, `no` skips it). Without the installer, or to change the time, once:

```bash
pseudolife-mcp update --schedule 04:30 --daemon-url <url>
```

It installs a scheduled task (`Pseudolife Client Update`, Windows) or a
systemd `--user` timer (`pseudolife-client-update.timer`, Linux) that
follows the daemon's release, never past it, and logs each run to
`~/.pseudolife-mcp/unattended-update.log`; `--unschedule` removes it.
Details: [unattended client updates](configuration.md#unattended-client-updates-on-client-only-machines).

### By hand

The client-only installer above installs the native client and registers
it. To write the registrations yourself, install the client with it first,
then:

```bash
claude mcp add --scope user pseudolife-memory \
  -e PSEUDOLIFE_WRITER_ID=claude-code \
  -e PSEUDOLIFE_MCP_NO_SPAWN=1 \
  -e PSEUDOLIFE_MCP_TOKEN_FILE=<path> \
  -e PSEUDOLIFE_MCP_DAEMON_URL=<url> \
  "--" <shim path>

codex mcp add pseudolife-memory \
  --env PSEUDOLIFE_WRITER_ID=codex \
  --env PSEUDOLIFE_MCP_NO_SPAWN=1 \
  --env PSEUDOLIFE_MCP_TOKEN_FILE=<path> \
  --env PSEUDOLIFE_MCP_DAEMON_URL=<url> \
  "--" <shim path>
```

Keep the quotes around `"--"`: without them, PowerShell does not pass the
`--` on to an app that npm installed. `<shim path>` is the absolute path of
the native client's launcher
(`~/.local/share/pseudolife-mcp/bin/pseudolife-mcp`, or
`%LOCALAPPDATA%\pseudolife-mcp\bin\pseudolife-mcp.exe` on Windows), `<url>`
an origin such as `http://100.64.0.2:8765` (no `/mcp`, no
path).

The shim waits up to 5 seconds for a remote daemon that does not answer,
inside Codex's default 10-second MCP startup timeout, and then starts the
session without it and gets memory back by itself once the daemon answers
(see [When the daemon is unreachable](#when-the-daemon-is-unreachable)).

The Claude Code plugin adds the session hooks:

```bash
claude plugin marketplace add https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
claude plugin install pseudolife-memory@pseudolife-mcp --scope user
```

Its hooks read the Claude Code process environment, not the MCP
registration, so also set `PSEUDOLIFE_MCP_TOKEN_FILE` and
`PSEUDOLIFE_MCP_DAEMON_URL` in the `env` block of `~/.claude/settings.json`.

On a headless box, the provider CLIs (`claude`, `codex`) must be on the
`PATH` of a non-interactive shell, not only a login shell.

### `PSEUDOLIFE_MCP_NO_SPAWN=1` is required

Set it on every client registration. The shim never spawns a local daemon
for a non-loopback URL, and on a loopback one it starts a daemon only when
`PSEUDOLIFE_MCP_SERVE_COMMAND` names one. A client-only install over an SSH
tunnel uses a loopback URL, so with this setting a dropped tunnel leaves the
shim waiting for the real daemon whatever else is configured, never serving
an empty bank on the tunnel's port.

### Verify

```bash
pseudolife-mcp doctor
```

Run it from the same environment as the registered command. The `board` line
reads `on - token present, principal allowed` when admission worked, and
`off - this token's principal is not in coordination.allowed_principals;
list it there, or invite this machine with ...` (the daemon's
`principal_not_allowed` reason) when it is missing from the list.

## Moving a client to a new daemon

One command points all the clients of this machine at another address: Claude
Code, Codex, Claude Desktop, Gemini CLI and Google Antigravity.

```bash
pseudolife-mcp connect http://100.64.0.2:8765
```

It shows the plan, asks at most one question, and changes each client's
address and login together.

| What you do | What happens |
|---|---|
| **Your bank has a new address** | It asks once: "This looks like the same bank as http://127.0.0.1:8765. Use its logins here? [y/N]". Answer `y`, and every client moves. |
| **You connect to another bank** | Get a [pairing code](#setting-up-a-client-machine) for each app on that bank's computer, then run `pseudolife-mcp connect <address> --client <app> --read-code` here for each one. |
| **You go back to a bank you used before** | Nothing to answer about logins: the one stored for that address is used. |
| **You ran `pseudolife-mcp move`** | Nothing: it points this machine's clients at the new address itself. |

A login is used only at the address it was stored for. It goes to another one
only when you say that the bank is there now: with `y`, or with `--leaving
<old address>`. When the two addresses show different banks, `connect` asks
again even with `--leaving`.

**In a script or by an agent** nobody answers the question, so `connect`
changes nothing and prints the one command that finishes the job, such as:

```bash
pseudolife-mcp connect http://100.64.0.2:8765 --leaving http://127.0.0.1:8765 --yes
```

`--yes` applies the plan without asking. It does not say that it is the same
bank; `--leaving` does. `--dry-run` shows what a run would do, writes nothing
and sends no token.

The plan lists each place as `current`, `change`, `manual` (left alone; the
line says why and what to do) or `absent` (with the command that registers
it; `connect` never creates a registration). It includes the copies the
plugin hooks read: the `env` block of `~/.claude/settings.json`, and Codex's
`~/.codex/pseudolife/connection.json`. Only the daemon URL, the login and, for
a daemon on another machine, `PSEUDOLIFE_MCP_NO_SPAWN=1` change; the command,
writer id and anything else in an entry stay as they are.

Before writing anything it checks each login at the new address: an
authenticated request and an MCP handshake. Then it stores the logins and
changes the entries one by one, keeping each earlier file. Each entry then names
the address and a token file; a token that was written into an entry goes into
such a file. When every client is there already, it checks their logins and
writes nothing. A client whose login is not accepted stays as it is, the others
move, and one command is printed for exactly those that are left. When a setting
changes while it tries a client's next login, it moves no client, says what
changed and names the command that goes on. A run that is stopped anywhere leaves every client
working; run it again. If its pairing code was used by then, run the command it
printed instead: that goes on with the login of the code. A run that was killed
before it could print one may need a new code.

- **Token files.** `--token-file` applies one file to every selected client,
  so to keep one principal per client run it once per client:

  ```bash
  pseudolife-mcp connect <url> --client claude-code --token-file ~/.pseudolife-mcp/claude-code.token
  pseudolife-mcp connect <url> --client codex --token-file ~/.pseudolife-mcp/codex.token
  ```

  Add `--read-token` to create that file from a token typed without echo
  (it refuses a file that exists).
- **Not written:** project-scoped Claude Code entries (`projects[...]` in
  `~/.claude.json`, a `.mcp.json`), a project's `.claude/settings*.json`,
  non-stdio registrations, Claude Desktop's old `pseudolife-memory` entry
  name (the installer's Desktop step migrates it), an entry that takes its
  address or token file from a variable, Codex settings that come from
  another Codex config layer, and a `PSEUDOLIFE_MCP_DAEMON_URL` in your
  shell environment. Edit those by hand.
- **Left as they are, and named:**
  - **The Windows variables** of the user and of the whole computer. The clients
    do not need them, because each client's own entry names its address and its
    token file. When `PSEUDOLIFE_MCP_DAEMON_URL` is set there and names another
    address, one line says so. If you change it, change the address and its login
    together. If Codex then starts without its briefing, run
    `pseudolife-mcp update --clients-only` and approve its hooks once.
  - **Claude Code's own settings**, while something in a project names only a part
    of its connection (an address, or a login) and takes the rest from them: an
    entry in `~/.claude.json` or `.mcp.json`, or a project's
    `.claude/settings*.json`. The tools of Claude Code move, and its hooks stay at
    the old address with the login they have. The line names the place: give it an
    address and a token file of its own, then run `connect` again.
  - **Codex's entry**, in the same way, while the `.codex/config.toml` of a trusted
    project names only a part. Codex then stays at the old address as a whole.

    For both, `connect` looks at the folders that the app lists as projects, at
    those Claude Code keeps session records of, and at the subfolders and
    worktrees of these repositories. It says so when a repository is too large
    to be looked at as a whole. It cannot know of every folder. If a folder has
    settings of its own for Pseudolife, name both the address and the token file
    there, or neither.
  - **An entry with a token file and no address**, while no login for the new
    address is stored here, because its address can come from your shell. Codex
    is different: its entry is one for `http://127.0.0.1:8765`, unless it or a
    project that you trust lists `PSEUDOLIFE_MCP_DAEMON_URL` in `env_vars`. The
    line then names the project.
  - **An entry or a schedule whose token file is not named by a full path**,
    because only the client knows the folder that such a path starts in. Name the
    token file by its full path, then run `connect` again. A login that you give
    to the run, by `--token-file` or a code, takes its place.
  - **On Windows, an entry that names one of these variables in another
    spelling**, such as small letters, because Windows takes both for the same
    one. Write the names in capitals, then run `connect` again.
  - **A client that would send a login to a bank that asks for none**, because its
    login is set outside its entry, for example in the Windows variables. The line
    says where to take it out.
- **Also re-pointed:**
  - **The unattended-update schedule**, with every client selected: one that is
    exactly what `update --schedule` writes is re-created for the new URL, with
    its login there and its daily time. The update needs the agent board, so it
    keeps what it has unless the board there lets the new login in, and also
    when the bank there asks for no login; the run says so. `connect` never
    creates or removes one.
  - **A schedule you customised stays as it is**, and so does the daemon's
    after the daemon moved to another machine: a `manual` row names what was
    found and the command to run. Customised means a scheduled task with a
    second action, a start date that is still to come, an end date, a
    repetition, a delay, highest privileges, a description, a folder to start
    in, or a changed setting such as running on battery; a systemd drop-in that
    sets anything not known to be harmless, a dependency link, a unit file that
    is a symbolic link, or a second one of the same name.
  - **What `connect` cannot see:** a systemd drop-in that was replaced under its
    old date and not reloaded, and another timer that starts the update service
    (its runs use the new daemon too).
- **Afterwards:** restart the sessions the report lists (and fully quit and
  relaunch Claude Desktop when its entry changed). Each session gets a new
  board address on the new URL.
- **Going back:** run `connect` with the old URL, or restore the backups the
  report names.
- **Clients at different addresses:** `pseudolife-mcp doctor` says so in
  `app_addresses`, with the clients at each address and the command that
  brings one over. The rest of its report is about one address only.
- **With the installer:** a client-only installer run (answer 2, or
  `--daemon-url`) runs `connect` for the clients it installs, so re-running
  the installer against the new URL re-points them too.

`--json` prints one machine-readable report; its `logins` says what happens
with each client, and its `command` is the command that finishes what is left. Exit
codes: 0 done or already current, 1 an entry could not be changed as planned (its line says why), 2 usage or not confirmed, 3 no
registration it can write (none found, or only `manual` ones), 4 nothing was
changed (no answer, a login is missing or refused, or the question is open), 5
applied but something is left (a client without a login there, the check
afterwards, a schedule or Claude Code's own settings), 130 interrupted.

`connect` reads `--read-token` and `--read-code` at a terminal without echo; a
run with no terminal and no `--yes` changes nothing.

## Moving a bank

`pseudolife-mcp move` moves a Docker-tier bank to another host with an
installed Docker bank (its daemon and Postgres containers exist), with no
lost writes. Run it on the bank's current host.

**With the native client** (the installers' default, see [The native
client](configuration.md#the-native-client)), `pseudolife-mcp move --to
<ssh-target> --target-url <url> --no-keep-tokens` moves the bank, asking
first (or `--yes`).
Add `--dry-run` to check both hosts without changing anything and print the
plan. Use `--help` to see the move and recovery commands. Write option values
as separate arguments, such as `--to <ssh-target>`, and use full option names.
The native client reports usage errors before inspecting the host or move
records. The target needs:
- the native client installed: a person's `pseudolife-mcp update` moves a
  Python-client host to it (`update --clients-only` for one that already has
  its daemon), or `pseudolife-mcp runtime install --archive`. A target whose
  native client is older, or speaks another move protocol, is refused with
  the fix;
- an installed Docker bank (one compose stack, not a source checkout) that is
  healthy, empty, serving with authentication on, with its data directory at
  `/data` as the installer sets it, and at least the source's schema and
  PostgreSQL version;
- free space for the move's files under `~/.pseudolife-mcp/moves` (or
  `--target-work-dir`), plus the restore's 8 GiB margin.

The Rust daemon gives a fresh target its bank identity at startup. The
native `move` client asks the target's installed native client to check
whether the bank is empty. Update the native client on the target to a
release that recognizes this startup event. A 0.25.0 target helper reports
`the target bank is not empty (coordination_events 1)` when the startup
event is the only audit row. The frozen Python `move` client checks that
table from the source and can give the same refusal. Use the native client
on the source and update the target's native client before retrying.

For an older target with no bank identity yet, the plan says
`--target-url` is matched only by release and schema.

The move, in order:
1. Claims the target, pauses unattended updates and restart policies on both
   hosts, and stops the source daemon.
2. Makes the source's database read-only for new sessions, takes a final
   backup of it, then fences it (`ALLOW_CONNECTIONS false`), so nothing written
   between the backup and the fence is lost.
3. Copies the backup to the target and checks its SHA-256.
4. Gates the target (`/data/move.json`) and restores it there, then checks the
   restored bank's identity and row counts.
5. Starts the target once and waits until `--target-url` serves the moved
   bank.
6. Writes `/data/moved.json` into the stopped source: the commit point.
7. Points this machine's clients of the moved bank at the target.

**Before the commit point**, a failure or an interrupt rolls the move back.
The target is proved stopped and gated before the source's fence lifts and
its daemon starts, so two daemons never serve one bank. If the target cannot
be proved stopped (a lost ssh link, say), the source stays stopped and fenced
and the move exits 6, printing:
- which daemon runs;
- whether the bank is served anywhere;
- where the data is;
- the next command.

Writes the target took while it served are named and kept in its gated bank,
and a later `--resume` never replaces them. These are rows added or removed,
and rows changed in place, which its write counters show.

Those writes are found by comparing the gated bank with a reading of it taken
right after the move's restore, by the same run: its check, or that run's own
rollback. When no such reading exists (the run died first, or the restore's
answer never arrived, so it cannot be told whether it ran), the gated bank is
kept the same way, exit 6 says why, and `--release-target` is the way out. No
writes are claimed, and the bank is never resumed over.

**If the move process itself dies** (a closed console, a power loss), every
later `move` on this host refuses until you run `pseudolife-mcp move
--rollback <move id>`. It runs the same rollback from the move's record in
`~/.pseudolife-mcp/moves/<move id>/`. If the move had already passed its
commit point, the bank lives on the target. Then `--rollback` lists what the
move still had to do (exit 5): point the clients at the target, and restore
the target's restart policy and update timer.

**`--resume`** retries a rolled-back move whose restore ran on the target,
replacing that move's own restored bank there. It does so only while that
bank is still as the rollback left it: gated, with the same row counts and
write counters. Otherwise it refuses before changing anything, because the
bank may hold writes that exist nowhere else.
Finish, roll back or release a paused move before updating the native client
on the target, because older clients include the bank identity audit event
in the saved row count.

**`pseudolife-mcp move --release-target <move id>`** frees a target that
still holds a rolled-back move's restored bank, writes or not. It:
1. restores the target's own bank from the safety backup the move's first
   restore took of it;
2. starts the target's daemon again if it was running;
3. releases the target for a new move.

The moved bank, with any writes it took on the target, ends in that restore's
own safety backup there, and the output (and `--json`) names the files.
Nothing is deleted. If the move's restore was cut short there, the copy it
left is replaced the same way. If the restore never ran, nothing is restored:
the target is only ungated and released.

It refuses when this host's daemon is not serving its bank: your bank is this
host's after the rollback, so the target's copy is not released while no bank
is served. It also refuses a target that holds some other bank. Each step is
safe to repeat. A rerun after an interruption finishes the release, and never
restores over a bank it has finished giving back.

While such a target holds a copy of this host's bank, no other move starts
from this host: only `--resume` of that move, or its `--release-target`, comes
first. That way no target is left holding a copy that no command can clear.

A target that no longer holds anything of this host's bank is found so by
`--release-target`: neither this move's claim nor its bank. The record is
closed and stops holding this host, and nothing is changed there. If the
move's gate (`/data/move.json`) is still in front of that other bank, the
output names it and the command that removes it, which is for whoever runs
that host once they are sure which bank it should serve.

A target whose Docker does not answer is never taken for an empty one: the
record is kept, and the release says so. So is a gate with no claim and no
bank identity behind it, which cannot be told from another bank.

If a give-back keeps failing there (for example, the target's move folder was
lost, or its own bank cannot be restored), every such failure names the last
resort on this host: renaming the move's `record.json`, which closes the
record here and leaves the target gated until someone there clears it.

With `--json`, `ending` says how a release ended (`given_back`,
`nothing_there` or `given_up`), and `released` is true only for a target given
back its own bank.

If the target will never answer again, `pseudolife-mcp move --release-target
<move id> --target-gone` gives it up on this host only, for good. It does so
only while this host's daemon serves its own bank, and only when the target
gives no answer as a move target in three attempts, five seconds apart. A
target that answers is refused, naming `--release-target`.

It asks first, or takes `--yes`; without a terminal and without `--yes` it
refuses at once. Nothing is changed on either host.

A given-up record is final here: nothing is sent to that target for the move
again, and a later `--release-target` or `--resume` of it refuses.

The output says what stayed on that host when it was given up, and how whoever
runs it clears that by hand. Those steps describe the host as it was then, so
they start with a check: if that machine now serves a bank, or a newer move
has put one there (the output names a newer move from this host to it), do
none of them.

For a move that may have applied carried bearer settings, first keep the
target daemon stopped and gated while restoring its original environment.
Before editing the environment file, run
`pseudolife-mcp move-target recovery-commands <carry.json>` on the target,
filling in the journal path. If the client is unavailable on `PATH`, use the
installed launcher at
`${XDG_DATA_HOME:-$HOME/.local/share}/pseudolife-mcp/bin/pseudolife-mcp`
or `$HOME/.local/bin/pseudolife-mcp`. If the journal is absent from this
move's intact folder, there is nothing to restore in its environment file.

The journal names the file in `deployment.env_file`. The helper prints the
exact `head -c … | sha256sum` check and the expected hex checksum. If the
journal records a completed restoration, verify the original prefix and
check the daemon ID recorded in the journal. Otherwise verify the digest
and check for later edits before using `original_bytes` to recover the
original prefix. Remove only the block beginning `# Pseudolife move
<move id>`.

When recreation is needed, the helper prints a shell check for exported
`COMPOSE_*` and `PSEUDOLIFE_*` variables. Unset any names it lists and rerun
the check in the same shell until it prints nothing. Resolve any error from
the check before continuing. Then use the printed
`docker compose … up --no-start --no-deps --no-build --pull never
--force-recreate pseudolife-daemon` command to recreate the daemon stopped.
Use its newly verified container ID in the remaining commands, with the gate
in place until the target has its own bank back.

Restore the target's own bank from the safety backup named in the move
folder's `own-bank.json` using `pseudolife-mcp restore --backup-file …
--state-archive … --leave-stopped` on the target. Once its own bank is back,
remove the gate and the move's claim (`~/.pseudolife-mcp/moves/claim.json`).
Then start the target daemon. Writes made there are not in this host's bank.

If rollback could not reach the target (exit 6), rerun `--rollback` when the
target answers. For a carried move whose target is permanently gone, follow
the record's manual source recovery steps after independently verifying that
the target is stopped and gated or permanently retired. Once the source
serves its own bank, `--target-gone` can close the incomplete carried move.

Both hosts keep the move's files (a full copy of the bank) under
`~/.pseudolife-mcp/moves/<move id>` until you remove them: the report names
both folders and their sizes.

**ssh and Docker.** ssh runs with `BatchMode=yes` and no option that touches
host-key checking. A host key that is unknown or has changed fails with ssh's
own refusal and the fix: connect once with `ssh <target>` and check the
fingerprint, or `ssh-keygen -R` after confirming a changed key. Move never
accepts a key itself. `ssh` and `docker` are found only in absolute `PATH`
directories.

**Carried settings on an installed Linux target.** Use
`--target-env-file <file>` to select the target's original private environment.
An env file inside a Git checkout can be committed later with the carried
settings in it. Choose a private file outside the checkout. Repeat
`--target-compose-file <file>` for its original Compose files in
overlay order. The paths are absolute or start with `~/` on the target. The
native helper verifies that those files render the installed deployment
before changing either bank. If the original project directory is
unavailable, the first selected Compose file's directory is used, and the
rendered service hashes and data mounts still have to match. Omitted flags
use the installed labels. Resume reuses the original file selection and
undo uses the recorded deployment. Both clients must support carrying
settings with explicit target files. When using `--no-keep-tokens`, leave the
file flags off.

**Checkout handover.** Native `move` uses the target's installed release by
default. `--target-release` makes that choice explicit. The native client
refuses `--target-checkout` before inspecting either host. Prepare an empty
installed Docker deployment with the native client on the target.

**Tailnet exposure during a native move.** Use `--expose-target` to use
Tailscale Serve on the target's existing `127.0.0.1` HTTP port. A dry run
reads the target's exposure status. An existing forward is reused. If the
move needs to create a forward, it does so after starting the target
daemon and waiting for it to serve the moved bank locally. It then checks
that the tailnet URL serves the moved bank before committing. The explicit
flag authorizes creation of the persistent forward. With `--target-url`,
the move uses that address.

Rollback removes a forward when its target-side `exposure.json` receipt
identifies it as created by this move and the target still reports the
same forward. Target release settles the receipt before returning the
target's own bank. Resume keeps the original exposure port and ownership.
If a receipt is pending, confirm the earlier exposure processes have
exited and check the port's status. Once the forward is absent, follow
the printed `move-target settle-exposure` command, then retry recovery.
If the target holds neither the moved bank nor this move's claim,
release checks the receipt before closing the source record. An owned or
pending receipt needs settlement. `move-target settle-exposure` also accepts
an owned receipt once the forward is absent and the earlier exposure
processes have exited. Leave the forward in place while another move
holds the target claim.

If rollback cannot restore the target environment or verify its stopped
daemon, keep the target stopped and gated. Follow the reported next step.
When the output gives `move-target recovery-commands`, run that command on
the target to inspect the carry journal and get the recovery instructions.

The rest of this section describes the frozen Python client's move, for a
machine still on that client. The native `move` above takes the same `--to`,
`--target-url`, `--expose-target`, `--no-keep-tokens`, `--target-work-dir`
and `--yes` options, but refuses `--target-checkout`: it moves only to an
installed release.

**Install the destination first**, using the installer or your stack manager,
then run the move on the source. An owning checkout supplies restore/update;
without one, move uses the target's installed CLI and needs its clone-free
`restore --leave-stopped` command. Install the same CLI release as the source
on that host. Both target containers must belong to the same compose stack.

```bash
pseudolife-mcp move --to user@box --dry-run   # the plan; changes nothing
pseudolife-mcp move --to user@box             # confirms the move and any new exposure
```

`--to` is anything `ssh` accepts (`user@box`, or a `~/.ssh/config` alias).
Key-based ssh is required: every remote command runs as `ssh -o
BatchMode=yes` with keepalives (`ServerAliveInterval=15`,
`ServerAliveCountMax=4`), and nothing ever types a password. A dropped
connection (ssh's exit 255) is always a failure, never read as an answer.
The target must be a Linux or macOS host with a POSIX login shell and
`curl`, `python3` and `docker` on its PATH. For checkout targets, the default
is `~/src/Pseudolife-MCP` unless `--target-checkout` names another. The URL
clients will use is `--target-url`, else the target's `pseudolife-mcp
expose status`. Creating a persistent target Tailscale serve needs separate
consent: pass `--expose-target`, or answer its interactive y/N question when
running without `--yes`. `--yes` confirms the bank move only and requires
the explicit flag when a new serve is needed. To use an existing reachable connection,
pass `--target-url <URL>`; Tailscale is then unnecessary. A failed move removes
only the serve it created, and records an `expose off --yes` recovery command
if that removal fails. A pre-existing serve stays in place.
The target records whether it created the serve before returning the result,
so a lost SSH reply can be recovered safely. If ownership cannot be established,
move leaves the forward alone and reports the receipt and status commands to
inspect. On resume, an unexposed target is exposed after its daemon starts.

**Release-mode and stack-manager targets need no clone.** A bare clone beside
a managed stack does not own its containers and is refused as a checkout
target. Use `--target-checkout` for their owning checkout, or select
`--target-release` explicitly to use the installed CLI. To carry the
source's environment tokens, move validates and updates the original target
environment file and redeploys the same published daemon release. If a manager
keeps its files inside its own container, export its original compose file and
environment onto the target host first (Portainer: **Stacks > your stack >
Editor**), then name those paths:

```bash
pseudolife-mcp move --to user@box --target-release \
  --target-compose-file /srv/stack.yml --target-env-file /srv/stack.env \
  --target-url http://100.64.0.9:8765 --dry-run
```

Repeat `--target-compose-file` for overlays, in their original order. These
are paths on the target. Omit them when the existing compose labels identify
readable original files. Preflight renders the deployment and checks the
carried identities, database connection, data volumes and complete network bindings before either
bank changes. Hardcoded tokens must interpolate from the original environment
file to be carried. A stack manager's next redeploy must use that updated file;
synchronize its saved environment before redeploying.

Alternatively, `--no-keep-tokens` restores the bank and starts the target's
existing container with its current image and environment, without a compose
redeploy. This also supports custom-built images and targets whose original
compose files are unavailable. Environment principals then need target
credentials again: the move ends with the one command that connects this
machine's clients.

Move resolves the daemon's actual libpq database/user defaults, including
`PGDATABASE` and `PGUSER`; opaque service-only configuration must be made
explicit before moving. The selected source database must match its `/health`
bank fingerprint. Migration dumps omit source PostgreSQL object ownership and
grants, so restored objects belong to the target database role; bank principals
and their MCP identities travel with the data.

Target artifacts and safety backups must stay outside mounted bank directories
and, for installed-CLI restore, outside checkouts. `--target-work-dir
<directory>` selects another target artifact root when a custom bind mount
overlaps the default location. Per-attempt restore safety pairs are kept under
its `safety` directory. `--target-checkout` and `--target-work-dir` must be
absolute target paths or begin with `~/`. A checkout target must advertise
stopped handover support from its own `ops/update.py`, which checkouts no
longer carry since the Python updater was retired: on such a checkout
preflight refuses, saying the target checkout updater lacks stopped handover
support, and updating the checkout does not help. Move to an installed release
on the target instead (no `--target-checkout`), or use the native client's
`move`. For a source authenticated only by stored principals, set
`PSEUDOLIFE_MCP_TOKEN_FILE` to an existing private source token file. Move
checks the candidate against active source principals before changing
anything, sends it through ssh stdin to a private temporary target file for
the updater's authenticated read, and removes that file after the attempt. It
never recovers plaintext from the database. Under checkout `--no-keep-tokens`,
the target's `ops/.env` must explicitly declare its existing
`PSEUDOLIFE_MCP_TOKEN` or `PSEUDOLIFE_MCP_TOKENS` setting. Empty declarations
remain valid for stored principals. Repeat the original target-mode, file and
work-directory flags when using `--resume`.

A resume marker is bound to the selected database/storage, rather than granting
permission over any bank on that host. An untouched original bank is checked
for new user data again; an owned half-restored source bank can be retried.
If an older record cannot prove the selection, use fresh target volume names
and start a new move without `--resume`.

**Run it under `tmux`, `screen` or `nohup`.** A move takes as long as a
dump, a copy and a restore of the whole bank. On Linux and macOS a closed
terminal (SIGHUP), a SIGTERM or Ctrl-C rolls it back before the commit point;
after that point it keeps the target live and records unfinished follow-ups
with exit 5. The rollback itself ignores Ctrl-C. On Windows, Ctrl-C and
Ctrl-Break use the same commit boundary (each
rollback step runs in its own process group, so a second Ctrl-C cannot kill
one), but a closed console window or a dropped ssh session to the source
ends the process with no rollback at all. Every step's progress, with the
manual rollback for exactly what has been done so far, is written as it
happens to `~/.pseudolife-mcp/moves/<move id>/record.json` on the source:
after a move that ended that way, read it and run its `manual_rollback`
lines in order.

**Don't run commands that write the database directly during a move**
(`lease break`, `lease conductor`, `board-audit redact`, `coordination-recovery`, a `psql`
session). The move cuts such connections off before the final dump and
fences the database right after it, but the dump has to connect first, so
a write landing in those seconds would miss the dump.

The target's PostgreSQL must be the source's major version or newer: a
dump restores only forward, and preflight refuses an older target.

The order:

1. **Preflight, nothing changed.** The source is healthy and reports its
   bank fingerprint; ssh works; the target deployment is validated; the target
   daemon is healthy, at the source's schema or newer, serving a different
   bank, and its bank has no user data in any schema table. The target
   checkout must be clean, and its committed HEAD must support the source's
   schema; resume checks this too, or checks the clone-free target image.
   Episodes, lessons, world facts, graph data, documents, principals and board state
   all count; only specific fresh-bank seed rows are exempt. `move` never
   merges into or overwrites a used bank: back up and remove that bank,
   choose fresh volume names, or use export/import to merge knowledge.
   Existing target containers are checked before installation is suggested.
2. **Plan and confirm.** Every step, with sizes and the target URL.
   `--dry-run` stops here; a run that is not interactive needs `--yes`.
   A persistent serve additionally needs `--expose-target` or its own confirmation.
3. **Expose the target** if needed and explicitly chosen, and check this host reaches
   `<target-url>/health`.
4. **Pause, then stop the source.** The target's unattended update and its
   daemon's restart policy are paused (either could start the target's
   daemon mid-move), and so is this host's unattended update; each only when
   it is enabled now. Then `docker stop -t 120` the source daemon (never
   `rm` or `down`); Postgres stays up.
5. **Final backup, then fence.** Other connections to the source database
   are cut off, `pg_dump` runs from the Postgres container, then at once
   `ALTER DATABASE <db> WITH ALLOW_CONNECTIONS false`, which stops every
   other writer (an older daemon image, `lease break`, `board-audit`), and a
   check that nothing is still connected. Then the daemon's `/data` and a
   manifest with per-table row counts. The files stay under
   `~/.pseudolife-mcp/moves/<move id>/` on the source.
6. **Copy** the three files to the target over ssh and check their SHA-256
   there.
7. **Stop and recheck the target**, then restore without starting it. The
   bank must still be empty after stopping its daemon. Its original state
   volume is archived through a helper container and verified; the archive
   path is in the move record and report. A resume marker is
   written beside the copies (`<checkout>/data/move-<move id>/marker.json`,
   or `~/.pseudolife-mcp/moves/<move id>/marker.json` without a clone),
   outside the daemon's `/data`. Restore uses the checkout's or installed
   `pseudolife-mcp restore --yes --leave-stopped` CLI, with the
   dump and state archive (it takes the
   target's own safety dump first). The restored bank's identity (`meta`
   `coordination_bank_id`) and row counts must match the source's. Then
   `/data/move.json` is written: a daemon refuses to start while it is
   there, so the target cannot come up outside the move.
8. **Carry the identities.** The source container's
   `PSEUDOLIFE_MCP_TOKEN`, `PSEUDOLIFE_MCP_TOKENS`,
   `PSEUDOLIFE_MCP_TIER_MAP` and `PSEUDOLIFE_MCP_TOOLSET` are written into
   the target's original environment file (`ops/.env` for a checkout;
   backed up beside itself first, its owner and
   mode kept), over ssh stdin, never on a command line, so no client
   anywhere needs a new token. Invited machines need nothing: they are in
   the bank. The target's own installer-minted token is replaced; the
   report names the files on the target that held it (found with `grep`
   reading the token from stdin, never rewritten). `--no-keep-tokens` skips
   this step, and the report lists every environment principal to invite
   again.
9. **Start the target once.** The deployment schema and checkout HEAD are
   checked again before `/data/move.json` is lifted. The owning checkout's
   `ops/update.py` stopped handover (a checkout that still carries it), or an installed same-version
   `update --reinstall --daemon-only`, recreates the daemon with carried
   identities. Under `--no-keep-tokens`, a clone-free target uses `docker start`
   with its existing configuration. Its `/health` `bank` fingerprint
   must equal the source's within 180 s (a cold daemon reports null until
   it has read its bank identity, so the move nudges it with one
   authenticated read a minute), and `docker inspect` must show it runs
   with each carried value (compared by SHA-256). Then the source
   container's restart policy is set to `no` (so the refusing source never
   crash-loops) and `/data/moved.json` is written into it (a daemon new
   enough to read it refuses to start and names the new location). That is
   the commit point: from here on nothing rolls back. What step 4 paused on
   the target is restored and the resume marker is removed last; if one of
   those fails (a dropped ssh connection, say), the move exits 5 and lists
   each follow-up with its exact command.
10. **Re-point this machine's clients** that used the bank at the address its
    container published, with their logins and without a question
    (`pseudolife-mcp connect <target-url> --leaving <old address>
    --only-leaving --yes`). A client of another bank stays there, and so does
    one that names this bank in another way (`localhost`); each is named.
11. **Report**: the manual rollback, the `connect <target-url>` line for
    every other machine's principal, board leases still held (each with its
    `lease break` line), undelivered mail per old board address, the source
    leftovers to retire (the backup task or cron, extractor shims, saved
    tunnel profiles, the daemon's autostart, the tailnet serve, the
    unattended update, left paused), and what the state archive replaced on
    the target (`config.yaml`, and `last-backup.json` until the target's
    first backup).

**Rollback.** A failure in steps 3 to 9 removes any target serve this move
created, then undoes, in this order: the target
daemon is stopped if it was started (and its `/data/move.json` put back),
the target's original environment file, unattended update and restart policy are restored,
the database fence is lifted, the source's `moved.json` is removed, its
restart policy and paused schedule are restored, and the source daemon is
started again. If the target bank was never replaced, its original daemon
is restarted when the move stopped it. The target is never left serving a
restored copy beside a running source:
if it cannot be stopped, the source stays down, and so it does while the
fence or `moved.json` cannot be undone; the move then exits 6 and the
report and the record say what to finish by hand. A target that comes
back up after the stop (a remote `ops/update.sh` that kept going when the
local ssh died) is stopped again, and the source starts only once the
target reports stopped. When the gate cannot be written, the target's
unattended update and restart policy stay paused (either could start the
clone), and the rollback says so. The target keeps its resume marker, so
`pseudolife-mcp move --to <target> --resume` may overwrite that
half-restored bank on the next attempt; `--resume` refuses any bank whose
marker names another move.

**A target left gated.** While `/data/move.json` is there the target's daemon
refuses to start, and the bank under it is a clone of the source's. To abandon
the move there, restore the target's own pre-move safety dump (under the move
artifact directory's `safety` directory) with `pseudolife-mcp restore --yes
--leave-stopped --backup-file <that dump> --state-archive
<checkout>/data/move-<move id>/target-original-state.tgz`, which replaces
`/data`, gate included. The move record's `target_state_backup` names this
verified pre-move archive; a resumed move retains the original. Remove the
gate by hand (`docker run --rm --volumes-from pseudolife-mcp-daemon <image> rm
-f /data/move.json`) only to finish a move deliberately, with the source
stopped and fenced.

**Afterwards** the source is stopped and fenced, never deleted. To roll the
move back by hand: `docker stop pseudolife-mcp-daemon` on the target, then
gate it so its next scheduled update cannot bring it back (`docker run --rm
--entrypoint touch --volumes-from pseudolife-mcp-daemon <image>
/data/move.json` there); on the source, `docker exec pseudolife-mcp-postgres
psql -U pseudolife -d postgres -c "ALTER DATABASE <db> WITH ALLOW_CONNECTIONS
true"`, `docker run --rm --entrypoint rm --volumes-from pseudolife-mcp-daemon
<image> -f /data/moved.json` (`docker cp` cannot delete), `docker update
--restart=unless-stopped pseudolife-mcp-daemon`, `docker start
pseudolife-mcp-daemon`, and `connect` back. The report prints these with the
real names filled in.

Sessions get new board addresses on the new URL; see
[the move exemption](coordination-recovery.md#a-move-is-not-a-restore) for
what that means for pending mail.

Exit codes: 0 moved; 1 failed and rolled back (the source runs again);
2 usage, declined, or no TTY without `--yes`; 4 preflight refused, nothing
changed; 5 the bank moved but some of this machine's clients did not (run the
`connect` line it prints), or a follow-up on the target after
the commit point failed (run the commands it lists); 6 failed and the rollback could not
finish (finish it with the commands the report and the move record list).
`--json` prints one report object.

## Troubleshooting

**"unhandled errors in a TaskGroup" on every `tools/list`, while `curl` with
the same token succeeds.** Retired: this was the retired Python client's MCP
library mismatch; rerun the client-only installer, which moves the machine
to the native client.

**A session starts with "the memory daemon refused this machine's token".**
The daemon answered the token this machine holds with a 401 or 403, or as
revoked: it was rotated or revoked on the daemon host, or never issued there.
The session still starts, without memory: the SessionStart hook puts that
line at the top of the instructions in place of the briefing, and the shim
prints the same cause on stderr when it starts. The daemon cannot tell a
revoked token from an unknown one, so the line says only "refused".

If the same bank changed address, [move the client](#moving-a-client-to-a-new-daemon) first.
Leave the old token file and its address record intact.

For a local login managed by the installer, rerun it on the daemon host.
Otherwise [name the affected app](#setting-up-a-client-machine) in `connect`.
If you have a current [token file](#the-token-file) valid at the destination,
run `pseudolife-mcp connect <url> --client <app> --token-file <path>`.
A file stored for another address will be refused.

If you need a new code, use this app's own [invite name](#adding-a-machine-invite-and-pair).
If the login was shared, choose an unused name with the access this app
needs. Redeeming a code invalidates the old token for **everyone** using
that name.

1. On the daemon host run `pseudolife-mcp invite <name> --replace`.
   This also works for a revoked or unused name.
2. On the client run `pseudolife-mcp connect <url> --client <app> --read-code`
   and enter the code.

If the code was redeemed but the settings could not be saved, fix the
reported problem and use the retry command that `connect` prints with the
file it kept.

New sessions pick up the change. In Google Antigravity, refresh its MCP servers.

**The shim exits at startup naming the credential file.** The line gives
the path it read and the reason (missing, not owner-only, owned by another
account, a link, or holding more than the token). Fix the file by hand
([The token file](#the-token-file)); each reason's fix: [When the shim
refuses its token file](configuration.md#when-the-shim-refuses-its-token-file).

## What latency to expect

One informal measurement on one setup, not a benchmark: 2026-09-28, a Linux
container client reaching a Windows daemon host over a direct tailnet path.
`/health` took 7-10 ms, an authenticated REST call 60-70 ms, and the
per-turn prompt hook 43-45 ms on the client (about 135 ms on the Windows
host itself, because the hook's cost is process start, not the network). A
relayed (DERP) tailnet path adds tens of milliseconds per call.

## Hosting the daemon on another machine

The daemon host does not have to be your workstation. Plan for:

- **Disk:** allow for the daemon image, its models, Postgres, and growing
  bank volumes. See [what it takes on disk](install-and-move.md#what-it-takes-on-disk)
  for the daemon's footprint and the optional extractor image.
- **Memory:** the reference deployment caps the daemon container at 6 GiB
  (`PSEUDOLIFE_DAEMON_MEM_LIMIT`).
- **Extractor:** dreams need an extractor the daemon host can reach: the
  in-stack sidecar, or an extractor endpoint reachable from that host
  ([Dreaming](dreaming.md)).
- **Backups:** run `pseudolife-mcp backup` on the Docker host without a
  checkout. Restore the pair with `pseudolife-mcp restore --backup-file
  <dump.sql.gz> --state-archive <state.tgz>`; checkout `ops/backup.*` /
  `ops/restore.*` also remain available
  ([confirmation, safety backups and disk checks](configuration.md#backups)).
- **Images:** pull the GHCR images or build from the checkout; the
  extractor sidecar always builds locally
  ([Install and move](install-and-move.md)).
