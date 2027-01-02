# Configuration

Every knob the daemon reads — environment variables, the tuned built-in
defaults, toolset tiers, the stdio shim, LAN sharing, data layout, and
backups. Part of the [user guide](../../README.md#documentation).

## Connection / deployment env vars

| Variable | Default | Effect |
|----------|---------|--------|
| `PSEUDOLIFE_MCP_DATABASE_URL` | _(required)_ | Postgres DSN; Postgres is the source of truth (schema v63). The daemon refuses to start without it (exit code 2, "the Rust daemon requires PSEUDOLIFE_MCP_DATABASE_URL"): there is no file mode or embedded lite Postgres any more. The Docker tier's compose file sets it. |
| `PSEUDOLIFE_MCP_STORAGE` | _(retired)_ | Chose file mode or the lite tier's embedded Postgres; both are retired and the daemon ignores it. |
| `PSEUDOLIFE_MCP_DAEMON_URL` | `http://127.0.0.1:8765` | Daemon the shim connects to. Docker installs wait for the container. Native host-process autostart requires `PSEUDOLIFE_MCP_SERVE_COMMAND`. Use an HTTP(S) origin with a scheme, host and optional port. Leave out the path, user information, query and fragment. |
| `PSEUDOLIFE_MCP_NO_SPAWN` | _(unset)_ | Set `1` on the **shim** to disable its spawn-a-daemon fallback: when nothing answers at `PSEUDOLIFE_MCP_DAEMON_URL` it waits up to 5 s for an external daemon instead, then starts the session without it (the last handshake it cached for that URL, retried until the daemon answers; see [the remote bank guide](remote-bank.md#when-the-daemon-is-unreachable)). The installers set this on every shim registration: the native shim starts a daemon only when `PSEUDOLIFE_MCP_SERVE_COMMAND` names one, and this setting rules that out too, so after a reboot the shim waits for Docker instead of racing it for the port. |
| `PSEUDOLIFE_BACKUP_JOB` | _(unset)_ | Set `off` for the installer or `pseudolife-mcp update` to leave [the daily backup](#the-daily-backup) job alone, without a line about it. To switch the job off for good, use `pseudolife-mcp backup --unschedule`. |
| `PSEUDOLIFE_MCP_HOST` / `_PORT` | `127.0.0.1` / `8765` | Daemon bind address. |
| `PSEUDOLIFE_MCP_TOKEN` | _(unset)_ | Bearer token; **required** to bind a non-loopback host (a `PSEUDOLIFE_MCP_TOKENS` map also satisfies this). Maps to the reserved principal `default`, which keeps the `X-PL-Writer`/`PSEUDOLIFE_WRITER_ID` writer path. |
| `PSEUDOLIFE_MCP_TOKEN_FILE` | _(unset)_ | Client-side private file containing the bearer token. The shim reloads it for each operation, so replacing its contents does not require a client restart. An explicitly configured file takes precedence over a literal token; an unavailable, unsafe or malformed file fails closed, and the error names the fix ([When the shim refuses its token file](#when-the-shim-refuses-its-token-file)). The daemon continues to use its own token configuration. |
| `PSEUDOLIFE_MCP_PROXY_TIMEOUT_SECONDS` | `180` | Total deadline for one upstream shim operation, including connection and initialization. Accepts finite positive seconds; invalid values use the default. Set the client's tool timeout above this value to leave time for the shim's sanitized failure response. An uncertain write is never automatically replayed. |
| `PSEUDOLIFE_MCP_TOKENS` | _(unset)_ | Per-principal bearer tokens: `token:principal,token:principal`. A matched token's principal **is** the writer id and keys the toolset tier (the identity axis that survives the MCP 2026-07-28 stateless core). Malformed entries are logged and skipped — a skipped token does not authenticate, and a map that parses to zero entries with no singular token refuses startup rather than running open. May be set alongside `PSEUDOLIFE_MCP_TOKEN`; the map wins for its tokens. Note the singular-token holder is fully trusted and may still assert any writer via `X-PL-Writer` — mint per-principal tokens when that distinction matters. |
| `PSEUDOLIFE_MCP_TRUST_BIND` | _(unset)_ | Set `1` to allow a non-loopback bind without a token when the boundary is external (containerized, loopback-published). The compose daemon sets this; never set it for a host daemon. |
| `PSEUDOLIFE_MCP_DATA_DIR` | `./data` (cwd-relative) | Holds `config.yaml` and the daemon's state; pre-v57 files left here (such as a ChromaDB document store) require a Python import before Rust can read their contents. The Docker tier's compose file sets it to `/data`, the daemon's state volume. |
| `PSEUDOLIFE_MCP_CONFIG` | `<data_dir>/config.yaml` if present, else built-ins | Override MIRAS / embedding / memory config. |
| `PSEUDOLIFE_WRITER_ID` | `unknown` | Identifies this writer on every canonical write (schema v11). The shim forwards it as the `X-PL-Writer` header; the compose daemon defaults to `mcp-client`, and the installer pins `claude-code` / `claude-desktop` / `codex` / `gemini` / `antigravity` / `mcp-client` in `ops/.env` per the selected `--client`. Existing installs that predate the client selector should set `PSEUDOLIFE_WRITER_ID=claude-code` in `ops/.env` to keep their writer identity (and any `PSEUDOLIFE_MCP_TIER_MAP` keyed on it) stable. |
| `PSEUDOLIFE_MCP_SHARED_HOST` | _(unset)_ | Set `1` on a stdio shim launcher serving multiple cloud/ChatGPT/Dot conversations without a supported per-conversation binding. It registers no board address and refuses mailbox operations, while memory and awareness calls remain available. Writer IDs `claude-desktop` and `tunnel` always use this guard. The operator setting takes precedence over Codex metadata and channel mode; it does not authenticate a caller. See [Delivery and recovery](#delivery-and-recovery). |
| `PSEUDOLIFE_MCP_AUTOSAVE_SECONDS` | `30` | Interval of the daemon's autosave loop, which saves the counters, access counts and any canonical change whose own save failed (entries write through at each call regardless). |
| `PSEUDOLIFE_MALLOC_TRIM_SECONDS` | `60` | Daemon on Linux/glibc only (the Docker tier): how often a background thread calls `malloc_trim(0)` to hand back heap memory glibc keeps after embedder encode bursts. Measured 2026-09-23 with four persistent worker threads, 1,007-1,433 MiB of it was still resident at idle with the fp32 embedder (897-1,476 MiB bf16), and a trim took a median 7 ms with no measurable slowdown of the next encode (`evals/results/allocator-trim-pool-20260923.json`, `allocator-trim-probe-20260923.json`, `allocator-trim-latency-20260923.json`). It lowers what the daemon holds after a burst, not the peak of the burst itself. `0` disables. |
| `PSEUDOLIFE_SESSION_REAP_SECONDS` | `300` | How often the idle-session reaper sweeps. The idle *threshold* it enforces is `PSEUDOLIFE_SESSION_IDLE_SECONDS` — see [Episodes](episodes.md). |
| `PSEUDOLIFE_LEGACY_TRANSPORT_SESSION` | _(unset)_ | Set `1` to restore the retired `mcp-session-id` transport-session fallback for one release (rollback hatch; logs a warning on first use). The header names the HTTP *connection*, not the session — concurrent sessions share it — and the MCP 2026-07-28 revision removes it from the protocol. Session identity rides the hook-registered episode handle and `X-PL-Session` instead — see [Episodes](episodes.md). |
| `PSEUDOLIFE_DAEMON_MEM_LIMIT` | `6g` | Docker tier only (read by compose, not the daemon): hard memory cap on the daemon container, with the memory+swap total pinned to the same value — no swap, so exceeding the cap is a clean container restart rather than a host-wide memory event. Measured 2026-09-23 with the fp32 embedder, the daemon held ~3.1–3.3 GiB anon at rest and up to 4.5 GB hours later, and the old `4g` default OOM-killed it under an ordinary request burst (those are the retired Python daemon's figures, where bf16 took ~1.4 GB off; the Rust daemon runs fp32 only). `/health`'s `memory` block reports use against the cap. Raise for very large banks. |
| `PSEUDOLIFE_EMBEDDING_CPU_DTYPE` | _(unset)_ | Overrides `embedding.cpu_dtype` (`auto` / `fp32`) — the embedder's precision on a CPU. The daemon runs its ONNX embedder in fp32 (`auto` means fp32) and refuses `bf16`, set in either place, when it builds the embedder at startup (and in `pseudolife-daemon check-config`), naming both settings to change. |

For the Docker stack, set these in `ops/.env`
(`cp ops/.env.example ops/.env` — the install/update scripts scaffold it too;
every value is commented, a missing file runs entirely on defaults). The
dream-extractor variables (`PSEUDOLIFE_DREAM_*`) are covered in
[Dreaming](dreaming.md).

On the Docker tier `config.yaml` is `/data/config.yaml` in the daemon's
state volume (compose sets `PSEUDOLIFE_MCP_DATA_DIR=/data`; `docker exec
pseudolife-mcp-daemon cat /data/config.yaml` shows it), read at startup, so
a hand-edited value applies after the daemon restarts (`docker restart
pseudolife-mcp-daemon`). While a provider key is set, recreate the container
instead, and change the key first if a new address has another one, or none
([the command](dreaming.md#upgrading-the-extractor--bigger-local-models) is
under *Via env*). A `PSEUDOLIFE_MCP_TOKENS` change is an
`ops/.env` change and needs the container recreated with the new bearer
settings through update's explicit handover ([Changing daemon bearer
settings](#changing-daemon-bearer-settings) gives the release and checkout
commands).

**A change in the Console** (Settings view) is written to the same
`config.yaml`, with a backup beside it. Each setting there says whether it is
*live* or *restart required*:

- **Live:** everything in the **Extractor**, **Dream** and **Deep dream**
  groups and the **Dreamer** card while no provider key is set (next point),
  the four settings under **Retention**, the surprise gate, and the retention
  times of the retrieval log and of the outcome signals. The next dream, judge run, status read or sweep uses the
  new value. One that is already running finishes with the settings it started
  with, a judge switched from `auto` to `off` included. Two things to know:
  while the Extractor group's settings source is `env`, a `PSEUDOLIFE_DREAM_*`
  variable that is set wins over the endpoint settings saved there, and
  before you switch the source to `config` the endpoint URL and the model have
  to be filled in there ([why](dreaming.md#upgrading-the-extractor--bigger-local-models)); and
  switching dreaming off stops the periodic check, while a session that closes
  and a dream you start yourself still run.
- **Restart required while a provider key is set:** the same three groups and
  the **Dreamer** card, all of them, switching dreaming on or off included. The
  daemon reads its keys only when it starts, so while it has one, for the
  extractor, its fallback or a judge, dreams and judges keep the settings it
  started with. If a new address has another key, or none, change the key
  first, then recreate the container ([the
  command](dreaming.md#upgrading-the-extractor--bigger-local-models) is under
  *Via env*): one that is only started again keeps the key it was created with.
- **Restart required:** every other setting (Retrieval, Reranker, Cortex,
  Recall, MCP payloads and the rest). It is saved at once and used from the
  next daemon start; until then the Console shows the saved value beside the
  running one, and how to restart this daemon: `docker restart
  pseudolife-mcp-daemon` for the container (while a provider key is set, the
  command that recreates it), or stopping it and starting it again the way it
  was started outside Docker.

A value edited in the file by hand always waits for a restart, also in the
live groups.

An `ops/.env` copied from a Windows host carries CRLF line endings. Compose
reads such a file fine, but a value the shell installer read from it ended
in a CR, and `docker volume create` refused `pseudolife-mcp-bank-pg18\r` as
an invalid name (Debian 13, 2026-09-29). `ops/install.sh` and
`ops/update.sh` therefore rewrite a CRLF `ops/.env` with LF endings before
reading it — in place, keeping the file's owner-only mode, with the
original kept beside it as `ops/.env.crlf-<stamp>` (gitignored like every
`ops/.env*`) — and print one line saying so; a file already on LF is not
touched. `ops/install.ps1` reads the file line by line and needs no
rewrite.

When deploying with `ops/update.ps1` or `ops/update.sh`, an explicit assignment
to either authentication variable in `ops/.env` makes that file authoritative
for both. Inherited client token variables cannot add an unintended fallback;
the launching shell's environment is preserved after the deployment command.

## Docker runtime account

The daemon image (the Rust daemon, `pseudolife-daemon-rust`, the only one
releases publish) runs the daemon as UID/GID `10001:10001` with no effective
or permitted capabilities. It starts with a short ownership bootstrap as
root, then clears supplementary groups and permanently switches to that
account before the daemon starts: its entrypoint does this for `/data` and
its model cache `/models` (using `setpriv`), before it provisions the pinned
models. Existing root-owned state is transferred automatically, including
files an earlier root-run Rust daemon, a restore or update's model
provisioning left; file contents, non-root ownership, application code and
baked models are preserved, and symbolic links and other mounts are not
followed. A volume whose root-owned files cannot be transferred (for example
one mounted read-only) stops the start with a message naming the directory.
Install and both update modes run this entrypoint on every container start,
including daemon-only `--no-deps` recreates and the switch from the retired
Python daemon. No host
account changes are needed. Compose also enables `no-new-privileges` and
restricts bootstrap capabilities; the running daemon has no effective or
permitted capabilities.

An explicit Docker `--user` override skips ownership migration; that account
must already have access to its data and a writable home. Container metadata
still names root for the bootstrap, and `docker exec` uses that configured user
unless passed `--user`: inspect the running daemon's UID to check its runtime identity.
Backup/restore tools deliberately bypass the bootstrap using `--entrypoint`
for administrative operations.

`docker exec pseudolife-mcp-daemon pseudolife-daemon --help` lists the
daemon's own commands. An argument it does not know is refused with exit code 2
and starts nothing; the message names `pseudolife-mcp`, the client, which has
all other commands.

The PostgreSQL container (`pseudolife-mcp-postgres`) runs entirely as the
image's `postgres` account, UID/GID `999:999`, with every capability dropped
and `no-new-privileges`. Compose sets that user, so the image's root bootstrap
(ownership fix-up, then a privilege drop) never runs and nothing in the
container runs as root: not the server, not its healthcheck, and not the
`docker exec` calls that backup, restore and update make. The existing data
directory is already owned by that account, so it is used as it is, with no
ownership change. The healthcheck calls the server's own `pg_isready` binary
rather than Debian's Perl wrapper in `/usr/bin`. A data directory bind-mounted
from the host must be owned by UID 999. The image no longer carries `gosu`: a
root start (an older Compose file) drops to `postgres` through `setpriv`
instead.

On an existing install, `pseudolife-mcp update` applies these settings
itself. When the PostgreSQL container differs from the release's Compose
definition (Compose's own configuration hash for the service), it checks
first:

- that the files the container was created from still render the
  definition it runs (otherwise a restore could not bring it back, so it is
  left as it is, naming the files to put back);
- that the new definition mounts the same bank volume or bind directory at
  the same place and runs PostgreSQL on the same data directory (`PGDATA`,
  from the definition or the release image's default);
- that the data directory is owned by UID 999.

Each release's Compose files name its own PostgreSQL image,
`ghcr.io/pseudogiant-xr/pseudolife-pg:18-<version>`, so every release-mode
update to a newer release recreates PostgreSQL once on that release's image
(a short restart, beside the daemon's own); a rerun on the same release
changes nothing. Releases before 0.28.1 named the
floating `pseudolife-pg:18`, so a host kept the image it first pulled.

It pulls the release's PostgreSQL image beside the daemon's, before the bank
backup, and compares it with the running server's: the OS release, the C
library and the ICU library its collations come from, and the PostgreSQL
major. A bank's text indexes are sorted by those collations, so if any of
them differs, or cannot be read, update leaves PostgreSQL's container as it
is (its image and the rest of its definition), says why in one line, and
goes on with the daemon. Moving a bank to
another of them is a migration of its own (issue #2225), not an update. A
new PostgreSQL minor release on the same libraries moves as usual. The
bank's `vector` extension keeps its installed version: a newer pgvector
library in the image serves it unchanged, and update never runs `ALTER
EXTENSION`, so the restore path below can still bring back the previous
image. After the backup it writes the command that brings the previous
container back, recreates that one service and waits for it to be healthy
on the same cluster (the system identifier in the data directory the
running server itself names) before the daemon moves. If the new container
does not come up, update restores the previous one, waits for it to be
healthy and fails with the cause. It never runs `down`, removes a volume or
changes ownership.

A container update does not own (another Compose project, a stack
manager's stack, a database outside Docker) is left as it is, with one line
saying why; a stack manager's PostgreSQL follows the stack file it is
deployed from. The definition applied is the target release's own, from its
verified Compose bundle, and a newer release's own updater runs the update
([A newer release runs its own update](#a-newer-release-runs-its-own-update)),
so a host gets a release's PostgreSQL change on the update to that release.

An attended `pseudolife-mcp update` applies it even with no newer release,
backing the bank up first, when the daemon reports healthy before anything
changes (otherwise PostgreSQL is left as it is, with the line saying so),
and puts the previous container back if the daemon then does not recover on
the new one. On Linux and macOS an interrupt (Ctrl+C, or SIGTERM from a
service manager) during the recreate or the daemon check also ends in the
restore: a put-back the first interrupt cuts short runs once more, and a
second interrupt stops whatever is still running. An interrupt just after the
new container came up healthy checks the daemon first, and a second one
during that check leaves PostgreSQL on the new container, saying the daemon
was not confirmed healthy and printing the `/health` URL to check and the
command that brings the previous container back if the daemon does not
answer. The run then exits 128 plus the signal (130 for Ctrl+C) with the
outcome. An
unattended run applies it only when it moves the daemon to a newer release,
so on a host that updates only unattended a change waits for the next
release. An update that finishes a legacy bank import leaves the container
to the next update, and a checkout deploy (`--checkout`) updates the daemon
only. The `--json` report's `postgres` key says what the step did
(`current`, `left` with the reason, `recreated`, `restored`,
`restore_failed`, or `restore_unconfirmed` when the previous container was
recreated but an interrupt stopped the checks that confirm it), and `rollback.postgres` holds the rollback tag, the
overlay and the command that restores the previous container.

To check which definition a container runs:

```bash
docker inspect --format '{{.Config.User}}' pseudolife-mcp-postgres
```

A container on the current definition prints `999:999`.

## Experimental agent coordination

Coordination adds peer awareness and addressed mail within one bank. It is on
by default, behind bearer authentication, and does not reserve files or prevent
conflicting edits. Configure it in the daemon's `config.yaml`, then restart the
daemon; `enabled: false` turns it off:

```yaml
coordination:
  enabled: true
  awareness_limit: 5
  allowed_principals: [editor, reviewer]
  daemon_notice_principals: []
  maintainer_principals: []
  not_owner_principals: []
  audit_retention_days: 90
  wake:
    per_recipient_per_hour: 20
    urgent_per_sender_per_hour: 6
    nightly_total: 200
    fan_out_stagger_seconds: 30
    active_seconds: 60
    authority_per_sender_per_hour: 60
```

`audit_retention_days` is how long the [audit log](#audit-log) keeps each event:
a whole number of days, default 90, and `0` keeps the log forever.

`wake` caps the rings the daemon decides at send (schema v49; see
[park records and the wake decision](#park-records-and-the-wake-decision)).
A ring can start an unattended model turn, so rings and Codex attention
decisions are limited. A lease grant rings for its one message; the caps in this
section hold for the rest:

- `per_recipient_per_hour` (20) counts the rings to one address, except those
  for a signed maintainer message, mail from the project's conductor or a
  lease grant. It is the figure the Claude Code Stop hook already used; the
  hook's own limit counts every wake.
- `urgent_per_sender_per_hour` (6) bounds the `urgent` flag.
- `nightly_total` (200) is a rolling day of rings across the bank, with the
  same exceptions.
- `fan_out_stagger_seconds` (30) spaces the rings from one sender's burst.
- `active_seconds` (60) is the window in which a recipient's own last board
  action makes ordinary mail `hinted` rather than rung.
- `authority_per_sender_per_hour` (60) bounds a verified project conductor's
  rings and legacy maintainer-principal urgent rings.

Conductor mail takes the maintainer wake path even without `urgent`: it
bypasses peer need/activity gates, the per-recipient and nightly caps, and
fan-out staggering. Signed maintainer mail keeps its separate
`maintainer.maintainer_per_recipient_per_hour` budget (30 by default). The
conductor default is an unmeasured starting budget: five broadcasts to eleven
sessions plus five individual follow-ups per hour. Explicit settings are
preserved (see [Reopening a done park](#reopening-a-done-park)). Unparked
Codex urgency takes capped attention first, with unknown host turn state.

The values are whole numbers; a cap of 0 stops the rings it counts (or never
honours `urgent`), and `active_seconds` is at least 1. So with `nightly_total: 0`
a signed maintainer message, the project's conductor and a lease grant still
ring. Over a cap the send answers
`capped` with the cap's name. A ring the board carries through T3 Code also
passes a fixed cap of 12 notices an hour per session and per T3 thread
(`capped`, reason `host_cap`; see [Sessions run in T3 Code](#sessions-run-in-t3-code)).

`nudge_interval_seconds` is retired (2026-10-02): it bounded an hourly ring
to an idle session that had not parked, and plain mail no longer rings such a
session at all. A config.yaml that still sets it loads as before and the key
does nothing; it is no longer reported on `/health` or by `pseudolife-mcp
doctor`.

Wake is on by default and policy-gated (maintainer decision, 2026-09-28), so
the caps, with the exceptions above, are the guarantee, not the usual rate.
`/health` reports the caps in
force, and `pseudolife-mcp doctor` prints them beside each registered
client's wake path: `stop_hook` for Claude Code, `doorbell` for Codex. Each
path reads:

- `on`;
- `off` with the setting that turned it off;
- for Codex also `off (no codex CLI)`, `off (PSEUDOLIFE_WRITER_ID is not
  codex)` and `off (no bearer token)`, since the shim arms the doorbell
  only as the codex writer with a bearer;
- for Claude Code `off (plugin not installed)` / `off (plugin disabled)`,
  since only the plugin carries the Stop hook.

The hooks and the shim read these switches trimmed and case-insensitively,
and a blank value is unset. The client-side switches are:

- `PSEUDOLIFE_AGENT_COORDINATION=0`, the master off switch for that client;
- `PSEUDOLIFE_AGENT_WAKE_HOOK=0`, the
  [Stop hook](#waking-an-idle-claude-code-session-the-stop-hook);
- `PSEUDOLIFE_CODEX_DOORBELL=0`, the [Codex doorbell](#codex-doorbell).

`awareness_limit` must be an integer from 1 to 20 and caps peer summaries. Existing
episodes have no trustworthy project/task or principal fields, so unregistered
peers are shown with unknown scope and host capability. Titles do not establish
identity. Last reported activity comes from attributed writes; an open episode
does not prove a process is running. Refresh awareness before shared-resource
work and on resume.

The allowed names are principals from the bearer-token configuration above.
Without the key only `default`, the singular `PSEUDOLIFE_MCP_TOKEN` principal,
is admitted: principals of a `PSEUDOLIFE_MCP_TOKENS` map are separately
trusted identities and join the board only when listed (an explicit list
replaces the default; include `default` to keep it). An upgrade that already
authenticates clients through a map therefore finds them off the board until
they are listed. On the default setting, a shim whose bearer is unlisted
leaves coordination off at startup without an error, and memory keeps working;
with `PSEUDOLIFE_AGENT_COORDINATION=1` it shows a coordination-unavailable
hint instead. `pseudolife-mcp doctor` names this cause in its `board` line
(`off - this token's principal is not in coordination.allowed_principals;
...`; [Codex CLI and desktop](#codex-cli-and-desktop)).

Mailbox operations require PostgreSQL, configured bearer authentication and a
registered adapter's private instance credential. Two sessions sharing a
principal still need distinct adapter identities. A public agent ID, episode
handle or task label never grants mailbox access. Clients lacking a
per-session credential-injecting adapter can use awareness, but cannot send,
receive or acknowledge another instance's mail.

Awareness is gated on the same `coordination.allowed_principals` list: a
bearer whose
principal is not listed sees no peers and no awareness section in its
briefing, and with no bearer token configured there is no principal to list,
so the board stays dormant on an open loopback install: no awareness, no mail
and no startup check-in. The installers mint a token, and refuse an install
that would have none; see [Turning the board on](#turning-the-board-on).

`daemon_notice_principals` (default empty) names the principals that may
post a board notice as the daemon itself through `POST /api/daemon-notice`:
the unattended updater's "updated" or "held off" notice (see
[unattended daemon updates](#unattended-daemon-updates-on-headless-hosts-updatesunattended_daemon)).
It is a separate list because `allowed_principals` admits `default`, the
principal every ordinary session uses, and a notice that reads as the
daemon's must not be something any session, or an agent steered by text it
has read, can send. While it is empty every such notice is refused, and
the refusal names this key. To turn the notice on, give the scheduled run
its own principal: a `PSEUDOLIFE_MCP_TOKENS` entry `<token>:updater` in the
daemon's environment (the map works beside the singular token), `updater`
in `daemon_notice_principals` and in `allowed_principals` (the run reads
the board as well; an explicit list replaces the default, so write
`[default, updater]` to keep your sessions on it), and that token as the
scheduled run's bearer. The reserved `daemon` principal is never admitted
as a caller, whatever either list says, and each notice carries a line
naming the principal that posted it.

`maintainer_principals` (default empty) names the principals whose board
mail speaks for the maintainer: their `urgent` mail reopens a done park (see
[Reopening a done park](#reopening-a-done-park)). It is a separate list for
the same reason as `daemon_notice_principals`: `default` is every ordinary
session's principal, so the daemon refuses to load a config that names
`default` or `daemon` here. A principal that agent sessions share, such as a
per-harness `claude-code` or `codex` token-map entry, is no maintainer
identity either: listing it would let every such session reopen any done
park. Give the maintainer's own client a `PSEUDOLIFE_MCP_TOKENS` entry of
its own, list that principal here and in `allowed_principals`, and keep its
bearer out of agent sessions.

`not_owner_principals` (default empty, schema v59) names the principals
that are someone else's rather than the bank owner's, environment principals
and paired machines alike. Every
principal is the owner's unless it says otherwise: the `PSEUDOLIFE_MCP_TOKENS`
names and `default` (for `PSEUDOLIFE_MCP_TOKEN`) unless listed here, and
every machine invited with `pseudolife-mcp invite` unless it was invited with
`--someone-else` (a re-invite keeps what the name was; `invite <name> --mine`
undoes a mistaken `--someone-else`). A name listed here is someone else's
whatever its invite said. A Console holding an owner principal's token shows the
board mail of all the owner's principals (see
[whose mail the Console's Board shows](#whose-mail-the-consoles-board-shows)).
List a name here when its token belongs to someone else: before `invite`
existed, the token map was the way to give someone a token. The key is set
in `config.yaml` only: `POST /api/config` refuses it, since every
environment principal can call that route. The daemon reads it at its next
start. It changes what the Console's
Board shows, which sessions may send the board's T3 Code notices
([Sessions run in T3 Code](#sessions-run-in-t3-code)) and who the
maintainer's side of the Console serves; such a principal keeps every other
right it had.

The installed shim starts its adapter (for Codex, its per-thread registry) by
default when it holds a bearer token (`PSEUDOLIFE_MCP_TOKEN` or
`PSEUDOLIFE_MCP_TOKEN_FILE`) and the daemon serves that bearer the board; it
asks at startup and otherwise stays quiet. A question the daemon does not
answer (no connection, a timeout, a 5xx, 408 or 429) is not a no: the shim
asks again in the background on the registration retry schedule below. A
Claude Code session's shim registers once the answer is yes, and stays quiet
if it is no. A Codex shim builds its per-thread registry once the answer is
yes, and each thread's first result after that carries a one-time note that
the board works, since the instructions carried no check-in; until then a
board write is refused with the retry message and memory calls go out as
usual. A later no keeps the quiet default (no registry, no warning, no
note), except that an explicit `PSEUDOLIFE_CODEX_DOORBELL=1` then says once
on stderr that the doorbell is off. `PSEUDOLIFE_AGENT_COORDINATION=0`
(any value but `1`, `true`, `yes` or `on`) turns it off for that client, and
`=1` skips the question and reports any refusal on stderr.

The startup check-in follows the board. The daemon serves the hook text
(`GET /api/hook/coordination-start`) only where the board is on for that
bearer: enabled, authenticated, a listed principal, PostgreSQL. The plugin
hook and the installers' `pseudolife-mcp briefing --coordination` hook print
what it serves, and the shim appends a compact check-in to the MCP
instructions only when its adapter is up. The daemon cannot see whether a
client has an adapter, so a check-in can still reach one that cannot complete
it: a client connected over HTTP without the shim whose hooks hold a token; a
client that opted out only in its MCP env block (set the opt-out where the
hooks see it too, since they cannot read that block); and a Docker install
wired by `ops/install-hook.*`, whose `docker exec` check-in asks with the
daemon container's own token. The check-in tells the agent to say so and
continue when the tools are unavailable.

Since 2026-09-28 the check-in also says when a message is due, not only
how to send one (a review of six sessions had found 15 status updates, 9
peer lists and 7 receives against no sends until a human asked for one). It
carries two field-neutral rules, the two of five candidates that changed
decisions in `evals/coordination_checkin_bench.py` (since deleted; see
`evals/README.md`):
before using something shared, look for whoever holds it or has it
booked, and if someone does, message them that you are next, even when
their status says when they expect to finish, because a status line is not
a queue (if the board shows it free, use it and say so in your status); and
keep your status true (what you hold, what you wait on, when you expect to
finish). The Codex form, inside its
512-character MCP-instructions budget, carries the first, bounded the same
way. An install's own
words for its shared things (a suite lock, a GPU, a style guide, an API
quota) belong in the daemon's `<data_dir>/hook-instructions.md`, which the
memory hook serves after its core (3.5 KB cap, see
[Startup memory policy](#startup-memory-policy-memory_policy) below);
[`examples/hook-instructions.md`](../../examples/hook-instructions.md) is
one host's copy (suite and GPU status words, the lease holder, a
pre-flight before a full run). For the Docker install the file goes into
the daemon's data volume (`/data` in the container). The hook reads it at
every session start, so no restart is needed:

```bash
docker cp examples/hook-instructions.md pseudolife-mcp-daemon:/data/hook-instructions.md
```

`evals/coordination_checkin_bench.py` measured whether the text moves the
send/no-send decision on the frozen Python engine (see `evals/README.md`; it
was deleted on 29 November 2026 with the other frozen Python evals).

Optional `PSEUDOLIFE_AGENT_LABEL`, `PSEUDOLIFE_AGENT_PROJECT` and
`PSEUDOLIFE_AGENT_TASK` provide explicit display and relevance fields. For
clients other than Codex, set `PSEUDOLIFE_AGENT_STATE` to a private file
outside the repository for deliberate mailbox resume. Each concurrent adapter
needs its own state file; sharing one does not create a second identity.

Claude Code sessions use `PSEUDOLIFE_AGENT_STATE_DIR` instead, a private
directory. When the installers register Claude Code with a token file, they
set it beside the token to `~/.pseudolife-mcp/claude-code-agents`, keeping a
value the registration already has (see [Turning the board
on](#turning-the-board-on)); a registration made by hand sets it itself. The
shim keys one state file under it by the `CLAUDE_CODE_SESSION_ID` Claude Code
launches it with, so concurrent sessions never share one and `claude --resume
<id>` returns to the session's address. That id is fixed for the shim's
lifetime: `/clear`, compaction or an in-session `/resume` keeps the running
shim and its address. `claude --continue`, or `--resume` without an id, may
launch the shim with the process's startup id instead of the resumed one, and
the session then gets a new address. So may T3 Code when it continues a
thread on a fork of the session; there the board refuses mail to the
earlier address with the new one and moves its waiting mail (see "A
thread's earlier address" under [Sessions run in T3
Code](#sessions-run-in-t3-code)).

A state-backed address registers as resumable and is kept for seven days after
its last activity or lease (longer while a retained message names it), so the
board holds about a week of sessions; a session resumed after its address was
removed registers a new one and keeps the old state file with a `.stale`
suffix. Without a state file or directory, each launch gets a new address,
registered as not resumable and retired an hour after it goes quiet. Never
infer recovery from a title, checkout directory or implicit host resume.
Credentials stay in that private file and adapter headers, not model arguments
or memory entries.

The adapter also keeps a per-turn digest: the daemon's `attach` and
`heartbeat` answers preview the five oldest pending messages (sender label,
one-line excerpt) beside the pending count, and the adapter renders them once
behind a watermark that moves only when the text changes. With a host session
id — `CLAUDE_CODE_SESSION_ID` for Claude Code, the thread id for Codex — the
digest is written to `~/.pseudolife-mcp/digests/<sha256(id)>.txt`
(`PSEUDOLIFE_DIGEST_DIR` overrides the directory; set it identically for the
hook's environment, which cannot see the MCP env block;
`PSEUDOLIFE_PLUGIN_DIR` is the daemon-side counterpart, naming the plugin tree
whose hook scripts `/health` digests — the image sets it to its own copy).

The plugin's coordination UserPromptSubmit hook prints the digest only when
the watermark passed the shared `.seen` marker; the tool-result hint uses the
same marker, so a change is delivered once and a quiet turn adds nothing.
After a resume, compaction or `/clear` the conversation has lost the digest it
saw: SessionStart writes a `<key>.reprint` flag naming the marker it found,
and the next prompt prints the digest again unless a wake or a hint showed it
since. While mail stays pending and unchanged, a one-line reminder rides every
tenth tool result.

A Claude Code subagent runs inside its parent's shim, so a tool result may be
the subagent's: while the plugin's SubagentStart/SubagentStop hook keeps a
`<key>.sub-<agent_id>` marker beside the digest (start to stop, ignored after
`HOOK_CHILD_TTL`), the hint and the reminder wait and `.seen` is left alone,
so a subagent's call never spends the parent's mail; the prompt hook still
delivers it (the Stop hook only mail that rang), and so does the parent's
first tool result after the subagents finish. A parent that gets no prompts
therefore sees plain mail only once its subagents stop.

The file is removed when the shim exits; a session id without an adapter (or a
host that exports none, such as the app-level MCP servers Claude Desktop
launches from `claude_desktop_config.json`) gets hints only. Desktop's Code
tab runs Claude Code, whose per-session stdio shim does receive the id. That
shim serves the session's calls only while Desktop's app-level entry has a
different name, so the installer names that entry `pseudolife-desktop` (see
[Claude Desktop](providers.md#claude-desktop)).

Claude Code hooks see the current session id, which `/clear` and an
in-session `/resume` change, while the shim keeps the id it was launched with.
The plugin's session hooks therefore keep the shim's digest key once per
Claude Code process, in `claude-<CLAUDE_PID>.host` beside the digests, and
the prompt hook reads through that record while it is confirmed for the
current session. `CLAUDE_PID` is the Claude Code process id, which Claude
Code v2.1.214 and later export to hooks; older versions keep the per-session
key. The record passes to the next session only through a handoff that the
SessionEnd hook binds to the process's creation time. A record left by a
process that exited, even one whose PID was reused, is never followed, and a
host that cannot report a creation time falls back to the per-session key.
After `/clear`, compaction or a resume, the current digest prints once more.
A `--continue` launch whose shim got the startup id cannot be mapped, since
no hook ever sees that id; such a session gets hints only.

### Turning the board on

A default `ops/install.sh` / `ops\install.ps1` run turns the board on:

1. When neither `PSEUDOLIFE_MCP_TOKEN` nor `PSEUDOLIFE_MCP_TOKENS` is set in
   `ops/.env` or the installer's environment, it writes a random
   `PSEUDOLIFE_MCP_TOKEN` to `ops/.env`, makes that file owner-only, and never
   prints the value. The daemon's `default` principal is on the default
   `allowed_principals` list.
2. It writes an owner-only token file per client it wires, in the
   [folder of this bank](#token-files-stored-for-an-address)
   (`~/.pseudolife-mcp/banks/<key>/claude-code.token`, `gemini.token` and so
   on). A `PSEUDOLIFE_MCP_TOKENS` map entry for that client's principal
   (`claude-code`, `gemini`) wins over the singular token. List a map's
   principals in `allowed_principals`.
3. It registers Claude Code with `PSEUDOLIFE_MCP_TOKEN_FILE` (re-read on every
   call, so a rotation needs no restart), `PSEUDOLIFE_MCP_DAEMON_URL` and
   `PSEUDOLIFE_AGENT_STATE_DIR` (`~/.pseudolife-mcp/claude-code-agents`, which
   keeps a resumed session's board address), and Gemini CLI with the first two.
   Codex, Claude Desktop and Google Antigravity get their own credential
   files.
4. With the Claude Code plugin, it sets `PSEUDOLIFE_MCP_TOKEN_FILE` and
   `PSEUDOLIFE_MCP_DAEMON_URL` in the `env` block of `~/.claude/settings.json`.
   The plugin's hooks read the Claude Code process environment, not the MCP
   registration, so without it they are refused; beside a Codex connection
   file they also refuse a token file without the matching URL. It leaves that
   block alone when it, or the installer's own environment, already sets
   `PSEUDOLIFE_MCP_TOKEN` or `PSEUDOLIFE_MCP_TOKEN_FILE`, or names another
   bank, and never replaces a URL already there.

An existing install gets the same by re-running the installer. After it
upgrades the shim behind an existing Claude Code registration, it adds the
three settings to that registration in place (a backup of `~/.claude.json`
is taken first) and keeps any credential the registration already has; restart
Claude Code sessions to load them. A custom or HTTP registration is left alone
with a warning: a token-gated daemon refuses an HTTP registration, which cannot
carry a token file, so register the stdio shim instead. The installer reads an
existing Gemini CLI registration in Gemini CLI's own settings file
(`~/.gemini/settings.json`, or the one under `GEMINI_CLI_HOME`) and keeps it,
also when it names another bank. It changes only how the entry starts the client
(`command`, `args` and `cwd`), and only when that is an old launcher of
Pseudolife. If the entry has no token for this computer's bank, or the file
cannot be read, the installer leaves both as they are and names the fix.
If an earlier installer replaced the entry, [restore it in Gemini CLI](providers.md#gemini-cli).

<a name="missing-launcher"></a>

**If the installer says `pseudolife-mcp` is no longer on disk**, it leaves
the Claude Code, Codex or Gemini CLI entry in place and exits with code 5
if you requested that app. Edit the entry in place to keep your settings.
Set `command` to the path the installer prints. If `cwd` or
`PSEUDOLIFE_MCP_TOKEN_FILE` points to a missing folder or file, correct
the path. Update `PSEUDOLIFE_MCP_DAEMON_URL` if the bank moved and set
`PSEUDOLIFE_MCP_NO_SPAWN` to `1` if asked.

If the entry names a numbered version under `runtimes`, the installer
backs up the file, sets `command` to the installed launcher and removes
`cwd`, even if that version is gone.

The installer's final ladder and `pseudolife-mcp doctor` (its `board` field,
run from the registered command's environment) print one line: `on - token
present, principal allowed`, or `off - ` and the daemon's reason. The reason
comes from the `X-PL-Board` header on `GET /api/hook/coordination-start`
(`disabled`, `authentication_required`, `unauthorized`,
`principal_not_allowed` or `coordination_requires_postgres`).

An install can no longer keep the board off by minting no token. An install
needs a bearer token, because the installer and `pseudolife-mcp update`
check the Rust daemon, the only daemon an install runs, with an
authenticated read. So both installers refuse `--no-token` (`-NoToken`), and
`--transport http` (`-Transport http`) while no token is set (in `ops/.env`
or the installer's environment), naming the fix and starting nothing. A
client-only install refuses `--no-token`, `--no-token=0` and
`--transport http` too, because the token is the remote daemon's
([Installer refusals](install-and-move.md#installer-refusals)).

An earlier run that recorded `--no-token` in `ops/.env` replays it on every
rerun until a run passes `--no-token=0` (`-NoToken:$false`), which clears it
and mints a token; `--transport shim` (`-Transport shim`) clears a recorded
`--transport http` the same way. A run that clears one but not a recorded
other is still refused, and a refused run clears nothing, so pass both when
in doubt. The native client, the only client the installers install, needs
no Python to mint one. No installer option removes a token that is already
configured.

### Coordination diagnostic quickstart

Run `pseudolife-mcp doctor --host codex` (or `--host claude-code`) from the
registered command's environment. The `coordination` snapshot separates
daemon reachability, bearer admission, saved-instance registration, advertised
tools and configured wake. `ok` covers the runtime and MCP check, an extractor
that dreams can reach, and hooks that you allowed or installed
([Troubleshooting](troubleshooting.md#start-here) says when a machine without
them stays ok); selecting `--agent-state` additionally requires successful
registration verification.
`generic` reports unsupported idle wake and next-turn pull; `claude-desktop`
reports no per-conversation mailbox. A healthy endpoint or configured doorbell
does not establish enqueue, host wake, receive or ack.

To verify an existing mailbox without attaching or modifying it, pass
`--agent-state <private-saved-instance.json>`. Doctor uses a nonce proof through
the context endpoint's `read_only` mode, checks a version-2 file's bank/principal
binding and never transmits its instance credential. A missing or invalid file,
rejected bearer, changed binding, unavailable bank or older daemon without this
capability remains a separate diagnostic. A file registered under a principal the daemon no
longer maps this login to reports `principal_changed`: it needs no repair, since
the shim registers a new address at its next start. Cold storage is not initialized by
this check. Saved state and client settings are preserved; default doctor never
registers, receives, acknowledges or starts a daemon.

For a complete **fixture** proof, explicitly select a disposable PostgreSQL
server with pgvector and CREATE/DROP DATABASE permission, then run:

```sh
PSEUDOLIFE_TEST_DATABASE_URL='postgresql://fixture@127.0.0.1:6543/postgres' pseudolife-mcp doctor --disposable-proof
```

In PowerShell set `$env:PSEUDOLIFE_TEST_DATABASE_URL` to that disposable
fixture DSN before running the same command. There is no configured-bank or
bench-server fallback.

The command needs the `pseudolife-daemon` program and its embedding model
where it runs. A normal install has both only in the daemon's container, so
run it there, with a DSN that the container can reach:

```sh
docker exec -e PSEUDOLIFE_TEST_DATABASE_URL='postgresql://fixture@<host>:6543/postgres' pseudolife-mcp-daemon pseudolife-mcp doctor --disposable-proof
```

The proof starts a second daemon in that container, with a second copy of the
model, and the two share its memory limit (6 GB by default). Going over it
restarts the daemon you use, so raise `PSEUDOLIFE_DAEMON_MEM_LIMIT` first, or
run the proof when nobody works with the bank.

The command creates a fresh tagged bank, starts the installed native daemon
on it, and uses its real authenticated HTTP API and the adapter to enqueue,
observe a hint or synthetic listener ring, receive and acknowledge, then
drops only the bank it created. It never reads saved client settings or uses
production agents. Console fixture state lives in the proof's temporary
directory.

The JSON reports individual stages and successful fixture removal.
`harness_ack` is acknowledgment by the test harness; `host_delivery` and
`model_ack` remain `unverified`. Actual host acceptance still needs a
separately isolated supported-client session.

`--timeout` bounds the async proof, excluding synchronous bank/schema setup
and cleanup; shutdown can extend that budget. Cleanup uses fresh admin
connections to the explicitly selected fixture server, with a separate
300-second DROP statement budget per attempt (two attempts). If both attempts
fail, the report includes `fixture_removed: false`, the exact generated
`fixture_bank` and a `DROP DATABASE` instruction for that owned bank only.

### Waking an idle session: `pseudolife-mcp wait-mail`

Mail reaches a recipient on its next Pseudolife tool call or prompt; nothing in
MCP can start a turn in a session that has gone idle, so the host has to.
`pseudolife-mcp wait-mail` gives the host something to wake on: it blocks until
the daemon rings this session for mail nothing has shown yet, prints the mail
and exits. Plain mail never ends the wait (maintainer decision 2026-10-02):
the daemon rings a parked session for mail that clears its need, any
idle session for `urgent` mail, and either for a signed maintainer message, mail
from the project's conductor or a lease granted to it
([the wake decision](#park-records-and-the-wake-decision)), so park before you
wait.

```sh
pseudolife-mcp wait-mail [--session-id ID | --digest PATH] [--timeout SECONDS] [--interval SECONDS]
```

It keys the coordination digest the way the shim does (`--session-id`, a Codex
thread id for instance, else `CLAUDE_CODE_SESSION_ID`; `PSEUDOLIFE_DIGEST_DIR`
applies); `--digest` names the file outright and accepts only a digest's own
`<64 hex digits>.txt` name. After `/clear` changes the session id, it follows a
`claude-<CLAUDE_PID>.host` record of the shim's spawn-time key for this Claude
process if one exists and its second line confirms it for the current session
(the SHA-256 of its id); without one, a waiter armed after `/clear` finds no
digest.

It needs no daemon connection, token or network. Each check is a `stat` of
the digest and of the `<key>.ring` marker beside it (every 2 s by default);
the files are read only after the adapter rewrites one. It reads the ring
marker the way the
[Stop hook](#waking-an-idle-claude-code-session-the-stop-hook) does: the
adapter writes it when the daemon decides a ring (line 1 the digest
watermark the ring is for, line 2 the decision and reason), and only a
regular file holding a `rung` decision counts.

It fires when that marker's watermark is past the shared `.seen` marker, the
digest's watermark is past it too and the digest lists pending mail. So a
ring that arrived while the agent was busy fires at once, while a ring whose
mail a prompt hook, tool-result hint or earlier wake already showed does not,
and plain mail keeps it waiting (the mail is still pending at the next turn).
On firing it prints the digest body verbatim on stdout, agent-origin framing
included. It then advances `.seen` to the digest's watermark so neither the
hook, the hint nor a re-arm repeats it, and appends a `wait` line to
`ledger.log` whose sixth column is the ring's decision and reason.

Exit codes (diagnostics go to stderr):

- `0`: a ring.
- `3`: timeout (default 4 h, at most 24 h). Re-arm.
- `2`: nothing to wait on. The cases: no session id; no digest file (the adapter
  writes it when it attaches: at shim start in Claude Code, on a thread's
  first `memory_*` call in Codex); a file that disappeared because the shim
  exited; a file that cannot be inspected when armed (a later read error is
  retried); a stdout that cannot take the mail (left unmarked); or a bad
  argument.

The adapter refreshes the digest on its 20 s heartbeat and writes the ring
marker at the ring's `ring_at`, so a waiter fires up to about 22 s after a
send rings (later for a staggered fan-out burst). A marker write the
filesystem refuses (on Windows, a reader holding the file open) is retried at
each heartbeat while the rung mail is pending and unshown, which adds up to
one heartbeat. It also rewrites an unchanged digest every hour, without
moving the watermark, so the day-old sweep another adapter runs at start
never takes a long-idle session's file.

Each waiter owns a separate `<key>.<uuid32hex>.wait-armed` marker containing
its owner token and a listener epoch renewed on each poll. The adapter
aggregates unexpired listener records and reports that evidence to the daemon
at attach and heartbeat. Exit clears only the waiter's own marker, so one
waiter's exit does not disarm another; adapter teardown leaves these records
alone. An interrupted process's evidence expires within 60 seconds.

A Claude Code session with the plugin needs no waiter: the
[Stop hook](#waking-an-idle-claude-code-session-the-stop-hook) listens for as
long as the session stays open. In T3 Code the session stays open only
until T3 releases it, and a background waiter is one of the things that
keeps it ([Sessions run in T3 Code](#sessions-run-in-t3-code)); on a session
the board rings through T3 the shim writes no ring marker, so a waiter there
only keeps the session attached and returns at its timeout. Without the
plugin's Stop hook (a hook-only
install, or the hook turned off), the agent arms it with the Bash or
PowerShell tool and `run_in_background: true`. Claude Code reports the exit
as a task notification, which starts a turn even in an idle session (observed
on Claude Code 2.1.280, 2026-09-23):

1. After registering with `memory_agents`, arm one waiter; keep exactly one
   armed.
2. On exit `0`: `memory_message` receive, act, acknowledge each `message_id`,
   then re-arm. On `3`: re-arm. On `2`: read the stderr line, fix what it
   names (in Codex, make one `memory_*` call first) and re-arm once; if it
   persists, continue pull-only.
3. Before ending a turn that waits on a peer, make sure a waiter is armed.

Claude Code stops a `run_in_background` command at the tool's own `timeout`
(30 minutes by default, at most 2 hours unless `BASH_MAX_TIMEOUT_MS` raises
it, read in the 2.1.286 and 2.1.287 bundles on 2026-10-05) and re-invokes the
session, so a four-hour `--timeout` never runs out on its own: pass the tool's
largest timeout and a `--timeout` just under it (`--timeout 7000` with a
7,200,000 ms tool timeout), and re-arm on that exit as on a timeout. Where
Codex supports its doorbell, that is its durable host path. Where the host
provides neither path, record `next-turn-only` in the park or status: a
durable park is not evidence of a durable listener.

Arm it from the main conversation: a command started by a foreground subagent
ends with that subagent's final response, and `-p` runs end background commands
shortly after their final result. When `pseudolife-mcp` is not on the shell's
`PATH`, call the launcher by its full path
(`~/.local/share/pseudolife-mcp/bin/pseudolife-mcp`, or
`%LOCALAPPDATA%\pseudolife-mcp\bin\pseudolife-mcp.exe` on Windows; see
[The native client](#the-native-client)). In Claude Code's auto mode a
classifier reviews each such command, and in one 2026-09-23 session it refused
a long-running waiter script from the home directory as persistence (it allowed
the same script in another). The recommended setup is a narrow allow rule,
`Bash(pseudolife-mcp wait-mail *)` (and `PowerShell(pseudolife-mcp wait-mail *)`
on Windows), which also matches the bare command: auto mode resolves narrow
shell rules before the classifier runs, while it drops broad ones such as
`Bash(python*)` and every rule naming the Monitor tool, so arm the waiter as a
background Bash or PowerShell command, not a Monitor. Setting
`autoMode.classifyAllShell` suspends even narrow rules. Codex never starts a turn
when a background command exits, so run it there only in the foreground: a
background run would advance `.seen` with nobody reading its output. A Codex
thread is rung only while its shim declares a ring path, which it does when
the [Codex doorbell](#codex-doorbell) is configured; the waiter's lease then
arms the ring even after the doorbell has turned itself off. With
the doorbell off (`PSEUDOLIFE_CODEX_DOORBELL=0`, or no codex CLI found) the
daemon never rings the thread, so a waiter there only times out.
Acknowledging some messages while a waiter is armed, and leaving others pending,
rewrites the digest and fires once, the same way the tool-result hint
re-delivers a changed digest.

### Leases: `pseudolife-mcp lease`

Awareness and mail say who is working on what; they do not stop two agents
starting the same GPU job or full test suite at once. A lease does: a named,
expiring hold on a shared resource, taken around any command.

```sh
pseudolife-mcp lease run NAME [--expect DURATION] [--ttl SECONDS] [--purpose TEXT] [--no-board] [--timeout DURATION] -- COMMAND [ARGS...]
pseudolife-mcp lease hold NAME --while-pid PID [--expect DURATION] [--ttl SECONDS] [--purpose TEXT] [--worktree PATH] [--no-board] [--timeout DURATION]
pseudolife-mcp lease check NAME [--json] [-- COMMAND [ARGS...]]
pseudolife-mcp lease list [NAME] [--json]
```

What excludes is an OS file lock, `~/.pseudolife-mcp/locks/lease-<NAME>.lock`
(`PSEUDOLIFE_LEASE_LOCK_DIR` overrides the directory; characters outside
`A-Za-z0-9._-` become `_`, plus a short hash of the name). The OS releases it
the moment the holding process exits or dies, so a crash leaves nothing stale.
With a bearer token (`PSEUDOLIFE_MCP_TOKEN` or `PSEUDOLIFE_MCP_TOKEN_FILE`) and
a daemon whose board is on, the board mirrors the lock: the run registers a
short-lived address (retired an hour after its last activity), queues for
`NAME` in arrival order, reports its position and the holder on stderr about
once a minute, then takes the OS lock and runs the command, renewing the board
lease every third of `--ttl` (default 120 s, from 30 s to a day). When a lease
frees, the head of the queue has 300 s to take it before the board passes it
on. `--expect` sets the expected end the board shows, counted from the grant
and marked stale once past; every call repeats the same value, which leaves it
alone. `--purpose` says what the lease is for.

Without a token, with the daemon unreachable, the board off or refused for this
bearer, or with `--no-board`, the run says once why and waits on the OS lock
alone: polled every 2 s, not in arrival order. The board never stops a command
from running: a board that keeps failing for two minutes is dropped the same
way, and a renewal that finds the lease lost warns once while the command
continues under the OS lock. A lock held by something the board does not show
(a `--no-board` run) delays a board holder until it is freed.

When `lease run` finishes without having acquired a board lease, stderr
ends with `lease: LOCAL LOCK ONLY: command exited <code>; board lease was not acquired for '<name>' (<reason>).`
The exit code is still the command's own result; that closing line means
only the local OS lock protected it, with no board queue or lease.

The command inherits the terminal and the environment, plus
`PSEUDOLIFE_LEASES_HELD` (comma-separated names, appended to any inherited
value). Exit codes:

- the command's own;
- `75` when `--timeout` (`90`, `90s`, `20m`, `2h`, `7d`) expired before the
  lease was held, and the command did not run;
- `128+N` when stopped by signal N (`130` Ctrl-C, `143` SIGTERM, `129`
  SIGHUP);
- `64` for a run nested inside a run of the same lease (its name is in
  `PSEUDOLIFE_LEASES_HELD` while that lease's lock is held), which would
  otherwise wait for itself forever;
- `2` a usage error;
- `71` an unusable lock file;
- `126` or `127` a command that cannot start or is not found.

A stop never releases the lease under a running command. Ctrl-C reaches the
command too, so it first gets 10 s to clean up on its own; SIGTERM or SIGHUP
sent to the `lease` process is forwarded to it. After that it is interrupted
(POSIX only), terminated and killed, 10 s apart. The `lease` process holds
the lock, not the command: kill it outright (SIGKILL, Task Manager) and the
lock goes while the command may run on. On a case-insensitive filesystem,
names that differ only in case share one lock file, which can only make one
wait for the other.

`lease hold NAME --while-pid PID` is the lease for a process the command did
not start and cannot wrap: a launcher starts a detached server, then starts a
hold that lasts as long as the server's pid does. The order is the reverse of
`run`, because the process already owns the resource: the OS lock first (a
lock another process holds is waited for, or given up on at once with
`--timeout 0`, exit `75`), the board second, and both are released when PID
exits, or when the hold is stopped (`128+N`), which leaves PID running.
`--worktree` names the checkout in the notices below, by its name, never its
path (a path names the OS user); `--expect` is the expected end the board
shows. All board traffic (the lease, its renewals, the notices below, the
release) runs on a thread of its own after the OS lock has moved, so a slow
or failing daemon never delays the lock; the release side gets 20 seconds,
after which the board record is left to lapse at its ttl.

`evals/qwen_server.ps1` uses it around the bench server: `Start-Qwen` refuses to
launch while `lease check gpu` says the lease is held (beside its VRAM
busy-check, which stays the guard against anything that takes no lease), and
right after it launches a server it holds `gpu` for that server's pid, so the
lease covers the model load. It checks the hold a moment later and says so if
the hold could not take the lock (another process got it since the check) or
could not run. It runs the `pseudolife-mcp` on PATH. Only a checkout that
still has the deleted Python package runs that first
(`$env:PSEUDOLIFE_LEASE_PYTHON`, else the checkout's `.venv`, else `python`
on PATH, each as `-m pseudolife_memory.cli`).

`lease check NAME` is the launch gate for an orchestrator, in place of watching
process CPU: it prints the local lock's state and the board's holder with the
expected end, and exits `0` when the lease is free, `1` when it is held, and
`70` when the check itself failed, which a gate must not read as held
(`--json` for one report).

It is held when the local lock is held, or when the board shows a holder.
The one exception: a `lease hold` or suite mirror whose board label carries
this lock directory's instance id (`lease-hold@<id>`; the id is 12 random hex
digits in `instance.id` beside the locks, so no host or user name reaches the
board) beside a free local lock outlived its process (killed outright), is
shown as stale, and lapses at its ttl. Any other board holder, such as a
session that claimed the lease with `memory_agents`, a `lease run`, or a hold
from WSL or another machine or account, counts as held until it is released
or lapses, since no local lock can speak for it.

For `full-suite` it probes the test suite's own lock (`full-suite.lock` and its
slots, with the holder record's pid, worktree and start time), since that file
is the truth for a full run. It also reads the lease's own lock
(`lease-full-suite.lock`, or `lease-full-suite_<machine>-<hash>.lock` for
`full-suite@<machine>`), so `lease hold` or `lease run` of the suite lease
reserving the machine, for reproduction work say, reads as held too. A run with
`PSEUDOLIFE_SUITE_LOCK=off` takes no lock, so no check sees it.

Given a command after `--`, the check is the gate itself: it prints the same
report, then runs the command only when the lease is free and exits with the
command's own status. A check that reports and leaves the obeying to the caller
is easy to defeat: in `lease check full-suite; cargo build` the `;` starts the
build whatever the check said. When the lease is held, the command does not
run, one stderr line says so and names the next step, and the exit is `75`,
so a refusal is never read as the command's own `1`. A failed check runs
nothing and exits `70`. A command's own `70` or `75` passes through unchanged;
the stderr line is what tells a refusal apart. Put a sequence in one command,
so that every step is gated:

```sh
pseudolife-mcp lease check full-suite -- sh -c 'cargo clippy && cargo nextest run && cargo build'
```

```powershell
pseudolife-mcp lease check full-suite -- pwsh -c 'cargo clippy && cargo nextest run && cargo build'
```

The command inherits the terminal and the environment, as under `lease run`,
and is stopped the same way (`126`, `127` and `128+N` mean the same), but
nothing is held while it runs: another process may take the lease a moment
after the check passed. Use `lease run NAME -- COMMAND` when the command should
hold the lease and wait its turn for it. `--json` takes no command, since the
command's output would follow the report on stdout.

Each machine mirrors its suite lock under its own lease name:
`PSEUDOLIFE_SUITE_LEASE`, else a `full-suite.lease` file in the lock
directory, else `full-suite`. A second machine that runs suites against the
same board names itself `full-suite@<host>` (1-40 letters, digits, `.`,
`_` or `-`), so its runs do not hold off the first machine's gates.
`lease check` maps a suite lease to the local lock only when the name is
this machine's own; for another machine's suite lease it reports that
there is no lock here and goes by the board alone.

The test suite's lock is mirrored the same way. A full `pytest` run
(`tests/conftest.py`, `tests/suite_lock.py`) holds that machine's suite lease
(`full-suite` by default) behind its OS lock, through the native client's
`lease hold`: a run that queues for the lock is not shown on the board, and
once it holds the lock it holds the lease, with the run's pid and worktree as
its purpose and an expected end from the median of the last five timed runs
(`~/.pseudolife-mcp/locks/full-suite.durations.jsonl`; 25 minutes until five
are on record). Only a run that ran its tests, passed or failed, is timed: an
interrupted run or a collection error would drag the median down. The lock is
freed first and the board told after.

Once a run holds the lock it also checks the board and waits while it shows a
live holder of the same lease, naming the holder and its purpose, because
that holder's lock may be one this run cannot see (a Windows `lease run
full-suite` beside a WSL suite); `PSEUDOLIFE_SUITE_LOCK=fail` exits instead.
A check and a hold are two steps, so the run starts only once the board shows
its own hold as the holder; a holder that took the lease in between sends the
hold back and the run waits again. The board decides when a hold has lapsed
(it settles them on every call).

Three kinds of record do not stop the run:

- A sibling slot's hold (`PSEUDOLIFE_SUITE_SLOTS` above 1).
- A record under this lock directory's own mirror label while no `lease
  hold` of the lease runs here (an earlier hold whose record has not lapsed).
  The board queues the run's hold behind that record until it lapses, and the
  run starts once the board shows its hold or after 30 seconds on the local
  lock. While a `lease hold` of the lease runs here (its lock file held),
  that record is a live holder and the run waits for it.
- The enclosing `lease run` of the same lease that started the run. `lease
  run` names its leases in `PSEUDOLIFE_LEASES_HELD`, and the lease's lock file
  here must be held.
  `ops/wsl-suite.ps1` applies the same check on the Windows side before it
  forwards a lease name into WSL, where the forwarded marker then counts.

A board that is unreachable or refuses, or a run without a bearer, gets one
retry: the run starts on the local lock after one more check (about 2 seconds
in `wait` mode) and three or four lines on stderr, and is never stopped.
Without the native client (`PSEUDOLIFE_SUITE_LEASE_CLIENT`, else
`pseudolife-mcp` on PATH) the lock alone rules, and
`PSEUDOLIFE_SUITE_LOCK=off` (CI) takes neither. The run's bearer and daemon
URL are read when conftest is imported, before the suite's own client
isolation strips them, and the mirror is built only for a run that takes the
lock.

Acquiring and releasing `hold` and the suite's mirror send one notice each
(`LEASE NAME acquired: pid, worktree, expected end` / `LEASE NAME released:
pid, worktree, held for`) by board mail to the peers the lease concerns, in
the same project (compared without case; every project when the sender has
none set): live agents (attached, or registered without an adapter) whose
status says `suite=running`, `suite=queued` or `gpu=`, and any agent parked
with `park_clear_by` naming the lease while the park stands (a reason set, and
`park_expires` not yet passed), attached or not, since mail waits for a parked
session. The release notice rings such a session, subject to the wake path
and caps: for 60 seconds after a hold ends, the daemon counts its last holder
as the clearer the lease name stands for (taking a lease clears nothing, so
the acquire notice waits in the queue). Both leases go to both status groups
on purpose: a GPU server beside a full suite is the contention. At most 20
peers are told per event; one refused send does not stop the rest. The
notices are automatic and need no reply; they replace hand-written
SUITE-START/SUITE-END notes.

The status match skips the session that started the run, whose status
shows `suite=running`, `suite=queued` or `gpu=` because of this very run.
A hold knows that session by the board `episode` its row carries, from
`PSEUDOLIFE_LEASE_LAUNCHER` when set, else from the one host session id
the hold inherited (`CLAUDE_CODE_SESSION_ID` or `CODEX_THREAD_ID`). A
Claude Code id counts only when the plugin's host record for the process
(`claude-<CLAUDE_PID>.host` in the digest directory) names it on both lines:
line 1 the id the hooks take the process's shim to have registered under,
line 2 the session they last wrote the record for. `/clear` and `/resume`
can move the id a tool shell inherits away from the one its own board row
carries, and another process may hold a row under the id it moved to; a
move the hooks proved carries line 1 forward unchanged, so after a move
away the lines differ and nobody is skipped, as without the plugin. The
record is not proof when its line 1 came from a session start or switch
whose record the hooks wrote without proof, and it stays unproven through
every later carry of that line
([#2399](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/2399)):
such a write puts the new session's id on both lines although the shim may
have registered under another, so a live board row that carries that id is
skipped and not told. A row carries the id its process's shim started
under, so the process skipped may have moved on to another session since. The Stop hook's park gate and
`wait-mail` read the same record and share that gap.
`ops/remote-suite.ps1` and `ops/wsl-suite.ps1` pass that id over SSH and
into WSL as `PSEUDOLIFE_LEASE_LAUNCHER`, since neither carries the host's
own variables. The session counts as identified only when the daemon
reports exactly one live row carrying the id, idle rows the peer list
leaves out included (`agents` with `episode` also answers `episode_rows`,
from the same snapshot as the list); when the hold has no id, or both hosts'
ids (a session of one host started inside the other; Codex's
`CODEX_SESSION_ID` counts as Codex, and names no episode alone), or a
Claude Code id its host record does not name on both lines, or no row or more
than one carries it, or no count comes back (a daemon older than this
count, a failed request, after which the plain list is asked for), everyone
the lease concerns is told, as before. A launching session parked with `park_clear_by` naming the lease
asked for the notices and gets them while that park stands.

`lease list` shows each board lease (holder, purpose, age, expected end,
queue) beside the local lock files, each probed held or free, and whether the
test suite's own lock (`full-suite.lock`, which leases never take) is held.
Without the board it shows the local state with a one-line note. The instance
credential stays inside the `lease` process: it is never printed or passed to
the command.

`pseudolife-mcp lease break NAME` is the operator's way to free a lease whose
holder will never release it, such as a dead session's day-long claim. It opens
the bank directly, as `board-audit` does
(`PSEUDOLIFE_MCP_DATABASE_URL`, else it runs inside the
`pseudolife-mcp-daemon` container), grants the
lease to the next waiter, and logs a `lease_break` with the operator as its
actor. It frees the board's record only: a process still holding the local lock
keeps it until it exits. If `lease break` or `lease conductor` says it lost the
answer to its COMMIT, the change may have been committed: run
`pseudolife-mcp lease list` before retrying. Any other failure means nothing
was changed.

`pseudolife-mcp lease conductor PROJECT AGENT [--for DURATION]` is the
operator's way to name the maintainer's conductor for a project: the one
session whose mail [reopens a done park](#reopening-a-done-park) in that
project even without `urgent`. It opens the bank the same way, grants AGENT (its id, or a
unique prefix of 8 or more characters) the lease `conductor:<PROJECT>` for
DURATION (default 1d, at most 7d), replacing any current conductor, and logs a
`lease_conductor` with the operator as its actor. Its JSON answer says whether
the grantee has a live wake path (`reachable`, and the no-path `reason`), and
when it has none, a warning on stderr says your messages to it wait for its
next turn.

Leases named `conductor:` (and `delegate:` and `designated:`, the role's
earlier names) are the operator's alone: a session's claim of one is refused
`reserved_lease`, so a conductor cannot renew its own. It may release it to
resign; revoke it with `pseudolife-mcp lease break conductor:<PROJECT>`. A
freed grant is never passed to a queued session: any waiter leaves the queue
(`lease_dequeue`, reason `reserved`).

In the Docker tier the bank's URL is set only inside the daemon container: run
either on the daemon's host as it is, and when the shell has no bank but the
`pseudolife-mcp-daemon` container runs there, the command re-runs itself
inside it (one line says so) with the same arguments, output and exit code.
The same holds for `maintainer` and `board-audit`.

The conductor is not the coordinator: `coordinator:<project>` is the open role
any session may claim to say it is coordinating, and it grants nothing. A
session holds at most one of the two: granting the conductor role to the current
coordinator also frees its `coordinator:<project>` lease (the answer names it
in `also_broken`). `pseudolife-mcp lease delegate`, the command's name until
2026-10-31, and `lease designate`, its name in 0.16.0, still work and print
one line naming `lease conductor`. Both roles
can also be given and taken from the Console, signed with your passkey: see
[Maintainer messages and roles from the Console](#maintainer-messages-and-roles-from-the-console).

The conductor's session also gets a short brief after the startup check-in
and one reminder line on every prompt, served by the daemon to the plugin's
hooks (they pass the session's board address with the requests they already
make). Both say to hand raw output to a subagent and to wake for decisions
only; the check-in text itself is the same for every session. Only a grant
by the operator or the maintainer counts, as for conductor mail. For the reminder
the daemon rechecks it at most once a minute per session, so a grant or a
revoke shows within a minute; for the brief it checks at each session start.

**The decision watcher: `pseudolife-mcp conductor-watch`.** The brief tells
the conductor to start this once with `pseudolife-mcp conductor-watch
--detach --owner <its board address>` (`delegate-watch`, its older name,
still works and prints one line naming `conductor-watch`). It waits without a model and sends its owner
one board message per batch of events. In Claude Code the owner is by default
the session itself, whose `.agent` file sits beside its digest, and `--owner`
names another. In a Codex session, or a shell that carries both hosts' session
ids, `--owner` is required: it is the `agent_id` that session's
`memory_agents(action="update")` returns. The events are:

- a pull request opened, merged or closed, turning green (with its merge
  state), failing on its head, finishing with checks cancelled (reported
  once, never as a failure), or newly conflicting;
- the newest master run of a workflow failing or passing again;
- a new file in `~/.pseudolife-mcp/suite-results`;
- a `full-suite` or `full-suite@box` lease freeing up (`--lease` names
  others).

A head counts as green or cancelled only once every workflow run on it has
completed, so a run still queued keeps it pending. GitHub is read through the
`gh` CLI (`--repo OWNER/NAME`, default the current checkout's; `--author`
narrows it).

The watcher registers its own board agent and prints its id; each message
carries `clears="decision events"`, so park with
`park_needs="decision events"` and `park_clear_by=<that id>` and the daemon
rings you for it, then read with `memory_message(action="receive",
ack=true)`. After 55 quiet minutes (`--quiet-after`) it sends one quiet line,
unless you are parked `done`; a park that has lapsed (12 hours after it was
set, unless you gave it another end) no longer counts.

It exits 0 when the owner leaves the board, when `--until-lease NAME` names a
lease the owner no longer holds, after 14 days (`--max-age`), or on `--stop`.
`--stop --owner ID` stops only that owner's watcher, on whichever state file
it runs. With `--state`, a watcher running on that file is stopped, whoever
owns it. If none runs there, the watcher of the owner is stopped instead,
also when it runs on another file.
It exits 2 when `gh` is missing or fails five polls in a row (an answer it
cannot read counts as a failure), when its state cannot be written (after
telling the owner, once it has started), or when the board refuses it. A
state file it cannot read gets a fresh baseline.

`--detach` is safe to repeat: it answers that a live watcher is already
running. The first run records what is already true and reports nothing for
it; its state, log and a one-line-per-message ledger live beside the
session's digest, else under `~/.pseudolife-mcp/watch/` (`--state` moves
them). One watcher runs per owner: a second start answers with the running
watcher's board id.

In the native client a message holds at most 20 events and 6000 bytes and
says how many more follow, text copied from GitHub or a suite result is
quoted with anything outside printable ASCII escaped, `gh` is found only in
absolute `PATH` directories, and `--lease-cli` is accepted but ignored.

**Upgrading across the conductor's rename**, from a release where the grant
was the lease `delegate:<project>`, recorded as `lease_delegate`, and its rings
were `reason: delegate`: nothing to do. A grant made before the upgrade keeps
its authority until it expires (at most 7 days) or the project is granted
again, which moves the role to `conductor:<project>` and frees the old lease
in the same change (a `lease_break` with reason `renamed`); revoking the
conductor from the Console frees either. To revoke an old grant from the host,
`lease break delegate:<project>`. Wake rows recorded as `delegate` still count
against the sender's authority budget and a queued reopen is still served. A
Console tab left open across the upgrade still grants and revokes; reload it
to see the role in its Roles band again. Before deploying, check that
`pseudolife-mcp lease list` shows no `conductor:` lease held: until this
release any session could take one, and although it grants nothing, the
Console would name its holder as the one a grant replaces; `lease break` it.
Grant from a client at the daemon's version. An older client's `lease delegate`
writes an old-named grant beside any new one, and a newer client against an
older daemon writes a lease that daemon neither honours nor reserves; when it
re-runs the command inside an older daemon container, that container refuses
`conductor` as an invalid choice and nothing changes, so update the daemon
first.

**Upgrading from 0.16.0**, where the grant was the lease
`designated:coordinator:<project>` and its rings were `reason: coordinator`:
a grant made under the old name reopens nothing after the upgrade, so
re-grant with `lease conductor` (a 0.16.0 grant lasted at most 7 days anyway).
The old hold stays on the board until it expires; `lease break` it to clear
it. Wake rows recorded as `coordinator` before the upgrade stay as history:
they still count against the sender's authority budget for their hour and a
queued reopen is still served. 0.16.0 let a session hold an ordinary lease
named `delegate:<project>`; such a hold grants nothing after the upgrade (a
conductor counts only with the operator's `lease_delegate` record for its
current fence), but check `pseudolife-mcp lease list` before deploying and
`lease break` any `delegate:` lease you find, so the board shows only real
grants. The new park-gate wording in the plugin's hook fallbacks reaches
clients only through the update's client step.

**Upgrading from 0.16.x** (before schema v54): a session that held both a
project's conductor (`delegate:` then) and coordinator leases keeps renewing its
coordinator lease after the upgrade; once that hold lapses or is released, it keeps the
conductor role only. Revoke either role from the Console if you want one
sooner.

**Upgrading from 2026-10-03's first version**, where holding
`coordinator:<project>` was the role: after the upgrade **no session can
reopen a done park as conductor until one is granted**; run the command above
for the coordinating session. Before deploying, check that `pseudolife-mcp
lease list` shows no `designated:` or `delegate:` lease held or queued: that
code let any session claim one. Neither grants anything now, but `lease
break` it so the board shows only the operator's grants.

Sessions hold leases too, from the model's side, with no process and no OS lock
behind them. `memory_agents(action="claim", lease=NAME, status=PURPOSE,
expect=SECONDS)` takes or queues for a session-held lease, such as
`coordinator:<project>` or `claim:<path>` for a work area; claiming again renews
it, and `action="release"` frees it or leaves its queue. `coordinator:<project>`
says who is coordinating, for peers to read; it grants nothing, since any
session can claim it (the operator's `conductor:` grant does). A `claim:` lease lasts
a day between renewals, any other an hour. A claim is advisory: it tells peers,
it blocks no edit. A queued session is told when its turn comes: the daemon
sends it one message per grant, which rings it if it has a live wake path. It
must renew within 300 s of the grant, or within its `ttl` if that is shorter.
`memory_agents(action="list")` carries
the held and queued leases (resource leases before claims, and
`leases_truncated` when the page cut some off), and
`memory_agents(action="update", status=..., expect=SECONDS)` gives a
status an expected duration: past it the peer list marks the row
`status_overdue`. Over REST these are the coordination actions `lease`
(acquire, renew, or queue once), `release`, and `leases`, a listing that needs
only the bearer.

#### Exact repository file claims

Through the stdio shim, use `memory_agents(action="claim",
worktree="/absolute/checkout", path="src/file.py", status="editing")`.
On Windows the worktree can be `C:/workspace/project`. Release with the same
`worktree` and `path` and `action="release"`. These inputs replace `lease`.
The shim resolves the Git common directory locally and hashes its canonical
directory path and filesystem device/file IDs, so linked worktrees use one repository
identity while separate clones, even of the same remote, do not. Filesystems
without a nonzero file ID are unsupported. IDs are local to the filesystem
view: cross-host or Windows/WSL identity equivalence is not guaranteed.
The daemon receives a hashed `repository_id` and a relative path; it
never opens the checkout. The stdio shim is the only client that computes
that identity (the Python helper direct HTTP clients once called went with
the Python package), so make file claims through the shim. Raw `worktree`
inputs sent directly to the daemon return `file_claim_requires_local_client`.

Paths accept `/` or `\`, repeated separators and `.` components, and use
Unicode NFC. They reject absolute/drive paths, any `..` component, Git
metadata, control characters, globs, Windows devices/streams and trailing
dots/spaces. Windows uses conservative case folding, including case-sensitive
NTFS directories; POSIX preserves case unless the common Git config sets
`core.ignorecase=true`. Worktree-local overrides do not change that shared
policy. Keep the common case policy unchanged while claims are held.
Windows DOS short-name syntax (`~` followed by a digit) is unsupported.
Existing directories, special files, symlinks and Windows reparse points (including
junctions) are refused; aliases are refused even when their target is inside
the checkout. Missing paths are accepted, so a deletion keeps its claim.
For a rename, claim both the old and new names separately; moving or deleting
a file does not release either claim. Hard links are separate path names.
If a path becomes unsupported after acquisition, release using the returned
`repository_id`/`path` or lease key without repeating local file validation.

The result includes `file_claim` with the prepared identity/path. Its opaque
`claim:file:<hash>` lease key uses the same FIFO queue, day-long renewal TTL
and five-minute acceptance window as other claims. A queued response reports
the conflicting `holder`'s `agent_id`, `principal`, `fence` and `expires_at`;
the caller's top-level `fence` remains null until it holds the lease. Listings
show the opaque key, holder and queue, not a persisted path mapping. Exact
claims cover only that normalized path, not a directory's descendants.
Filesystem validation is a snapshot, and later edits can change the path's
type or target. Claims remain advisory: no edit, commit or push guard consumes
the fence. Existing literal `claim:<text>` and generic resource leases keep
their semantics and do not overlap repository file claims.

### Board names and finding a session

Each row on the board, in `memory_agents` list and in the Console's Board, is
shown by its session's name (schema v55). The label is set once at
registration (`PSEUDOLIFE_AGENT_LABEL`; Codex threads `codex`), so before v55
nearly every row read `claude-code` or `codex`. A name comes from one of three
sources, and a lower one never replaces a name a higher one set:

1. **`agent`**: `memory_agents(action="update", name=...)`. It outranks the
   harness title, so a session whose row shows a wrong title can correct it.
   `name=""` clears the agent's own name and brings back the newest harness
   title, which the daemon keeps meanwhile.
2. **`harness`**: the title the harness shows for the session, when a client
   sends it. The native client reads no harness title and sends none, so with
   it a row is named by the agent, then the session title, then its label and
   short id.
3. **`title`**: a `memory_session_title` rename names the rows registered
   under that session (their `episode` is its session key) when neither a
   harness nor an agent has named them, and only rows of the retitling
   caller's own principal: a retitle without a bearer names none.

A row nothing has named reads as its label and the first 8 characters of its
id (`claude-code 3f9a1c2e`), with `name_source: ""`; lease holders and lease
waiters carry the same `name`. A name is one line of at most 120 characters.
It follows the label rule (`invalid_name`): one that reads as `maintainer`
anywhere, or as `daemon`, `passkey` or `verified` as a whole, look-alike
letters included, is refused, and so is one shaped like a credential
(`secret_like_body`). A harness name the daemon refuses is dropped, not
retried, and the row keeps its label and short id. Each change of name writes
one `update` event to the [audit log](#audit-log); an unchanged name sent
again writes nothing. Claude Desktop's shared app-level server registers no
board row, so it has no name either.

In the Console's Board the session list is its own pane, sized to end at the
bottom of the window, so a long board scrolls inside it while the Roles band
stays in view. The search box above it filters by name, short or full id,
task, status and project, every word of the query matching some field. The
conductor, the coordinator and sessions with unread mail are pinned at the top.
Each card shows its 8-character id; a click copies the full id. The Make
conductor and Make coordinator buttons sit on each card, so a session found by
search takes a role without scrolling.

![The Console's Board on the fixture devserver: the Roles band, the searchable session list with the conductor and coordinator pinned, and each card's short id](../images/cortex-console-board.png)

#### Whose mail the Console's Board shows

The Board lists every session, but its unread counts and its mail and wake
timeline follow the principal of the token the Console uses (schema v59).
When that principal is the bank owner's, they cover every principal of the
owner's: the environment principals, every invited machine not invited with
`pseudolife-mcp invite --someone-else` (and not revoked; `--mine` undoes
that), each unless `coordination.not_owner_principals` lists it, and
passkey-signed maintainer mail. Any other principal sees its own mail only. The timeline
shows who mailed whom and when, the wake decision and the delivery path,
never a message body, and holds the newest 100 events across those
principals. Mailboxes do not widen: receiving, acknowledging and reading
history still need the exact principal and the session's own credential.

The maintainer's side of the Console (signed messages and their replies,
passkeys, recent key changes, and giving or taking roles) serves the owner's
principals only: `/api/maintainer` and every route below it answer any other
principal `403 principal_not_allowed` with `reason: not_owner`, and its Console
says that only the bank owner can use this. They need Board access too: one of
the owner's principals without it (a machine invited with `--no-board`, say)
gets the same refusal without a reason, so use one that has it. The daemon reads its
stored principals again about every 10 seconds, and a change of
`--someone-else` or `--mine` counts from the next read that succeeds. While it
cannot read them, the last answer holds until it is 60 seconds old; then an
invited machine of the owner's gets `503 principals_unavailable` there until a
read succeeds.

This widens what a token can read: any token of the owner's, on any of the
owner's machines, can read the board metadata of every one of the owner's
sessions through `GET /api/agents?view=coordination`. Those tokens already
read and write the whole bank, so the widening is of mail metadata, not of
content.

### Signing in to the Console

On a daemon with a token, open **Sign in** in the Console. If you already
set up a sign-in passkey, choose it at the Console’s HTTPS address. For
Windows Hello, choose this device if Windows offers it. Enter your PIN
only in the Windows prompt. If you only see a phone or security key, cancel
and try the device or provider where you saved the passkey.

**From another browser.** In a Console using your client token, go to
**Settings → Signed-in browsers → Create sign-in code**. Check the account
and address shown. Enter the code in your other browser at that address
within five minutes. Anyone with the code can use it once. Hiding it does
not invalidate it. A browser session cannot create codes.

**First access.** Without a sign-in passkey, an existing token or a code,
a new browser cannot grant itself access. You need a registered client.
On a machine that already uses Pseudolife, run

```bash
pseudolife-mcp console
```

It opens the Console in your browser and asks you to confirm sign-in. It finds the daemon and the
token the way every client command does (`PSEUDOLIFE_MCP_DAEMON_URL`,
`PSEUDOLIFE_MCP_TOKEN_FILE` / `PSEUDOLIFE_MCP_TOKEN`, else the Claude Code or
Codex registration `doctor` reads), asks the daemon for a one-time sign-in
code, and opens `<origin>/ui/#/signin?code=…`. The code lasts 5 minutes,
works once, and only at the Console address it was made for. The command
opens only a link that holds nothing but that address, the code and the
page asked for, and refuses any other answer (exit 4), so whatever answers
at the daemon's address cannot hand the browser another address or a
command. It also prints the link and the code. On a machine with no browser, open the
link on any device that reaches that address, or type the code into the
Console's sign-in dialog there. `--no-open` only prints, which is also the
right choice on a machine other people use, since a browser's command line
is visible to them. `--to <page>` lands on a Console page such as `board`.

The link opens the Console on the daemon's own machine (`localhost`), or at
its HTTPS address once passkeys are set up ([Maintainer messages and roles
from the Console](#maintainer-messages-and-roles-from-the-console)): with
passkeys, every sign-in link is for that address, wherever the command
reached the daemon. A remote machine on a daemon without passkeys is refused
with that fix.

What a signed-in browser holds:

- Its own token, minted in the browser; the daemon stores only its SHA-256
  (`console_sessions`). It acts as the principal whose token asked for the
  code, with that principal's board view, and it reads and writes the bank
  as that principal's machine does.
- It is not an agent credential. It works on the Console's `/api` routes
  only, never on `/mcp`, the plugin hooks or the board's mailbox routes, so
  it cannot register a session or send mail.
- It changes the daemon's settings only when an environment token signed it
  in (run the command on the daemon's host). A browser a paired machine
  signed in reads the settings but cannot change them, as that machine
  cannot.
- It ends 30 days after its last use, 90 days after sign-in in any case,
  when it is signed out, when its principal is revoked or re-paired, and
  when the token that signed it in stops naming that principal.

**With your passkey.** Once passkeys are set up ([Maintainer messages and
roles from the Console](#maintainer-messages-and-roles-from-the-console)),
the Console at its HTTPS address also offers "Sign in with your passkey".
The browser mints its token first and the passkey signs a challenge that
carries that token's SHA-256, so the assertion is good for that browser's
token only. The browser is signed in as the passkey's sign-in principal:
the principal of the Console that enrolled the key (an existing key gets the
one its enrolment was recorded under). A key with none, or whose principal no
longer exists, cannot sign in. Sign in as the bank owner by another method,
open **Settings → Your passkeys** and choose "Use this
passkey to sign in", which binds the passkey you sign with to the principal
this Console is signed in as (the bank owner's only). From then on that
passkey signs the Console in with the same rights. A passkey can now get a
bank bearer: see the [security posture](security-posture.md). Revoking a
key signs out every browser it signed in.

**The installer does it for you.** A daemon-host install with a token
ends by running `pseudolife-mcp console --unless-signed-in` (after the
passkey offer, so the link is for the HTTPS address when you set one up):
when a browser is signed in already, from the passkey setup or an earlier
install, it says so in one line and opens nothing. An unattended install
names the command instead, and a client-only install names it in its
summary. An update signs no browser in and does not name the command: run
`pseudolife-mcp console` when you want one signed in. Which principals count
as yours is under `not_owner_principals` in
[Experimental agent coordination](#experimental-agent-coordination).

`console` picks the browser before it asks for a code, and the link always
goes to it as one argument. With `BROWSER` unset (or empty), macOS runs
`/usr/bin/open`, except over SSH (`SSH_CONNECTION`, `SSH_CLIENT` or `SSH_TTY`
set and not empty), where it prints the link for you to open locally.
Linux with a display (`DISPLAY` or `WAYLAND_DISPLAY` set and not empty)
runs the first of `xdg-open`, `gio open`, `x-www-browser`, `firefox`,
`google-chrome`, `chromium` and `chromium-browser` it finds on `PATH`;
Windows opens its default browser.

A `BROWSER` you set decides on its own, including over SSH or without a
display. Its first non-empty entry is a command line (entries are separated
by `:` on macOS and Linux, `;` on Windows). It is never run through a shell:
there is no `~` or `$VAR` expansion. Each `%s` becomes the link; without
`%s`, the link is added at the end. A trailing `&` is optional.

On macOS and Linux, words and quotes follow shell quoting, so
`BROWSER=firefox` and `BROWSER='firefox --new-window %s'` both work.
Terminal browsers (`lynx`, `w3m`, `elinks`, `links`, `links2`, `browsh`,
`www-browser`) print the link instead, since they would compete for the
terminal. Under WSL (a non-empty `WSL_DISTRO_NAME`), `BROWSER=explorer.exe`
treats Explorer's exit code 1 as a hand-off to Windows; other programs and
other non-zero codes still report a failure. That exit code does not prove
that Windows displayed the page.

On Windows, `BROWSER` must name a drive-absolute `.exe` path. Backslashes
stay literal, so `C:\Tools\browser.exe %s &` works, as does
`C:/Tools/browser.exe`. Single or double quotes group a path with spaces,
for example `'C:\Program Files\Mozilla Firefox\firefox.exe' %s`.
Bare names, relative paths and scripts print the link with a message asking
for a full `.exe` path. An unquoted path with spaces asks you to quote it;
a UNC or device path asks for a drive-letter path. Known command shells
(`cmd.exe`, `powershell.exe`, `pwsh.exe`) are refused: name the browser
executable directly.

When no browser opens, `console` prints the link and code just as
`--no-open` does, and says why on stderr as
`pseudolife-mcp console: no browser opened: <cause>` (with `--json`, in
`browser_error` instead). That includes a refused `BROWSER`, a program
that cannot start and Windows default-browser errors. On macOS and Linux,
a launcher has two seconds to report failure; one still running counts as
the browser. On Windows, the command checks once just after starting it:
a running process or a zero exit counts as opened. `--no-open` never
starts a browser and prints the link and code on every system. On Windows,
the chosen browser's input and output are disconnected from this command,
so a caller capturing its output does not wait for the browser to close.

`pseudolife-mcp console --list` shows the signed-in browsers (an operator
sees all of them, a paired machine its own) and `--revoke <id>` signs one
out. In the Console, use **Settings → Signed-in browsers** to revoke a
session or sign this browser out. If a refresh fails, retry before acting
on the old list.

**Advanced** accepts a client token on a trusted device. The Console checks
it before replacing the sign-in shared by tabs at this address. It never
fills the field with a saved token. **Forget sign-in** removes the local
copy only. Switching or forgetting leaves the previous credential valid
until it expires or is revoked. The Console cannot issue, rotate or revoke
client tokens.

### Maintainer messages and roles from the Console

The Console's Board can send a session a message that carries your authority,
and give or take the project's conductor and coordinator roles. Each of these
is signed by your passkey (Windows Hello, Touch ID, a phone passkey through
the browser's QR flow, or a FIDO2 security key): one fresh tap per action, and
the confirm dialog shows exactly what you are signing before the prompt. A
bearer token alone can do none of it.

**What a signed message does.** It arrives with `origin: "maintainer"` and a
`verified` field in the recipient's `memory_message` receive result, which the
served instructions tell the agent to treat as if you typed it in its own
chat. It rings the session when it has a live wake listener, including one
parked as done (capped at `coordination.maintainer.maintainer_per_recipient_per_hour`,
default 30);
there is no separate urgent setting, and the payload's `urgent` field changes
nothing.
When a message is not rung, the thread says why (for example "no live
listener (its listener lapsed)"); it waits for the session's next turn.
The agent replies with `reply_to` and no `to`; replies appear in the Console's
thread. Your inbox's pending-mail cap (256) counts each sender's own replies,
so one session's replies cannot fill it for the others. The Sent log can
withdraw a message: the recipient's next receive shows it as withdrawn, and
an already-acknowledged one gets a follow-up. The thread
in a role card scrolls in its own pane above the composer, so a long exchange
never pushes the composer down the page: it opens on the newest message and
follows each new one, unless you have scrolled up to read earlier ones.

![A conductor card on the fixture devserver: the message thread scrolls in its own pane, newest message in view, with the composer below it](../images/cortex-console-board-thread.png)

**Roles.** The Roles band on the Board shows, per project, the conductor (the
session whose mail reopens done parks there even without `urgent`, see
[Leases](#leases-pseudolife-mcp-lease)) and the coordinator. Make conductor asks
how long (1 hour to 7 days); Extend restarts the time from now; Revoke frees
the lease. Under each holder the band shows "Reachable now" or "No live wake
listener" with the reason; a grant or extend to a session with no live
listener shows the same warning beside its success toast. A role change
signs the role's holder as the dialog showed it (for Make conductor and Make
coordinator, the other role's holder too): if either changes before your
passkey tap, the change is refused (`409 role_changed`): the dialog closes,
and the Console reloads the board so you can look again and retry. Coordinator changes
are signed too, although the role grants no authority: otherwise any session
could evict another's coordinator. A session
holds one of the two roles at most: the conductor's own claim of the
coordinator lease is refused `already_conductor`, and a session queued for it
leaves the queue when it is made the conductor.

**Setup.** On the daemon host, run:

```sh
pseudolife-mcp maintainer setup
```

A daemon-host install offers it at the end (default no, since it can put
the daemon on your tailnet), and `pseudolife-mcp update` names it until it
is done. It shows what it will change and asks once
before changing anything (`--yes` answers for it), then:

1. Names the Console at one fixed address. Browsers offer passkeys only
   over HTTPS (or on `localhost`), and a passkey is bound to that name. With
   Tailscale running and the tailnet's HTTPS certificates on, the name is
   `https://<machine>.<tailnet>.ts.net:8443`, served by `tailscale serve --bg
   --https=8443 http://127.0.0.1:8765` (verified, and taken back off if it
   does not take). Without Tailscale, or with `--local`, it is
   `http://localhost:8765`, for a browser on this machine only. Tailscale
   installed but stopped, or without HTTPS certificates, is refused, and the
   message names both ways out. `--port` and `--https-port` pick other
   ports.
2. Writes `coordination.maintainer.rp_id` and `origin` into the daemon's
   config file, with a backup beside it, and restarts the daemon container
   (`docker restart`: the same container and volumes). A daemon outside
   Docker is not restarted for you: restart it the way it was started and
   run the command again.
3. Opens the Console at the new address (`<origin>/ui/`) signed in, the
   way `pseudolife-mcp console` does, with the bearer of the environment it
   runs in; a browser keeps its sign-in per address, so a new address needs
   one. With no bearer there it says how to sign in instead (`pseudolife-mcp
   console` from any machine that uses Pseudolife, or the token pasted under
   "Advanced"). Then it prints a one-time enrolment code, valid for 10
   minutes: in the Console open Settings, Your passkeys, enter the code and a
   label, and create the passkey. The command prints the new key's id prefix and label and asks
   whether the Console shows the same: `y` activates the key, anything else
   revokes it (someone else may have redeemed the code); run the command
   again to retry.

`pseudolife-mcp doctor` reports the state in its `maintainer_passkeys`
line: `off` (not configured), `on` with the RP ID, the origin and the number
of active keys, or `invalid` with the rule the config breaks, which fails
the report and names the fix.

Run again, it reports what is in place and changes nothing (`--check` only
answers: exit 0 set up, 1 not, 2 when that cannot be read), and an installer
re-run asks nothing once passkeys are in place. It never renames a valid name,
since every passkey bound to it would stop working. It reads and writes the
daemon's config and the bank from the daemon's own environment (inside the
container on the Docker tier), so it needs no bearer token. `--container
<name>` picks the daemon container when the host runs more than one; every
step (inspection, config, keys, restart) then uses only that container, and a
name it cannot read is refused rather than replaced by another daemon.

By hand, the same steps: serve the Console over HTTPS as above; set the
name in the daemon's config file (these keys are refused through `POST
/api/config`, which any principal can call), then restart the daemon:

```yaml
coordination:
  maintainer:
    rp_id: <machine>.<tailnet>.ts.net
    origin: https://<machine>.<tailnet>.ts.net:8443
```

(`rp_id: localhost` with `origin: http://localhost:8765` for local use;
any other plain-HTTP origin is refused, `409 maintainer_https_required`, and
so is an origin written with its scheme's default port, `https://<rp_id>:443`
or `http://localhost:80`, since browsers send it without);
then run `pseudolife-mcp maintainer enrol-code` on the daemon host (on the
Docker tier it runs itself inside the daemon container, as
[`lease conductor`](#leases-pseudolife-mcp-lease) does), redeem the code in the Console, check the printed
prefix against it, and run `pseudolife-mcp maintainer confirm <prefix>`.
Only then is the key active.

Add more keys from Settings: an active key approves the new one, which waits
24 hours before it can sign anything, and any older key can cancel it in
that time. If the approving key is revoked before the new one is created, the
approval counts for nothing and the new key is refused; a key it added earlier
stays. A key can revoke itself; only the host revokes an older key:
`pseudolife-mcp maintainer revoke <prefix>`, or `reset --yes`, which revokes every
key and reopens enrolment. A revoked passkey cannot be enrolled in the same
bank again, not even after `reset`: create a new one, on the same device if you
like. (Restoring an older backup undoes a revocation, see
[Maintainer passkeys across a restore](coordination-recovery.md#maintainer-passkeys-across-a-restore).)
`pseudolife-mcp maintainer list` shows them all.
An Ed25519 key of small order, a degenerate key no authenticator generates
that would verify a forged signature over any message, is refused at
enrolment and at every signature (`cose_key` in the daemon log), so such a
key enrolled before that check no longer verifies: revoke it (`pseudolife-mcp
maintainer revoke <prefix>`) and enrol a real passkey.

**What a passkey does not prove.**

- The passkey prompt shows only the site, not the action. Tap only for a
  prompt you started yourself in the Console. A session that can drive your
  browser (browser automation), or the platform passkey API as your user,
  can start one with a payload it prepared.
- Check afterwards. Every signed message is listed in the Console's Sent log,
  and a surprise one can be withdrawn there. A signed role change shows only
  as the current holder in the Roles band; its record is in the board's
  [audit log](#audit-log) (`pseudolife-mcp board-audit export`, actor
  `maintainer`). Key changes show in Settings, Your passkeys: every
  enrolment, confirmation, added key, cancel, revoke and reset, with the
  path it came by (Console or host). A change from the last 7 days that
  this browser did not make is a banner there and on the Roles band; if you
  did not make it, run `pseudolife-mcp maintainer list` on the host.
- Anyone who can run `pseudolife-mcp maintainer ...` on the daemon host, or
  who holds the database owner's credentials, can reset the keys and enrol
  their own. Root and the docker group on the host can run that command too.
  So the daemon host and the database password are part of your trust
  boundary. Keep the database password where agent sessions cannot read it.
  Agent sessions that run as your own OS user can read what you can and
  use Docker if you can, so on such a host the passkey makes a takeover
  visible (above) rather than impossible.
- A one-time enrolment code burns after 5 wrong attempts; run
  `pseudolife-mcp maintainer enrol-code` again for a new one.
- Moving the bank to another host changes the name, so every passkey stops
  working: run `pseudolife-mcp maintainer reset --yes` on the new host and
  enrol again.
- The board proves who sent a message. It does not change what an agent's
  harness lets the model do: an agent that reserves purchases or destructive
  actions for its own chat still asks there.

### Codex CLI and desktop

Use the ordinary stdio shim with `PSEUDOLIFE_WRITER_ID=codex`. Codex supplies
`_meta.threadId` on MCP tool calls; the shim uses this validated task UUID for
attribution and lazily attaches the task's mailbox on its first call. CLI and
desktop runtime probes confirmed that this metadata survives resume and changes
on fork. Process environment variables, checkout names and titles do not select
the mailbox. Missing or malformed metadata leaves ordinary memory available
without attaching a mailbox.

**Host commands, including T3 Code.** In a Codex session,
`pseudolife-mcp lease` and `pseudolife-mcp doctor` can use the daemon URL
and credential file saved by install, update or connect even when the
host's shell does not inherit the MCP server's environment. An explicit
`PSEUDOLIFE_MCP_DAEMON_URL` stays authoritative. If an ambient credential
differs from that saved connection, the command refuses: set
`PSEUDOLIFE_MCP_DAEMON_URL` to the intended daemon and retry with its
matching credential. To test the saved connection instead, run the command
in the diagnostic. It starts `doctor` without either token override in a
child process. It leaves your shell, Windows User environment and saved
credential unchanged. If the test works, check the launching app and your
environment for an outdated override before restarting the app.
This does not grant Codex hook approval; see
[hook diagnosis](#codex-hook-re-approval-on-every-update-path).

Once a task's mailbox is attached, each later coordination call first
re-checks the bank's identity with a read-only request that never
initializes anything. A timeout, an unreachable daemon or a 429, 500, 502,
503 or 504 answer gets one automatic retry with the same adapter and saved
mailbox (each check allows six seconds). A refused credential, a different
bank or a credential that changed meanwhile fails closed at once, and the
task's hint says whether validation, access or attachment failed. Message
operations are never replayed by this retry.

A native subagent (`collaboration.spawn_agent`) is a thread of its own, so it
gets its own address too, and since schema v50 that address is linked to its
parent's. Codex 0.158.0 (CLI and desktop, measured 2026-09-29) sends
`x-codex-turn-metadata` beside `threadId`; for a subagent it carries
`thread_source: "subagent"`, the child's `thread_id` and the spawning
thread's `parent_thread_id`. The shim accepts that parent only when the
metadata's thread is the call's validated `threadId` and the parent is a
different canonical UUID, and passes it when the thread registers; anything
malformed is ignored and the call goes on. A user's fork of a conversation
carries no subagent source and stays a peer. The daemon links the child to
the parent's row under the same principal (only among Codex thread rows),
at once or when the parent makes its first call later; peers see
`parent_agent_id` on the child. A subagent does not send board mail: its
parent does ([Delivery and recovery](#delivery-and-recovery)).

For an existing Codex stdio registration, rerun the installer as you
installed it, with Codex among its clients: its Codex step
(`pseudolife-mcp installer codex-credentials`) moves the registration onto
a private token file, and a rerun that finds it current changes nothing. To
check it, run `pseudolife-mcp doctor --host codex`; it reads the switches
the way the shim does. Coordination is on by default, so a
registration without `PSEUDOLIFE_AGENT_COORDINATION` needs nothing more when
doctor's `board` line reads `on - token present, principal allowed`, the
same question the shim asks at startup. Otherwise the line gives the
daemon's reason (below). Doctor's `wake.codex.doorbell` says whether the
[Codex doorbell](#codex-doorbell) rings (on by default since 2026-09-28), or
`off` with the cause: the switch that turned it off
(`PSEUDOLIFE_AGENT_COORDINATION=0`, `PSEUDOLIFE_CODEX_DOORBELL=0`), `no codex
CLI`, `no bearer token`, `PSEUDOLIFE_WRITER_ID is not codex`, or coordination
disabled on the daemon.

Explicit mode (`PSEUDOLIFE_AGENT_COORDINATION=1` in the registration's
`env`) skips the shim's startup question and keeps the adapter's own
diagnostics. No command pins it any more: the Python helper that did is
retired, so set it in the Pseudolife server's `env` in Codex's
configuration yourself and reconnect the MCP server. It needs a configured
bearer and an enabled daemon that allows its principal; it does not change
the daemon's authentication or allowlist. The token must be in the MCP
registration's `env`, or explicitly forwarded through `env_vars`.

A Codex bearer from a `PSEUDOLIFE_MCP_TOKENS` map (principal `codex`, say) is
off the board until an operator lists it: without `allowed_principals` only
`default` is admitted. On the default setting the shim's startup question
then leaves coordination off with no error, and memory keeps working. In
explicit mode each task instead gets a hint that identity attachment "was
refused by authentication or access policy". In either mode `pseudolife-mcp
doctor`'s `board` line says `off - this token's principal is not in
coordination.allowed_principals`, with the fix.
Add the principal the map gives that bearer, keeping `default` if the
singular token should stay on the board, and restart the daemon:

```yaml
coordination:
  allowed_principals: [default, codex]
```

For authenticated connections, the normal installer prepares a private
credential file and connects both the stdio shim and lifecycle hooks to it.
Tokenless installations save their intended endpoint and explicit no-auth
state, so unrelated credentials in the app environment cannot select another
bank. For an existing installation, rerunning the installer with Codex among
its clients performs that setup from the configured bearer. A non-secret
`pseudolife/connection.json` beneath the selected Codex home records the
daemon URL and token-file path for hooks, which do not inherit the MCP
server's environment. While that file names both and the token can be read, the
hooks use it before any `PSEUDOLIFE_MCP_*` address or login that Codex itself
inherited. The setup refuses conflicting endpoints and follows no
redirects. Upgrading an already running shim requires one reconnect to load
the new code and file setting. Subsequent token-file replacements are read
automatically; the replacement token must resolve to the same bank and
principal.

Setup pins `PSEUDOLIFE_AGENT_STATE_DIR` under the selected Codex home's
`pseudolife/agents` directory unless an explicit directory is already
configured. Files are scoped by bank URL and task ID, with credentials stored
privately. Existing state must be a private regular file owned by the current
user; the adapter preserves and rejects unsafe state rather than changing its
permissions and trusting potentially modified contents. Each file pins the
authenticated bank identity and principal, so bearer rotation preserves the
mailbox while a different bank or principal is refused. The first upgrade can
adopt the exact legacy file for the currently configured bearer after the
daemon proves possession of that mailbox's credential hash. The old file is
retained. Files belonging to previously retired bearers are not searched or
merged automatically. Do not set `PSEUDOLIFE_AGENT_STATE` to one shared file
in Codex: automatic attachment refuses that configuration.
`PSEUDOLIFE_AGENT_COORDINATION=0` in the registration's `env` stops
registration on subsequent connections and preserves saved mail.

Transport failures report a sanitized category, operation phase and whether the
operation outcome is known. The shim never automatically replays a tool call:
a write may have committed even when its response was lost or returned a service
error. Retry reads normally; verify uncertain writes before sending another one,
and reuse the original request ID when retrying an addressed message.

An active task should use `memory_agents` before shared-resource work and
`memory_message(action="receive")` on resume and when the coordination digest
(in the prompt hook or a tool result) shows pending mail. Receive without
`ack` does not acknowledge; `ack=true` acknowledges what it returns in the
same call, or use `action="ack"` after reading, with one `message_id` or
several comma-separated (at most 50; a JSON array of strings, the form a
host that stringifies list parameters sends, is read as that list): a batch
returns the receipts in the order given and lists the ids that were not this
mailbox's, instead of failing whole. An ambiguous prefix in a batch refuses
the whole call, since acknowledging the wrong message cannot be undone.

A send names its recipient by agent id, or by a unique prefix of it of at
least 8 hex characters, the length every surface shows: a prefix that matches
several ids is refused with `ambiguous_recipient` and the candidates cut to
the shortest prefixes that tell them apart, and one that matches none fails
as the full id would (`recipient_not_found`). `reply_to` and `ack` take
prefixes the same way, resolved among the caller's own mail
(`ambiguous_reply`, `ambiguous_message_id`), so another mailbox's ids
neither resolve nor make a prefix ambiguous. A direct send's receipt names
the `recipient_agent_id` it resolved to. `to: "project:<name>"` sends to
every attached, non-idle agent in that project except the sender (the whole
name counts, in upper or lower case alike), and
`to: "all"` to every attached, non-idle agent on the board except the
sender: the peers the list shows with `adapter_available`. One request id
covers the burst, so a retry with it, `to` spelled as before, sends nothing
again. The answer holds
`recipients` and one receipt per recipient with its `message_id`, its
`recipient_agent_id`, a `path` (`live` for an attached peer that opted into
wake, `pull` for any other) and the
[`wake` decision](#park-records-and-the-wake-decision). A retry names the same
messages, with `path` and `wake` as they are by then. The burst is atomic
and refused whole, writing nothing, above 50 recipients
(`fanout_too_large`), when nobody is reachable (`no_recipients`) or when one
mailbox is full (`queue_full`, naming that mailbox's prefix); it counts once
against the sender's rate, and a reply cannot ride it. Each recipient gets
its own message and its own audit event.
A refusal that carries such a detail surfaces it after the code in the MCP
tool's error (`ambiguous_recipient: 518a3e67aa, 518a3e67ab`) and as a
separate `detail` field beside `error` on REST.
These calls work in the CLI and desktop without live wake support.

The installer's Codex hook step (`pseudolife-mcp installer codex-hooks`)
asks for the `memory_message` approval together with the hooks. Its prompt
names it, and a yes, or `--codex-hook-trust yes` (`-CodexHookTrust yes` on
Windows), sets
`tools.memory_message.approval_mode = "approve"` on the `pseudolife-memory`
server in Codex's user configuration, through Codex's own config writer and
after a backup. A no, or `--codex-hook-trust no`, leaves it as it is. A value
you chose yourself (`"prompt"`, say) is kept, and an existing `"approve"` is
left alone. The JSON report's `mailbox_approval` says which happened:

- `set`, `already`, `kept-explicit` or `declined`.
- `after-registration`: on a first install. The installer's Codex step runs
  before it registers the server, so the approval waits, and the
  runtime-defaults step right after `codex mcp add` (`installer
  codex-runtime-defaults --approve-memory-message`) applies it and reports
  its own `mailbox_approval`.
- `unavailable`: no `pseudolife-memory` server in the user configuration,
  Codex refused the write, or the runtime-defaults step could not reach
  Codex. `mailbox_approval_detail` gives the reason, and hook setup still
  completes.

If a first install does not register the server, a later installer run that
finds it registered approves it only with hook consent again
(`--codex-hook-trust yes`, or a yes where the run asks; a rerun of a Docker
install does not ask): an unattended run's default does not consent. A host
first set up by an older installer can lack the approval too, because those
installers also ran the hook step before registering the server. An update
never grants it, also when it moves the host to the native client, so the
next installer run with `--codex-hook-trust yes` sets it. When the approval
is not set, the end-of-setup notice says how to choose it.

The reason is the doorbell: a board ring wakes a thread only when it has mail
it needs, and a woken thread that must ask before calling `memory_message`
stalls on that prompt. A recipient running with approval policy `never`
cannot execute a tool that still requires approval.

The trade-off is plain: Codex approves per tool, not per action, so the same
approval lets the thread send board mail without asking. Board mail is
rate-limited, audited and expires, cannot grant permissions, and reaches only
allowed principals. The approval covers that one tool; it does not approve file
writes, commands or other tools. To set it by hand, configure the installed
server's `tools.memory_message.approval_mode = "approve"` in Codex; without
it, use the host's normal approval flow.

### Optional Codex live delivery

Codex's documented app-server API can accept tool output into an idle or busy
task. This integration is experimental: OpenAI also labels its WebSocket transport
experimental and unsupported. The native client includes the delivery path (its
`codex-delivery` feature is on by default), so there is nothing extra to install.

The owner must expose an authenticated loopback WebSocket app-server and keep its
client connected. Configure that server's `--ws-auth capability-token` and
`--ws-token-file` options, then connect its CLI with `codex --remote` using the
same endpoint and credential. Follow the installed Codex CLI's help for client
authentication options. In that server's Pseudolife MCP environment, set:

```toml
PSEUDOLIFE_AGENT_WAKE = "1"
PSEUDOLIFE_CODEX_SERVER_URL = "ws://127.0.0.1:4500"
PSEUDOLIFE_CODEX_SERVER_TOKEN = "<local-server-bearer>"
```

The local-server bearer is separate from `PSEUDOLIFE_MCP_TOKEN`, which authenticates
to the bank. Keep both out of repositories and model prompts. The bridge accepts
only literal loopback endpoints with an explicit port and bearer authentication.
It verifies that the metadata-selected recipient is already loaded on that exact
server, then submits `turn/start` with empty user input and `toolOutput`. Peer
content remains tool output; no approval policy, model, sandbox or user-authority
override is supplied. Only the recipient's explicit acknowledgment marks receipt.

An installed desktop app using a private stdio app-server has no corresponding
external WebSocket endpoint. The bridge cannot attach to that connection and does
not start another server or resume the task elsewhere. Use pull messaging there.
Native app messaging tools and hooks do not establish a generic external wake API.
The desktop app-server binary was exercised separately; this does not establish
live delivery into the installed desktop UI.

See the [Codex validation record](../specs/2026-09-12-codex-coordination.md) and
[OpenAI's app-server contract](https://learn.chatgpt.com/docs/app-server).

### Codex doorbell

Codex starts no turn for MCP notifications, hooks or finished background
commands, so without the bridge a Codex task sees new mail only at its next
Pseudolife call. The doorbell wakes an idle task, desktop app included,
through Codex's own `codex queue` command. That command persists a message which
every app-server sharing the Codex home dispatches to the task once it is loaded
and idle; app-servers poll for it about every 10 seconds.

It is on by default since 2026-09-28 (before that, opt-in with
`PSEUDOLIFE_CODEX_DOORBELL=1`) whenever the shim finds a `codex` CLI and the
coordination adapter is up (on by default with a bearer token, off with
`PSEUDOLIFE_AGENT_COORDINATION=0`, which stays the master off switch). It
rings only when the daemon decides a message should wake the task: the task
is parked with a declared need and the message plausibly clears it, an
unparked task receives capped urgent mail with turn state unknown, or the
message is a signed one from the maintainer, from the project's conductor or
says that a lease was granted to the task (see the
`wake` caps under [Experimental agent coordination](#experimental-agent-coordination)).
Set these in the Pseudolife MCP server's environment, next to
`PSEUDOLIFE_AGENT_COORDINATION`, to turn it off or to name the CLI:

```toml
# Opt out (any value but 1/true/yes/on):
PSEUDOLIFE_CODEX_DOORBELL = "0"
# Optional: an absolute path; otherwise `codex` is looked up on PATH, then
# in the desktop app's own bin directory.
PSEUDOLIFE_CODEX_BIN = 'C:\path\to\codex.exe'
```

Reconnect the MCP server afterwards; the installer does not set either
value. The lookup uses absolute PATH directories only, never the working
directory (the task's checkout), so a repository cannot supply its own
`codex`; on Windows it then looks in the desktop app's
`%LOCALAPPDATA%\OpenAI\Codex\bin\<build>\codex.exe` (newest build), so a
desktop-only install rings too. A `PSEUDOLIFE_CODEX_BIN` that is relative or
does not exist turns the doorbell off rather than falling back to PATH. With
no CLI found the default stays quiet and falls back to pull delivery;
`pseudolife-mcp doctor` reports `doorbell: off (no codex CLI)`, and an
explicit `=1` says so on stderr. With a non-default Codex home, give the
server `CODEX_HOME` too, in its `env` or through `env_vars`: Codex does not
necessarily pass it to MCP servers, and without it `codex queue` writes to the
default home's queue, which no app-server of the task's home reads.

A woken task reads its mail with `memory_message receive`, so the task needs
`memory_message` approved in Codex's tool configuration; without that
approval a woken task stalls on an approval prompt until someone answers it
(the 2026-09-12 validation record's complete-path test approved it explicitly).
Hook setup sets that approval when you approve the hooks
([Codex CLI and desktop](#codex-cli-and-desktop)).

- **When it rings.** After each heartbeat, the shim queues a notice for an
  eligible daemon `rung` decision, or explicit permission for one capped urgent
  unknown-state bell, with new unshown addressed mail and 30 seconds quiet on
  Pseudolife. The quiet interval is a rate guard, not proof of native idle state.
  A parked need supplies intended-idle eligibility. Plain mail to an unparked
  task never rings it. Urgent unparked Codex mail spends the existing urgent,
  recipient, nightly and stagger caps before any recent-activity hint branch.
  With an armed queue listener, the sender receives `no_path`,
  `reason: no_steer_path`, `delivery: queue_pending`, `recipient_state: unknown`
  and `queue_allowed: true`. This authorizes one queued bell labelled
  `turn state unknown`; it does not prove a turn is idle or interrupt an active
  turn. A known-busy attention hint remains pull/hint delivery. No desktop
  steer route is proved or enabled.
  Historical database ring grants also require the current live park and
  retained audit ordering proving the grant follows its latest park update.
  Clearing, expiry or refinement invalidates the old grant, even when clock
  stamps repeat or go backwards. Missing audit evidence stays pending for
  pull/hints; serving does not rewrite the grant or spend its caps again.
  Pre-update attention rows without explicit unknown-state queue permission also
  remain hint-only; new urgent mail takes the current capped decision.
  A still-valid Codex grant is explicitly repeated until its originating
  message is acknowledged or expires, with the original `ring_at` and message
  expiry; the 25-second handoff window used by other clients cannot erase a
  grant while it waits for the quiet interval or a stagger. Each attach or
  heartbeat replaces the adapter's ring authorization. A
  withdrawn or malformed offer clears its retained offer, delayed write and
  refused-marker retry, with best-effort removal of an existing ring marker.
  Withdrawal does not resolve a notice already submitted to the native queue.
- **What it says.** Queued text is a user message, so it contains only fixed
  agent-origin instructions, a pending count and a system-generated opaque
  nonce. Peer text, sender labels and message IDs never enter that notice.
  The idle notice asks the task to receive and acknowledge mail, act only
  within user-authorized work, and end if nothing is pending. The active
  attention hint and unknown-state queued bell instead say to continue the
  original task even if nothing is pending; they never ask an active task to
  park or end its turn.
- **Queue resolution.** Before starting the CLI, the shim reserves one private
  `<key>.bell-pending` record for the verified thread. Mailbox reads, acks,
  an empty mailbox or an unrelated new turn cannot resolve it. The original
  message's immutable expiry is recorded in the reservation before launch and
  is retained across restart. At that deadline an unresolved reservation may
  clear on the next normal observation as the authorized availability fallback
  `unresolved_expired`; there is no wall-clock timer. A private
  `<key>.bell-unresolved-expired` receipt precedes release of the matching nonce. Its
  receipt says `native_cancellation_unknown`. A native queue item may still be
  visible or dispatch later. This fallback does not claim cancellation,
  prompt arrival or delivery. A valid pre-update record lacking exact expiry
  gets one durable first-seen plus 24-hour upper bound, reported as
  `origin_expiry_unknown legacy_upper_bound`; restarting never renews it.
  Malformed, foreign or unsupported-version records stay fail-closed.
  The existing UserPromptSubmit hook records `<key>.bell-prompt-seen` only
  when the complete system-built notice and nonce exactly match that thread's
  pending record. This proves arrival at the native prompt hook, not model
  reading, mailbox acknowledgment or completed work; later hooks may still
  block the turn. That exact receipt also permits the next legitimate queue.
  Stored versioned system notice formats remain exact across wording updates.
  The hook retries brief lock contention for at most 250 milliseconds. Queue
  success is recorded separately as `queue_accepted` and pending with unknown
  host state.
- **How it fails.** The CLI runs in the background with a 20-second timeout,
  no `PSEUDOLIFE_*` variables and no Windows console window. Timeout or shim
  shutdown kills the CLI process tree using the existing Windows job object
  or process-tree fallback. Failure disables the doorbell for that shim and
  retains unresolved private state after ambiguous results, since failure may
  follow acceptance. A definite failure before CLI execution releases only
  its own unaccepted reservation; an empty reservation-lock failure keeps
  the still-valid offer retryable without inventing an outstanding notice.
  Expiry observation still runs while that shim's transport is disabled and
  never restarts the CLI. Malformed, missing or foreign receipt evidence never
  proves consumption. Pull delivery and hints continue. The digest ledger's
  `bell` entry records accepted/pending status; `attention` records
  `no_steer_path pending recipient_state_unknown`.
- **Limits.** Watching starts at the task's first Pseudolife call after MCP
  reconnect. An existing explicitly configured authenticated bridge remains
  separate; timeout or disconnect does not queue an alternate because the
  owner may already have accepted delivery. After downgrade, that snapshot
  stays covered while a guarded listener can ring for a later independently
  eligible arrival. No desktop steer endpoint is
  proved or enabled by default. Automatic queued-notice emission of
  UserPromptSubmit by the current desktop is unverified: if the exact hook
  receipt never arrives, the pending record continues to suppress later
  queue attempts until exact arrival evidence or the recorded expiry fallback,
  including after restart. Install the updated client hooks
  with the normal client update procedure to use this receipt path; updating
  server code alone cannot provide it. Pre-update queued notices have no
  correlation record and cannot be proven resolved by this mechanism.
  With more than five pending messages, arrivals hidden by same-heartbeat
  acks may still wait for a later hint or queue. `codex queue` refuses
  ephemeral tasks. Recipient acknowledgment remains separate evidence that
  mail was read, and `memory_message` approval is required to read it unattended.

### Audit log

The live mailbox forgets on purpose: bodies blank after 24 hours, rows go after
seven days, idle addresses are removed, and a status update overwrites the one
before it. The audit log (`coordination_events`, schema v42) is the durable
record of what happened on the board, kept for at least `audit_retention_days`.

Every board mutation appends one row in the same database transaction as the
mutation itself, so a refused or rolled-back call leaves no event and no event
exists without its change. The events are:

- `register`;
- `update` (the new values and the ones they replaced, which is the status
  history);
- `attach` and `detach`;
- `send` (with the full body; a burst to a project or the whole board writes
  one per recipient, each with its own body and salt and `fanout: {to,
  recipients}` in its payload);
- `read`, `ack` and `attempt`;
- the prune pass's `expire` (bodies blanked) and `prune` (messages and
  addresses removed);
- `bank_identity`;
- the lease events;
- the operator's restore `recover` and `rebind`;
- the operator's `redact` ([below](#redacting-a-body)).

A `read` records the first time a receive returned the message: an explicit
receive (`path: pull`), or the recipient's live-delivery adapter fetching it
for a wake attempt (`path: delivery`). The same time is stamped on the
message as `first_read_at`. The per-turn digest's 100-character preview is
not a read. Lease heartbeats are not logged: at the shim's 20-second cadence
one session would add about 4,300 rows a day, and `attach`/`detach` already
bracket each lease.

Each row carries a dense sequence number `seq`, the event, its actor (`agent`,
`daemon` or `operator`), the bearer principal the daemon verified for agent
actions (never a credential), the agent and recipient IDs, project and task,
the message ID, a JSON payload, `created_at`, the message's HLC stamp on `send`
(other events are ordered by `seq`: stamping every mutation would need the full
service initialization that mailbox calls deliberately avoid), and two hashes.
`hash` is sha256 of the previous row's hash followed by the row's canonical
content, so editing, inserting or reordering rows breaks the chain, and so does
removing any but the oldest (see below). Appends take a transaction-scoped
advisory lock after every board-row lock the mutation holds, which orders
writers on separate connections.

A `send` row written from schema v46 on keeps the message text in a separate
`body` column and a random 16-byte salt in `body_salt`, both outside the hash.
Its hashed payload holds sha256(salt || body) (`text_commitment`), and
neither the text nor its length, so the chain vouches for the body without
containing it, and an operator can remove one body without breaking the
chain. Redaction removes the salt with the body, so what stays in the chain
cannot be used to confirm a guess of what was removed. A `send` row written
before v46 has the text (`text`) inside its hashed payload and no `body`;
that body cannot be removed, and stays until audit retention removes the row.

Retention is separate from the mailbox. The prune pass that expires bodies also
removes the log's oldest rows once they are older than `audit_retention_days`.
It cuts on UTC day boundaries and removes only a fully expired prefix, so an
event stays at least the window. Normally it stays at most a day longer;
out-of-order timestamps can retain older rows behind a newer row until that
row also expires. The cut is always a prefix, recorded
as an `audit_prune` event naming the last removed row, and the surviving chain
starts from that anchor. `0` never prunes. The pass runs at most once a minute
and only while the board is in use (registration, sending or heartbeats on an
enabled board): a board that goes quiet, or has coordination disabled, keeps its
log, bodies included, until activity resumes.

A synthetic replay at the scale of the 2026-09-23/24 fifteen-session trial (40
agents and 623 messages, plus 15 status updates and 2 attachments per agent,
which the trial's export does not record) left 2,671 events in 1.6 MB including
indexes: 144.5 MB if every one of 90 nights were that busy
([artifact](../../evals/results/coordination-audit-volume-20260924.json)). In the
same run the append added 1.3 to 2.2 ms to the median send, receive and
acknowledgment on a local server, against a control arm with it disabled whose
own two runs differed by up to 0.6 ms. Status-update latency was too noisy there
to read (its two control runs were 1.8 ms apart), and with one writer at a time
the run did not measure waiting on the append lock.

The log as a whole is read by an operator, never by an agent: no MCP tool or
REST route exports or verifies it. The one slice an agent reads is its own
mail: `memory_message(action="history")` and `POST /api/coordination/history`
return the calling instance's retained sent and received messages
([Delivery and recovery](#delivery-and-recovery)).
`pseudolife-mcp board-audit` reaches the bank directly, through
`PSEUDOLIFE_MCP_DATABASE_URL`, else it runs inside the
`pseudolife-mcp-daemon` container;
`export` and `verify` read one read-only snapshot, so they are safe beside a
running daemon:

```sh
pseudolife-mcp board-audit export --task fix-week --since 2026-09-23 --out board.jsonl
pseudolife-mcp board-audit verify
```

`export` writes one JSON object per line, oldest first, to stdout or to a new
`--out` file, which it never overwrites. The native client writes an
owner-only archive and creates the output file only after the export
succeeds. Each line carries the row's columns, the parsed payload, and
`body` and `body_salt` (`null` except on a v46
`send` that has not been redacted). Prefer `--out` for anything you keep: a
PowerShell 5 `>` redirect writes UTF-16.

A `send` whose mail rang (a `rung` decision, a Codex `attention` grant, or
`no_path` with the ring queued for a listener) carries `wake_reason` in its
payload: what allowed the ring. That is `maintainer`, `conductor` or
`clearer` for an authority or a named clearer, with `delegate` or
`coordinator` for the conductor on rows from before the role's renames, else
`anyone`, `clears` or `urgent`. So an export shows which authority reopened a
session without the wake table, which it does not carry. Sends logged before
2026-10-03 have none.

The filters are:

- `--project` and `--task`;
- `--agent`: the acting agent or a message's recipient. It takes a full id,
  or a unique prefix of 8 or more characters, resolved against registered
  addresses and the log's own ids, so an address the prune pass removed still
  resolves; an ambiguous prefix is refused naming the candidates;
- `--since` / `--until`: epoch seconds or ISO 8601; a time without an offset
  is local.

The daemon's `expire`, `prune` and `audit_prune` rows and the operator's
`recover` carry no project or task and name agents only in their payload, so
a filtered export leaves them out.

`verify` walks the chain and prints one JSON report: `ok`, the number of
`events`, `first_seq`, the head (`head_seq`, `head_hash`, `head_created_at`),
and `start_cut`, the cut the log starts from once retention has removed its
oldest rows. It exits 0 when the chain is intact, and 2 when it could not
check. It exits 1 with the first failing `seq` and a `reason`:

- `sequence_gap`, `broken_link`, `hash_mismatch` or `unanchored_start` for
  the chain;
- `body_mismatch` for a body that, with its salt, does not open the
  commitment its `send` row's payload holds, a body on any other row, a salt
  left without its body, or a body or salt written back after a `redact` row
  named it;
- `body_missing` for a v46 `send` whose body is gone without a later operator
  `redact` row that names it and says it removed the body (reported after the
  whole walk, since that row comes later);
- `body_not_exported` for a v46 `send` in an export that has no `body` fields
  at all;
- `head_missing`, `head_mismatch` or `head_pruned` for an expected head.

`verify --input <file>` checks an export file instead of the bank; the export
must be unfiltered, since a filtered one has gaps, and a line that repeats a
key is refused. Export and verify with a v46 or later CLI: an export written
by an older one has no `body` fields, so its v46 sends fail as
`body_not_exported`, and an older `verify` checks no bodies at all. An export
of a pre-v46 log still verifies. In the Docker tier, run it on the daemon's
host: with no database URL in the shell it runs itself inside the daemon
container, which has one, and files it names (`--out`, `--append`,
`--durations`) stay on the host.

What `verify` shows: no row was edited, inserted or reordered, and none was
removed except the oldest, behind a cut record whose own fields add up (written
by the daemon, a window of at least a day, the cutoff that window gives at its
time, and a first surviving row no older than that cutoff; retention removes
only an expired prefix, so a later row stamped before the cutoff can remain).
No v46 body was edited, and none was removed except behind a `redact` row.
What it cannot show on its own, because no secret is involved: that the
newest rows were not dropped; that the table was not rewritten with every
hash recomputed; that the oldest rows were not removed by someone who
also appended a consistent cut record; and that a body was not removed by
someone who also appended a consistent `redact` row (which then stays in the
log, reason and all, like the operator's own).
Record `head_seq:head_hash` and `head_created_at` from each `verify` somewhere
outside the bank, and later run `verify --expect-head SEQ:HASH`. That catches
the first two. The third needs a series of recorded heads: retention never
removes a row created at or after its cutoff, so a recorded head that comes
back `head_pruned` although its `head_created_at` is at or after
`start_cut.cutoff` means rows went that retention would have kept (unless the
daemon's clock stepped backwards, or the window was raised since). A forged
cut stamped with the current time and your configured window passes
everything else. For history you must be able to prove, keep periodic `--out`
exports (privately) and check them with `verify --input`. The log records mutations made through
the coordination store; a direct SQL edit of the mailbox tables leaves no event.
It proves what was sent and by which verified principal, not that a message was
true.

The log is private data. It holds message bodies verbatim for the whole
retention window unless an operator redacts one, and bodies carry machine
paths and usernames. It lives only in the bank database and its full backups,
portable `export`/`import` archives omit it, and the CLI writes only to stdout
or a local file you name. Keep exports out of repositories and anywhere public.

#### Redacting a body

A body that must not stay in the log (a credential pasted into a message by
mistake) can be removed by the operator, never by an agent: there is no MCP
tool or REST route for it.

```sh
pseudolife-mcp board-audit redact --message-id <id> --reason "pasted a credential"
```

`--message-id` takes the full id or a unique prefix of 8 or more characters
(an ambiguous one is refused naming the candidates). A message sent to a
project or to `all` is one copy per recipient: redacting one leaves the
others, so the result lists them as `other_copies` (and says so on stderr);
redact each. In one transaction it blanks the `send` row's `body` and `body_salt`, blanks
the live copy in the mailbox if prune has not already and ends its delivery,
and appends a
chained `redact` row (actor `operator`, the message's agents, project and task,
and a payload naming the message, the `send` row's `seq`, the reason and
`audit_copy: removed`). After the commit it runs `VACUUM (ANALYZE)
coordination_events, coordination_messages` and `VACUUM pg_statistic`: the old
row versions that still hold the body are freed for reuse, and the planner
statistics are rebuilt, since `ANALYZE` copies sampled column values under
1 kB (bodies, salts, live texts, request fingerprints) word for word into
`pg_statistic`, where they would otherwise stay until the next automatic
analyze. It prints one JSON result, `{"ok": true, "message_id", "seq",
"redact_seq", "redact_hash", "expect_head", "live_body_cleared", "audit_copy",
"vacuumed"}`, and exits 0. Record `expect_head` outside the bank, as for
`verify`: a later `verify --expect-head` with it shows the redaction's own
record is still there. A failed vacuum does not undo the redaction; the result
says `"vacuumed": false`, and you can run both `VACUUM`s later. It says the
same, and prints Postgres's warning, when Postgres skipped a step instead of
failing it: a role that may not vacuum or analyze a table gets a warning and a
skip, and a skipped `ANALYZE` leaves the body in the statistics, so run the
two `VACUUM`s as the tables' owner or a superuser.

A message sent before v46 has its body inside the hashed payload, which cannot
change: that audit copy stays until retention removes the `send` row. While
its live copy is still in the mailbox (up to 24 hours), `redact` blanks it and
takes it out of delivery all the same, logging `audit_copy: kept`, and says so
on stderr. With audit retention under seven days, a message's `send` row can
go before its mailbox row's request fingerprint does; `redact` still blanks
that fingerprint (and any live text), logs `audit_copy: gone` with `"seq":
null` in the payload and the result, and says so on stderr.

It refuses, printing `{"ok": false, "message_id", "reason"}` and exiting 1:

- when neither the log nor the mailbox has the message (`message_not_found`:
  an unknown id, or one whose `send` row retention removed and whose mailbox
  row is gone too);
- when the message was sent before v46 and its live copy is gone
  (`body_in_hashed_payload`);
- when the body is already redacted (`already_redacted`);
- when `--reason` is blank, longer than 240 characters, holds a control,
  format or line or paragraph separator character (`invalid_reason`), or
  looks like a credential (`secret_like_body`).

It exits 2 when it could not run: the board busy (a row or the audit chain
locked for more than 5 seconds; nothing changed, retry), or a bank whose log
predates v46. It takes the same locks as the daemon's own board writes, so it
is safe beside a running daemon; in the Docker tier run it inside the daemon
container as for `verify`.

What redaction does not reach:

- audit copies of bodies sent before v46;
- full backups, WAL archives and `--out` exports taken earlier, which still
  hold the body (restoring such a backup brings it back, so redact again
  after a restore);
- the database's write-ahead log until the server recycles it;
- row versions a still-open snapshot (a long `export`) or a replication slot
  keeps the vacuum from freeing;
- the bytes of freed row versions, which a vacuum marks for reuse but does
  not overwrite (`VACUUM FULL` rewrites a table);
- the superseded statistics row, when the role running `redact` may not
  vacuum `pg_statistic` (reported as above; autovacuum frees it later);
- whatever the recipient already read.

What stays in the bank cannot confirm a guess of the body: the `send` row
keeps only its salted commitment, and the salt goes with the body; the
mailbox row's request fingerprint (a sha256 over the recipient, body, reply
and expiry, kept seven days for retries) is blanked too, so a retry of the
redacted request is refused as `request_conflict`. The reason is hashed into
the chain for good; describe the mistake, never repeat the secret.

#### Coordination telemetry

`pseudolife-mcp board-audit stats` turns the log, the v49
`coordination_wakes` table and the suite lock's durations file into one
JSON object of coordination telemetry for a window (default the last 24
hours), so a maintainer can see whether mail moves, rings land and parks
clear without reading an export:

```sh
pseudolife-mcp board-audit stats
pseudolife-mcp board-audit stats --since 2026-09-27 --until 2026-09-28 --out stats.json
pseudolife-mcp board-audit stats --append ~/board-stats.jsonl
```

It reads one read-only snapshot like `export`, so it is safe beside a running
daemon (in the Docker tier, inside the daemon container). `--since` /
`--until` take epoch seconds or ISO 8601 (a time without an offset is local);
the window is `[since, until)` and every figure is as of `until`: a send
still unread then counts as unread, a park still standing as open, a ring not
yet served as never served. Events from up to 7 days before `since` (the
longest a park can stand) are read only to know which parks stood or had
lapsed when the window opened; a park set before the window is not counted.
`--out` writes a new file (never
replaced), `--append` adds one line to a JSON lines log (created if missing);
with neither the object goes to stdout. `--input <export>` reads an export
file instead of the bank, clipped to the same span (wake rows are not
exported, so wake precision is empty there). `--durations` names the suite lock's
`full-suite.durations.jsonl` (default: the lock directory,
`PSEUDOLIFE_SUITE_LOCK_DIR` or `~/.pseudolife-mcp/locks`).

The object (`"shape": 1`) carries `report`, `shape`, `version` (the client's),
`generated_at`, `window` (`since`, `until`, `hours`), `sources` (where
events, wakes and durations came from: `bank`, `export`, `none`, `file`,
`absent`), `events` (`total` and `by_kind`), and five sections. Percentiles
are nearest-rank, in seconds, with the sample size beside them (`{"n", "p50",
"p95"}`, `null` where there is no sample).

- `mail_latency`: send to first read (the `send` event to the `read` event the
  daemon logs once per message): `sends`, `read`, `unread`, `seconds`,
  then the same `by_decision` (the send's wake decision: `rung`, `nudged`,
  `hinted`, `withheld`, `no_path`, `capped`, `not_needed`, or `unknown` for a
  send from before v49; `nudged`, a ring to an idle session that never
  parked, appears only for sends before 2026-10-02) and `by_principal`
  (the recipient's principal, as
  the log saw it act in the window, else `unknown`). For a session with a
  live channel the first read is usually the adapter pushing the mail in
  (`path: delivery`), so there it measures delivery, not the model reading.
- `wake_precision`: for each `rung` or (before 2026-10-02) `nudged` row
  decided in the window,
  whether it was `served` to the recipient's adapter before `until` (`never_served`,
  `share_never_served`, `seconds_to_served`), whether the recipient acted on
  the board (an update, read, ack, send or register; not the adapter's own
  delivery reads) within 120 s of being
  served (`acted_after_served`, `share_acted_after_served`), and, where the
  Stop hook posted its [woke marker](#waking-an-idle-claude-code-session-the-stop-hook)
  within an hour of the serve, the same from the turn actually starting
  (`woke`, `share_woke`, `seconds_served_to_woke`, `acted_after_woke`,
  `share_acted_after_woke`); overall and `by_decision`.
- `park_outcomes`: parks set in the window, read as the daemon applies
  updates (the live-park rule): an `update` setting `park_reason` while no
  park stands starts a park; one setting it, or any other park field, while
  a park stands refines that park, which then counts under its latest
  reason; a lapsed park's fields stay on the row, but the next park is a new
  one and the lapsed one ended at its expiry (logs written before that rule,
  when a park field could revive a lapsed park, are read as that daemon
  applied them). `parks`, how each ended in `cleared` (`send`: a `rung`
  message reached the agent between the park and its clearing update;
  `owner_update`: the agent cleared it with no ring in between, by a null
  reason or an update whose `task` differs from the stored one (in logs written
  before #2393, also by a plain status, which then cleared a park);
  `expiry`: `park_expires` passed before any
  clearing and by `until`; `open`: still standing at `until`),
  `seconds_to_clear` over the first two, then the same `by_reason`. A park
  set before the 7-day lookback is never counted.
- `sends_per_session_hour`: `sends` in the window over attached
  `session_hours` (from an `attach` that is not a renewal to the same
  address's `detach`, a `prune` removing it, or `until`, clipped to the
  window; heartbeats are not logged, so an address attached before the window
  with no fresh attach in it counts no hours, though its sends still count)
  and their `rate`, overall and `by_principal` (the sender's).
- `suite_lock`: the full-suite `runs` whose `ended` stamp falls in the
  window, their `hold` and, where the record carries `queued_at` and
  `started_at` (runs since this release), their `queue_wait`.

Only counts, seconds, decision and reason names, principal names and version
strings leave the tool: no message body, no agent id (not even a prefix),
no path, no worktree and no user name is copied from any input, so the
object can be kept beside a PR or a report where an export never could.

#### Secret-shaped text

The board refuses text shaped like a credential wherever it would keep it: a
message body, its request id and its `clears` (`send`); a status, project or
task (`register` and `update`, including `memory_agents update`; project and
task are copied into every later audit row by that agent); a session's name
(the same two and `heartbeat`); a label, episode or capability name
(`register`); the text of a park or a subagent's label (`update`); a lease
name or purpose (`lease`, `release` and `leases`, including
`memory_agents claim`, whose status is the purpose); and a redaction reason.
The call fails with `secret_like_body` (HTTP 400 on the REST API) before the
text is stored anywhere, and the error never repeats the text. (The daemon's
own once-a-minute prune pass may run first on `register` and `send`; it
involves no caller text.)

The shapes are:

- GitHub tokens (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_` with 36 or more
  characters, `github_pat_`), GitLab `glpat-` and Hugging Face `hf_`;
- Anthropic `sk-ant-`, OpenAI-style `sk-` and Stripe `sk_live_`/`rk_live_`
  keys, and Google `AIza` API keys;
- AWS access key ids (`AKIA`/`ASIA`) and secret access keys;
- Slack `xox` tokens, JWTs and a `Bearer` token;
- the password in a DSN (`postgresql://user:<password>@host`) and PEM
  private-key headers;
- a key whose name contains `secret`, `token`, `password`, `passwd`,
  `credential`, `key`, `auth` or `bearer` (such as `PSEUDOLIFE_MCP_TOKENS`,
  `X-PL-Agent-Key` or `private_key`) given a generated-looking value after
  `:`, `=` or, for a `--flag`, a space.

A value is split at `,`, `:` and `=`, so each token in a principal map
(`name:token,name:token`) counts on its own, and a piece counts when it is 20
or more characters of letters and digits with lower case, upper case and
digits all present, or 32 or more in one unbroken run (no `_` or `-`, which
word-joined identifiers have). Where a prefix also starts ordinary
identifiers (`ghs_`, `github_pat_`, `sk-`), the rest must look generated too.

Not refused:

- ordinary prose about tokens and secrets;
- git SHAs, digests (whole or truncated), UUIDs, message and agent ids;
- anything with a `/` after a key (paths, branches, `owner/repo`);
- names, words, word-joined identifiers and counts;
- placeholders (`<token>`, `$VAR`, `${VAR}`).

Single-case passwords shorter than 32 characters get through; this is a net
for common shapes, not a guarantee, and a v46 body it misses can still be
redacted. Over the 2026-09-23/24 fifteen-session trial's board export it
refused none of the 816 message bodies and request ids, the 25 statuses, or
the labels, projects, tasks and episodes of its 26 agents.

### Coordination report

Historical: `evals/coordination_report.py` ran on the frozen Python package
and was deleted on 29 November 2026 with the other frozen Python evals. The
commands below no longer run; the committed baseline stays as its evidence.

`evals/coordination_report.py` turns a board record into an aggregate-only
report, the measure a coordination change is judged by: a change should beat
the committed baseline of the 2026-09-23/24 trial
([artifact](../../evals/results/coordination-baseline-20260924.json)) by more
than night-to-night noise. One night is a reference point, not an interval:
that noise stays unmeasured until a second comparable night is reported. The
report reads an audit export, or the older whole-board export the trial was
recorded in, and writes a new JSON file plus a Markdown rendering beside it. It
never replaces either without `--force`, and never its own input:

```sh
pseudolife-mcp board-audit export --out board.jsonl
python -m evals.coordination_report board.jsonl --out night.json \
  --since 2026-09-26T16:00+10:00 --until 2026-09-27T08:00+10:00 \
  --window "evening=2026-09-26T16:00+10:00/2026-09-26T21:30+10:00"
```

Export the whole log and scope the report with `--since`/`--until` (messages
by send time; staleness is measured at `--until`). The report still reads the
registrations and statuses set before the scope, which an export filtered at
the source drops: it flags such an export (a gap in its sequence, or a start no
retention cut anchors). In a filtered export, a recipient that registered
before the cut and did not act after it appears under the principal `unknown`,
and staleness counts the agents with no status event.

It reports acknowledgement latency (median, p90, acknowledged and never
acknowledged) per recipient principal, overall and in each `--window`
(`LABEL=START/END` by send time, epoch seconds or ISO 8601 with an offset,
either side may be left open); the share of acknowledgements that covered three
or more messages at once; each directed pair's busiest 60 minutes; near-identical
fan-out bursts; the kind mix; SUITE-START/SUITE-END traffic and baton passes;
status staleness from an audit export (the older export has no status history),
leaving out detached and revoked sessions, whose statuses no peer is shown; and
resources agents coordinated by hand repeatedly, listed as candidate lease
declarations with counts only. Every metric carries its definition in the
output. Wakes per session-hour, requests past their reply-by time and the time
to answer a NEEDS-HUMAN message are `null` until the schema records what they
need.

The kind mix uses a message's declared `kind` when the event carries one and
otherwise a tag-first heuristic over the body, hand-calibrated on the trial and
marked `heuristic` in the output. Some of its rules depend on which agent
coordinates: `--coordinator auto` (the default) picks the agent with the most
distinct counterparties, `none` turns those rules off, and an agent id names
one.

The report is aggregate-only by construction. Bodies, labels, statuses, tasks,
projects and paths are matched against fixed keyword lists in memory and only
counts are written; agents appear as `<principal>-<n>` in first-seen order, and
no raw id or input path reaches either file. A principal is written by name
only when it is one of the installer's role names (`default`, `claude-code`,
`claude-desktop`, `codex`, `gemini`, `mcp-client`); any other is written as
`principal-<n>`, because an operator-chosen principal can be a username or a
host. `--keep-principal NAME` keeps one you know to be a role. Window labels are
limited to 40 letters, digits, spaces and `:._+-`. The input itself stays
private.

### Delivery and recovery

Use ordinary `pseudolife-mcp` for authenticated pull messaging. The optional
`pseudolife-mcp channel` mode also requires `PSEUDOLIFE_AGENT_WAKE=1` to emit live
events, plus the host's preview launch opt-in. The cached coordination digest
can appear in tool responses (once per change, then a one-line reminder every
tenth call); attaching it adds no network request to the tool path and never
acknowledges mail. Optional adapter startup requests cancellation after three
seconds, then waits for bounded in-flight request cleanup before falling back
to ordinary memory service. This is not a three-second ceiling on total shim
startup time.

Messages have one recipient. Sending confirms durable enqueue; receiving
without `ack=true` does not acknowledge. The recipient explicitly acknowledges a
message ID (or receives with `ack=true`), and an
acknowledgment does not mean the requested work is complete. Retries reuse the
same sender request key and content. Coordination traffic is not added to bands,
cortex, graph, retrieval or dream input by the messaging APIs. Store a useful
decision explicitly as ordinary memory if it should become durable knowledge.

Initial limits are:

- 8192 UTF-8 bytes per message;
- 256 pending messages per recipient;
- 60 new sends per sender per minute (a send to a project or to `all` counts
  as one, so a sender can reach at most 60 × 50 mailboxes a minute);
- 50 messages per receive page.

Live receive stops serving bodies after 24 hours; request-key metadata is
retained for seven days. The [audit log](#audit-log) keeps its own copy of
every body for `audit_retention_days`, unless the operator
[redacts](#redacting-a-body) it.

Receive adds `continuity`: `status` is `messages`, `empty`,
`expired_unacknowledged`, or `retention_gap`; `expired_unacknowledged` counts
unacknowledged expired messages after the supplied cursor that remain inside
the metadata window. `metadata_gap` means sequence metadata after that cursor
has left the window, so the API cannot establish whether those messages were
acknowledged. `high_water` is the mailbox's latest allocated sequence, and
`metadata_retention_seconds` states the bound. Expired bodies are never included.
These fields do not advance the receive cursor or acknowledge mail. A cursor
ahead of the mailbox still returns `invalid_cursor`, with `cursor_ahead` detail;
malformed and foreign-mailbox cursors remain `invalid_cursor`.

`memory_message(action="history")` and `POST /api/coordination/history` read a
bounded slice of this authenticated instance's sent and received audit mail.
They require the same bearer, bank binding and instance credentials as receive;
another instance, even under the same principal, cannot inspect this mailbox.
An addressed recipient can read mail sent by another principal. Optional
`peer` is an exact agent ID, including an address already pruned from the board;
prefixes are not resolved. `limit` is 1–50 (default 50). Results contain
`messages`, `has_more`, a separate `after` cursor, `retention_days`, and the
UTC-day `retained_since` bound (`null` when configured retention is unlimited).
Pass the history cursor only to history, and omit it when changing the peer
filter. Audit retention applies even before the next prune pass; an already
pruned send event cannot be reconstructed, and pre-audit mail has no history.

Each historical message carries its sender, recipient, sorted `participants`
pair, `reply_to`, original recipient sequence, timestamps and acknowledgment
state. A reply ID may reference mail outside the retained slice; no thread root
is inferred. `body_state` is `retained`, `redacted`, or `unavailable`; a redacted
body is `null`, including legacy bodies that remain in an operator-only hashed
audit payload. `state` is `pending`, `expired`, or `acknowledged`, reflecting
recorded delivery state, with acknowledgment taking precedence over expiry.
Operator redaction also expires the live message; history reflects that expiry.
History is context: reading it does not stamp first-read telemetry, acknowledge,
retry, requeue, wake an agent, or add anything to dream input. It never returns
audit salts, commitments or request fingerprints.

Text shaped like a credential (a body, request id, status, scope field, or
lease name or purpose) is refused with `secret_like_body`
([secret-shaped text](#secret-shaped-text)).
Opportunistic pruning runs at most once per minute during registration, sending
or heartbeats. Expired bodies remain unservable even when no adapter is running
to trigger physical cleanup. Full queues and rate limits return explicit errors.
Live delivery attempts a message at most three times in total across
attachments; past that it is left for explicit receive, so one unacknowledged
message cannot wake the host on every restart.

The same prune pass removes an address that is referenced by no retained
message and has had neither its own activity nor a lease for seven days, or
for one hour when its adapter registered without a state file
(`capabilities.resumable: false`), since nothing can attach to that address
again. A held lease keeps a live shim's address even while it is idle, so a
daemon restart or a host sleep shorter than that window cannot retire it; if
a state-less address is ever retired, its adapter registers a fresh one
instead of stopping. Addresses that predate the flag keep the seven-day rule.

Idle means no register, update, new attachment, send, acknowledgment or
forwarded tool call: the adapter's lease heartbeat counts as activity only
when the shim forwarded a tool call since the previous one, and an adapter
re-attaching under its own attachment ID (after a daemon outage or a host
sleep) is recovering its lease, not acting, so a parked shim is neither
ranked nor retained as a working one. A client that only reads must
acknowledge what it reads, or hold a lease, to stay registered.

`memory_agents(action="list")`
shows peers active within the last hour, or within the last three hours while
they hold a lease, leased first, and a parked session for as long as its park
stands if the board can ring it through T3 Code. `project=` leaves out the peers
of other projects; capital and small letters make no difference. The list
reports the number of other matching peers
as `idle_omitted` and sets `truncated` when the page cut listed peers; a peer's
public agent ID stays addressable while its row exists. Each listed peer
carries `status_set_at`, `status_age` and `status_stale`. The time comes from
the [audit log](#audit-log): the newest registration or status update. A status
the log no longer covers is reported as older than the log's oldest event, for
example `more than 21 hours ago`. A non-empty status older than two hours is
marked stale. The two-hour and three-hour windows come from the first day of
the live audit log (2026-09-25). Working agents refreshed their status within
34 minutes at p95 and never went more than 51 minutes between board actions
inside a work block. Idle stretches ran 5.4 hours or longer.

Claude Desktop's app-level entry (writer ID `claude-desktop`) is one process
serving every conversation in the app, so it registers no coordination
address: whichever conversation called it would post, set status and read
mail as all of them. It refuses `memory_agents` `update`, `claim` and
`release`, and `memory_message`, with an error saying why, prepends the same advice to its MCP
instructions, and its `memory_agents(action="list")` shows open sessions only,
not the board. A Claude Code session makes those calls on its own per-session
server. In the Desktop app's Code tab that works only while the two entries have
different names: the installer registers the app-level entry as
`pseudolife-desktop` and Claude Code's per-session server as
`pseudolife-memory`, because where the names match, Desktop serves the Code
tab from its app-level entry.
The writer ID is operator configuration, not authentication: the guard keeps
honestly configured clients apart, while the daemon itself refuses any board
write that carries no instance credential.

For a custom cloud/ChatGPT/Dot launcher that shares one stdio shim among
conversations, set `PSEUDOLIFE_MCP_SHARED_HOST=1` in that launcher's environment
and restart its shim. The known `tunnel` writer uses the same guard automatically;
setting the marker to `0` does not disable it for `tunnel` or `claude-desktop`.
Any value except empty, `0`, `false`, `no` or `off` (trimmed and
case-insensitive) turns the guard on, so a mistyped marker fails closed.
The shared shim refuses all `memory_message` actions and `memory_agents`
`update`, `claim` and `release` before sending them upstream, even when
coordination or channel delivery is explicitly enabled. It serves no board
check-in and binds no adapter or Codex thread registry. Memory calls and
`memory_agents(action="list")` continue with the configured bearer principal.

The [OpenAI Plugin reference](https://developers.openai.com/plugins/reference)
documents `_meta["openai/session"]` for correlating calls within a ChatGPT
conversation. This shared shim does not establish a trusted conversation
binding from that field: metadata, tool arguments, project/task labels and
the bearer principal's name cannot select another mailbox. A principal named
`codex` does not make a cloud launcher a session-aware Codex host. The supported
Codex transport still binds threads through its own host path. Distinct cloud
conversation mailboxes remain unsupported through this shared shim; ordinary
memory access is available. Existing custom cloud deployments need the marker
and a restart separately from installing this code. No launch registration or
live cloud configuration is changed by this guard.

When Codex resumes, the previous shim may still hold the saved board
address. Board calls briefly retry that address. If a short deadline leaves
too little time to verify the attachment, `memory_agents(action="list")`
can return a reduced roster with a warning. Retry the call for the full
list. Ordinary memory calls remain available while the board reconnects.

An adapter with saved state registers a fresh address on its next start only when the authenticated
daemon explicitly confirms that the saved address no longer exists (pruned
after seven idle days with no retained mail, or absent from a restored
database, where `rebind` cannot restore it either). A bank-bound client first
verifies that the daemon is still its saved bank and principal. It keeps
the old state file beside it with a `.stale` suffix. When the daemon now maps
the same login to a different principal on the same bank (the machine was
paired again under another name, say), the next start also sets the file aside with a
`.stale` suffix and registers a new address; mail sent to the old address is
not carried over. A rejected bearer or instance credential, or a different
bank, preserves the saved address and requires corrected authentication or
the deliberate restore/rebind procedure; an HTTP status alone never proves
that an address should be replaced.

A subagent that a Claude Code session spawns with its Agent tool runs in the
same shim process, so its board calls carry the parent's identity (probed
2026-09-27: the subagent's `memory_agents(action="list")` left out the
parent's own row, as the list does for the caller, and its receive returned
the parent's cursor). Nothing in the shim can tell the two apart: a subagent's
status update overwrites the parent's, its `ack` marks the parent's mail read
before the parent sees it, and its `send` goes out under the parent's name.

So a subagent only reads the board (`memory_agents(action="list")`,
`memory_message(action="receive")` without `ack`, the read-only
`memory_message(action="history")`, `memory_search`), and the orchestrating
session owns the address.

The served check-in says so, and
since 2026-09-30 the Claude Code plugin enforces it: a PreToolUse hook
(`plugin/hooks/subagent-board-guard.sh`) sees the top-level `agent_id`
Claude Code puts in a subagent's hook input, and never in the parent's (an
`agent_id` inside the tool's arguments does not count), and denies that
subagent's `memory_agents` update, claim and release and `memory_message`
send and ack (and receive with `ack=true`, which acknowledges what it
returns), whatever the server's name. Its list, receive and history
pass, and so does every call the parent makes. The subagent reads the refusal as
`PreToolUse:<tool> hook error: Pseudolife board: refused ...`, which tells
it to ask the parent instead (probed on Claude Code 2.1.283: the child's
update never reached the server, its list and the parent's update did). A
payload the hook cannot read, and `PSEUDOLIFE_AGENT_COORDINATION` set to
anything but a yes, let the call through. Installs without the plugin keep
the instruction only. In Codex the same entry allows everything: a Codex
child has a board address of its own.

Claude Code subagents get no addresses of their own. With the plugin, its
subagent hooks list them on the parent's row (below), and the served check-in
asks a parent to name its subagents only when they do not appear; without it
the parent names them with
`memory_agents(action="update", children=["review storage", "tests"])`, at
most 8 labels of at most 40 characters. Peers see them as `children`, a list of
`{label, since}` in which the daemon stamps `since` and keeps it for a label
the next update carries over. Omitting `children` leaves it unchanged and `[]`
clears it; a children-only update does not move `status_set_at`.

Since schema v50 (maintainer decision 2026-09-30: subagents are liveness
information on their parent, not peers) the plugin keeps that list current
on its own. Its SubagentStart and SubagentStop hooks
(`plugin/hooks/subagent-board.sh`) read the payload's `agent_id` and
`agent_type`, find the session's board address in the `<key>.agent` file the
shim writes beside its digest (as the Stop hook does), and make one bounded
`POST /api/hook/subagent?agent=<id>&event=start|stop&child=<agent_id>&type=<agent_type>`
each: a start adds `{label: "<agent_type>#<first 8 of the id>", since,
agent_id}`, a stop removes it. SubagentStart carries no task description,
hence the label. The hooks are `async` (their answer is ignored) and fail
open: a down daemon, a refused bearer or a session without an address adds
nothing and never holds a subagent back.

A parent's `children=[...]` update replaces only its own labels and keeps the
live hook entries (`[]` clears the parent's labels); a hook never removes a
parent label; a parent label spelled like a live hook entry names that same
child. Hook entries have a cap of their own, eight, and never count against
the parent's eight labels, so a parent's update is never refused because of
them; past it a new start replaces the oldest hook entry.

A hook entry whose stop never came (a killed session, a hook that failed
open, or an async stop that overtook its own start) does not stay: past three
hours (`HOOK_CHILD_TTL`, the attached-idle window) it is no longer listed and
goes at the next write to the list, and a detach (the shim ending with its
session) clears every hook entry, logged as an `update` by the daemon; the
parent's own labels stay.

An update is one transaction: a refused `children` (more than eight labels, a
duplicate, one over 40 characters) applies nothing else sent with it, status
and park included, and the `invalid_children` detail says nothing was
updated. In Codex these hooks do nothing: a Codex native subagent has an
address of its own (next paragraph).

A Codex native subagent (spawned with `collaboration.spawn_agent`) runs on its
own thread, so it gets its own board address like any Codex thread (see
[Codex CLI and desktop](#codex-cli-and-desktop)), linked to its parent: the
row carries `parent_agent_id` and `subagent: true`. Its parent sends for it:
`memory_message(action="send")` from a subagent's address is refused with
`child_send_refused` ("a subagent does not send board mail; ask your parent
session"; HTTP 403 on REST), whether or not the parent has registered yet.
It still receives and acknowledges its own mail and sets its own status and
park record. A peer that sees a subagent working on something it is
touching messages the parent.

### Park records and the wake decision

A session that stops records why, so a peer's mail can wake it only when the
mail clears what it is waiting for (schema v49, maintainer decision
2026-09-28: on 2026-09-27 a session sat all night on a blocker that had
cleared, while any message could wake a session with nothing to wait for).
The **park record** lives on the agent row and is set through
`memory_agents(action="update", ...)`:

| Field | Meaning |
| --- | --- |
| `park_reason` | `done`, `blocked`, `needs_approval`, `needs_info`, `needs_resource` or `waiting_peer`; `""` (REST: `null`) clears the whole record |
| `park_needs` | What would clear it, one line (120 characters) |
| `park_clear_by` | Who can: an agent id, `maintainer`, a lease name, or `anyone` (120) |
| `park_resume` | What to do once cleared (240) |
| `park_expires` | An epoch after which the park no longer stands; a park set without one expires after 12 hours, and none may be more than 7 days ahead (`invalid_park`) |

Use `done` only when no follow-up is expected; urgent mail from the
maintainer, the maintainer's conductor for the project or your named clearer
still rings it. Waiting on a merge click or a review that may still bring fixes? Park
`needs_approval` with `park_clear_by` set to the reviewer's agent id or
`maintainer`, or `waiting_peer`. Signed maintainer mail and mail from the
project's conductor ring a `done` park without `urgent` too
([Reopening a done park](#reopening-a-done-park)). A park records intent; automatic wake requires
a live listener. Check the sender's wake receipt; `no_path` means mail is
queued for receive on a later turn. Claude Code's Stop hook keeps listening
while the session stays open (under T3 Code, only until T3 releases the idle
session, unless the board rings that session through T3 instead:
[Sessions run in T3 Code](#sessions-run-in-t3-code)), and a Codex
thread needs its doorbell active; without either, record that you are
reachable on your next turn. [Reopening a done park](#reopening-a-done-park) says who
counts as the maintainer and the conductor.

Before parking on a long dependency, make sure a host path is armed: the
[Stop hook](#waking-an-idle-claude-code-session-the-stop-hook) in Claude Code
(armed at every turn end while the session stays open),
[wait-mail](#waking-an-idle-session-pseudolife-mcp-wait-mail) without it, or the
[Codex doorbell](#codex-doorbell). Otherwise make the `next-turn-only`
limitation explicit. A sender checks the receipt instead of assuming that
an installed hook wakes an idle recipient. On `no_path`, use the recipient
host's messaging tool when available: Claude Desktop's session `send_message`
starts a user turn, and so does a message sent through T3 Code to a T3 Code
thread ([Sessions run in T3 Code](#sessions-run-in-t3-code)). If no host path is available, expect delivery on the next
turn and tell the maintainer when the dependency is urgent. Peer text still
does not grant approval.

A send that would wake a T3 Code session that T3 has released (one that
clears its park, an urgent send, a lease grant, or the maintainer's or
conductor's) answers `no_path` with reason `host_unattended` (schema v60)
instead of reporting a ring when nothing can carry it, and to the recipient's own principal
it names the thread and a fixed line to send it
([Sessions run in T3 Code](#sessions-run-in-t3-code), "What the board knows").
Since schema v61 a session whose shim agreed to be rung through T3 is rung
by a fixed notice sent through T3 Code instead, while it is attached and,
after release, from an eligible session on its machine; that sender's
receipt reads `pending` or `rung` with `route: t3`
([Sessions run in T3 Code](#sessions-run-in-t3-code), "Rings through T3").

An omitted field stays; a refinement or a new reason keeps the standing
expiry. A park past its `park_expires` no longer stands: a new reason over
it is a new park, with the 12-hour default counted from then and none of
the lapsed park's `park_needs`, `park_clear_by` or `park_resume` carried
over.

A plain status update keeps a live park, `done` included, with its set
time and expiry unchanged, and its result carries `park_kept`, a line
naming the reason and saying how to end it, so a routine status while
parked is one short call: no status text ends a park. A live park ends only
by `park_reason` empty or null, a new park over it, an update whose `task`
differs from the stored one (with or without a status), or its
`park_expires` (12 hours after it was set unless given, at most 7 days; a
park over a live one keeps that park's expiry unless it gives one), so a
session that went back to work without clearing its park or changing its
task shows the park until then at most. A `done` park's `park_kept` line
says to send `park_reason` empty or the new task when work resumes. When a
new task clears a live park, the result carries a `warning` naming the
cleared reason and saying to send the park fields with the update to stay
parked, and a `cleared_park` object holding the five `park_*` values it
had. A status over a lapsed park clears its record; a `task` or
`children` update without a status leaves a lapsed record, and a `task`
that repeats the stored one leaves a live park too.
A park set or
refined from a T3 Code session carries a `warning` too (schema v60), saying
that T3 Code releases the session two minutes after its turn ends and that
mail then waits for its next turn: a Claude session's line names the
main-session background `pseudolife-mcp wait-mail --timeout 7000` that keeps
it open, and a Codex session's says Codex then stops its MCP servers, which
ends the doorbell. Once a Claude session's own shim has agreed to let the
board ring it through T3 (schema v61), its line says so instead: the board
rings it while it is attached and when one of its owner's Pseudolife
sessions on its machine sends it mail, and anything else waits for its next
turn. A shim nested in another session's tool shell, or a
session refused its route because another holds the thread, gets no line,
since the line would describe the wrong process. A park field
on its own refines a standing park and is refused (`invalid_park`) on an
unparked row or a lapsed park, as are an unknown reason and a bad expiry (the
MCP tool's schema lists the six reasons and `""`, and refuses any other value
with that list); credential-shaped text is `secret_like_body`.

Every peer row in `memory_agents(action="list")`, and the caller's own row in
the update result, carries the six `park_*` fields, `park_set_at` being the
daemon's stamp.
`memory_agents`' description asks sessions to park when they stop, and the
[Stop hook park gate](#waking-an-idle-claude-code-session-the-stop-hook) asks
once when a turn ends without one (in Codex, a child thread's stop is asked
under the child's own address). (The served check-in does not say it yet:
it is the text the check-in bench measured, and changes only with a new run.)

**The daemon decides, the shim rings.** `memory_message(action="send")` takes
two optional fields, `clears` (which parked need the message answers, 120
characters) and `urgent`, and returns `wake` beside the receipt:

| `wake.decision` | When | Extra fields |
| --- | --- | --- |
| `hinted` | ordinary mail to a recipient that is not parked and acted on the board within `active_seconds` (unparked Codex urgency takes the capped attention branch first); its next tool result carries the mail (a parked session has stopped, so it is decided on its park however recently it parked) | |
| `not_needed` | the recipient is parked `done` and the mail does not reopen it (`reason: parked_done`; see [Reopening a done park](#reopening-a-done-park)), or has not parked at all or its park has lapsed (`reason: no_park`) and the mail is not `urgent`: it is waiting on nobody, so the mail waits for its next turn (a `clears` changes nothing; there is no need to clear) | `reopen_by` for `parked_done`: who could reopen it |
| `no_path` | unparked Codex urgency has no proved steer path (`reason: no_steer_path`, `delivery: queue_pending`, `recipient_state: unknown`, `queue_allowed: true` for a capped unknown-state bell), or the mail would ring the recipient, but it has neither a live channel nor a currently armed ring listener; an installed or declared ring capability alone is insufficient | the parked need, if any; `reason: listener_unknown`, `listener_expired` or `listener_rearming` for an unarmed, expired or re-arming ring path; `fallback` (text) and `fallback_paths`, the other ways to reach that client: `codex_doorbell` and `maintainer_types` for a Codex thread, `t3_thread_send`, `claude_desktop_send_message` and `maintainer_types` for a Claude Code session; `reopened` for a reopened done park |
| `rung` | a live path is armed and the recipient is parked with a need the mail plausibly clears: the sender is `park_clear_by` (or, when that names a lease, released it or let it expire within the last 60 seconds, by the daemon's audit log; never for `maintainer`, an agent id or an id prefix), `park_clear_by` is `anyone`, `clears` names the need (the same words, or one's words as a run of whole words inside the other's, holding a word of four letters or more), or `urgent` within the sender's cap; or a non-Codex recipient has old board activity and is not parked (or its park lapsed) and the mail is `urgent`, within the same sender cap (`reason: urgent`); urgent mail from the maintainer or the maintainer's conductor for the recipient's project is `reason: maintainer` or `conductor` (`delegate` on rows recorded before the role's rename, `coordinator` before 0.16.1) and spends the authority budget instead; without `urgent`, a signed maintainer message (`reason: maintainer_message`), mail from that conductor (`reason: conductor`) and the daemon's message that a lease was granted to the recipient (`reason: lease_grant`) ring it whatever its park says; for any other mail a done park rings only for the urgent reopen described under [Reopening a done park](#reopening-a-done-park) | `ring_at`; `reopened: true` when that urgent reopen or mail from the project's conductor rings a done park (not for a signed maintainer message or a granted lease) |
| `pending` | only for a T3 Code recipient the board rings through T3 (schema v61): a path already holds the ring and will send its notice, so the sender does nothing and does not resend (`reason`: `host_starting`, `host_retrying`, `recipient_executor`, `staggered` or `held`) | `route: t3`, `note` |
| `withheld` | parked with a need the mail does not clear | `park_needs`, `park_clear_by`, `retry` (what would ring it: `urgent`, or `clears` naming the need) |
| `capped` | over a cap: `reason` names it (`recipient_hour`, `nightly`, `urgent_sender_hour`, `authority_sender_hour`, or `maintainer_hour` for signed maintainer messages to one recipient) | the parked need, if any; never with `maintainer_hour` |

`reason` says which branch decided (`active`, `parked_done`, `wake_disabled`,
`listener_unknown`, `listener_expired`, `listener_rearming`, `no_steer_path`,
`clearer`, `anyone`, `clears`, `urgent`, `maintainer`, `maintainer_message`,
`conductor`, `lease_grant`, `need_not_cleared`, `no_park`, or a cap). `rung`
is evidence of a known armed path at send time; it does not mean that a turn
started, that the recipient read the message, or that it acted.

A receipt for a recipient the board rings through T3 says what became of
its notice and carries `wake.route`: `t3`, or `listener` once a withdrawal
moved the ring back to the session's listener path (then the receipt is the
listener's). Only such a recipient's receipt has `route`; every other
receipt is unchanged. Beside `pending` it reads `rung` with `host_sent`,
`host_starting` (the notice is being sent now) or `host_unconfirmed` (T3
Code may have accepted it: the board does not send it again, and nor should
you); `no_path` with `host_unattended` (nothing can carry it now),
`host_send_failed` or `host_route_stale`, the receipts that need the
action their `fallback` names; `capped` with `host_cap`; or `not_needed`
with `host_satisfied` (the mail was read, the grant is gone or the park no
longer takes it, and no notice was sent). See
[Sessions run in T3 Code](#sessions-run-in-t3-code), "Rings through T3".

Chatter never rings, and regular mail never wakes (maintainer decision
2026-10-02): a parked recipient rings for mail that clears its need (any
mail, when it parked with `park_clear_by: anyone`), and
a non-Codex recipient retains its established urgent ring contract. Unparked
Codex urgency spends the sender's urgent allowance (the authority budget when
the sender is the maintainer or the project's conductor) and passes the same
per-recipient, nightly and stagger caps, and records attention with
`no_steer_path`. An armed queue listener may queue one fixed bell labelled
`turn state unknown`; neither its acceptance nor board recency proves native
idle state or steering. Without that listener, mail remains for pull/hints.
Ordinary recently active recipients remain `hinted`. From v49 until then an
idle session that had not parked was rung at most hourly (`nudged`) with a
request to park; that ring is gone. A `nudged` row decided before a daemon
update is kept for the Console's coordination timeline and `board-audit
stats`, but is never served to an adapter, and its mail is never delivered
through a live channel.

A retry of the same `request_id` repeats the first decision, and the audit
log's `send` event names it (a ring through T3 answers its receipt as the
ring's state now stands). Rings from one sender's burst are staggered by
`fan_out_stagger_seconds` through `ring_at`. Each ring is a
`coordination_wakes` row; the recipient's attach and heartbeat answers carry
the newest for one heartbeat interval after it is first served for other
clients. Codex receives an explicit still-valid grant until ACK/expiry or
current-park withdrawal (`wake`, with the original `ring_at` and originating
message expiry), so a quiet interval or stagger cannot lose its permission,
and the adapter takes each ring once.

A wake path is a live channel or an armed **ring path**. `ring` in
`capabilities` describes what an adapter can support; it does not prove a
listener is still running. The adapter reports `ring_armed_until` at attach
and heartbeat, a finite epoch capped by the daemon to 60 seconds and valid
only while that attachment is live. It renews that evidence only while a
recipient listener is armed. Missing evidence is `listener_unknown`; expired
evidence is `listener_expired`, except for a Claude Code session whose shim
is still attached: that one is open with its Stop-hook listener down, usually
working in the turn an earlier ring started (each ring ends the watcher until
the turn ends), and reads `listener_rearming`, whose fallback says the queued
ring fires at that turn's end with no resend needed.

Eligible parked ring mail without a listener remains queued for a later armed
listener; the send's `no_path` receipt remains the honest result at send
time. A pending queued ring survives an outage or a new attachment until its
mail is acknowledged or expires; the adapter suppresses repeat delivery
within one attachment generation. A daemon older than v49 refuses the attach
parameter once, and the adapter stops sending it.

The shim rings through its client's path: the Claude adapter writes
`<key>.ring` beside the digest (line 1 the digest watermark, line 2 the
decision and reason) at `ring_at` for the Stop hook, and the Codex doorbell
asks the adapter for a due ring at the moment it would otherwise run
`codex queue` (an offer whose mail the session has already seen, or that
has nothing pending, is dropped). Every ring's ledger line (`ring` from the
adapter, `wait` from the Stop hook, `bell` from the doorbell) carries the
decision and reason as a sixth column, and a Stop hook that fires posts a
`woke` marker the daemon logs for the address, so
[`board-audit stats`](#coordination-telemetry) can tell a ring that was
served from one whose turn started. Against a daemon older than v49 nothing
rings; pull delivery, tool-result hints and the prompt-hook digest are
unchanged.

#### What rings a session that is not parked

Plain mail to it waits for its next turn. These ring it, if it has a live wake
path:

- `urgent` mail, within the caps, once its own last board action is older than
  `active_seconds`; before that the mail is `hinted`. An unparked Codex thread
  gets one capped bell instead, because its turn state is unknown;
- a signed message from the maintainer;
- mail from the project's conductor, `urgent` or not;
- the daemon's message that a lease was granted to it.

The last three have limits of their own (see the `wake` caps under
[Experimental agent coordination](#experimental-agent-coordination)) and ring a
parked session too, whatever its park says.

#### Reopening a done park

A `done` park means "I expect no follow-up", not "unreachable" (maintainer
decision 2026-10-03: a coordinator's review of a finished PR surfaced two
required changes, and the session that opened it, parked `done`, answered
`parked_done`). A verified project conductor or signed maintainer mail can
ring it without `urgent`; this neither clears its park nor grants approval.
Other plain mail and ordinary peer urgency do not reopen it, including
`park_clear_by: anyone`. The permitted senders are:

- **the maintainer**: the sender's bearer principal is listed in
  `coordination.maintainer_principals` with `urgent` (`reason: maintainer`),
  or signed maintainer mail (`reason: maintainer_message`);
- **the maintainer's conductor for the project**: the operator made the
  sending session the conductor for the recipient's own, non-empty `project`
  with [`pseudolife-mcp lease conductor`](#leases-pseudolife-mcp-lease), and the grant has
  not expired, been released or been revoked (`reason: conductor`). The
  grant names one agent id, not a principal, and no session can take it, so
  it is a credential the maintainer hands out, not a board convention; a
  ring it causes still grants nothing;
- **the park's named clearer**, with `urgent`: `park_clear_by` is the sender's
  agent id, or a lease the sender just released (`reason: clearer`).

Authority comes from the bearer, the lease table and the recipient's own
park, never from the message: text that says "the maintainer says" or a
`clears` naming a lease counts for nothing. A reopen is a ring like any
other: the receipt carries `reopened: true` (a signed maintainer message rings
without that field), the recipient's next turn starts with the mail, and the Stop hook's park gate asks it to park again.
Waking grants nothing: the mail is still agent-origin, and approval still
comes from the maintainer in the session itself.

Holding the open `coordinator:<project>` lease counts for nothing here
(review of the first version, 2026-10-03, where it was the role): any
session can claim a free one, possibly steered by text it read, and every
session on a host may share one principal, so the lease lent its holder's
mail authority it was never given, a lease passed between sessions spread
the authority budget over several senders, and the first holder kept the
real coordinator out for up to a day. A session that holds it now is a
peer under the plain urgent allowance, and it blocks nothing, since the
conductor's grant is a separate lease no session can take. A principal list
(`coordinator_principals`) was not used for the same reason: it would name
every session on a host. The board-audit export's `send` events name the
authority each ring used (`wake_reason`).

The trust boundary is access to the bank's database, as for `lease break`
and `board-audit redact`: no MCP tool or REST action grants it. A session
whose shell can reach the database can make itself the conductor: wherever
it can read `ops/.env` or run `docker exec` on the daemon host. Keep that access away from sessions
you would not trust as your conductor. Grant one session's own address,
never a shared one: the Claude Desktop app's own MCP server, for example, is
one board address shared by every Desktop conversation, so granting it would
make all of them the conductor.

Conductor mail spends the sender's `wake.authority_per_sender_per_hour` (60)
instead of the plain urgent allowance (6), whether urgent or ordinary. It
bypasses the per-recipient, nightly and stagger caps; its own exhausted
allowance still returns `capped` with `reason: authority_sender_hour`. Legacy
maintainer-principal urgent mail retains peer caps; signed maintainer mail has
its independent budget. The sender must hold a live lease with a matching
operator or maintainer grant record for its current fence; a role label or
purpose text supplies no authority. A burst (`to: project:<name>` or `all`)
reaches only peers active within the last three hours, so address a session
that parked done longer ago directly. A named clearer's reopen spends the
plain urgent allowance. A done park still lapses after its `park_expires` (12
hours by default), after which the session is unparked and ordinary urgent
mail rings it as before; a done park does not expire sooner, since that would
let any peer's urgency reach a session that asked not to be reached.

A reopen needs a live listener like any ring, except on a T3 Code session
the board rings through T3, where it needs a session that can send the
notice and otherwise answers `host_unattended`
([Sessions run in T3 Code](#sessions-run-in-t3-code), "Rings through T3").
With none, the receipt is
`no_path` with the reason (`listener_unknown`, `listener_expired`,
`listener_rearming`, `wake_disabled`), `queued: true` (the ring is served when a listener arms)
and the other ways to reach that client in `fallback_paths`:

| Recipient | Listener the ring needs | `fallback_paths` |
| --- | --- | --- |
| Claude Code (CLI, Desktop Code tab, or a T3 Code thread) | the Stop hook's watcher, armed at every turn end (a failed turn's included, not an interrupted one's) while the session stays open (in T3 Code, only until T3 releases the idle session, after which the board rings it through T3 where the session agreed to that: see [Sessions run in T3 Code](#sessions-run-in-t3-code)), or a background `wait-mail` | `t3_thread_send` (only a T3 Code thread: a message sent through T3, from any live T3 Code thread or the `t3` command line on the machine that runs T3 Code, starts a turn and resumes a released thread), `claude_desktop_send_message` (only a Desktop Code-tab session: the host's session `send_message` starts a turn without the board), `maintainer_types`; the board cannot tell these hosts apart |
| Codex CLI or desktop | the [Codex doorbell](#codex-doorbell), which serves CLI and desktop threads alike | `codex_doorbell` (it re-arms at the thread's next Pseudolife call), `maintainer_types` |

`capabilities.codex` on a Codex row is the optional
[live delivery bridge](#optional-codex-live-delivery), not the doorbell: a
Codex CLI thread shows `codex: false` with a working doorbell. Whether a
ring can reach a thread right now is `ring: true` with a `ring_armed_until`
in the future. The doorbell watches a thread from its first Pseudolife call
after the MCP server starts, and turns itself off after a failed
`codex queue`, so a thread idle since a reconnect has no armed path until
someone types into it.

A host that unloads idle Codex threads ends the doorbell with them, because
unloading a thread stops its MCP servers and with them the shim that watches
it. T3 Code does this 120 seconds after the last turn it started itself
(measured on T3 Code 0.1.12, and the same in T3 Code Nightly
0.1.15-nightly.20261208.5887 and its source), so the doorbell reaches a T3
Code Codex thread only within that window. Once the shim's board attachment
then ends (at once when the shim closes cleanly, otherwise within about a
minute, during which a receipt can still read `rung` with nothing
listening), a sender's receipt is `no_path` with `listener_expired` and the
mail waits for the session's next turn, so a Codex session parked under T3
Code says `next-turn-only`. A turn the
doorbell does start under T3 Code runs, but T3's thread view does not show
it (`pingdotgg/t3code#23919`, open on 9 December 2026). A message sent
through T3 still starts a turn in a released Codex thread, although a Codex
row's `fallback_paths` does not list `t3_thread_send`, because the board
cannot tell a T3 Code Codex thread from any other; see
[Sessions run in T3 Code](#sessions-run-in-t3-code).

A coordinator waiting on verdicts from several peers parks
`park_clear_by: anyone`, or names the need so a verdict's `clears` matches
it: a park naming one peer withholds the others' plain mail, and the
`withheld` receipt's `retry` tells each sender what would ring it.

**When the board itself is down.** Board mail, rings and leases live on the
daemon's host, so a host outage takes all of them down at once (2026-10-03:
seven hours). Claude Desktop's session `send_message` needs no daemon and
keeps working for Code-tab sessions; a Codex session, or a Claude Code CLI
session, is reached only by the maintainer typing into its window. Keep a
note of what was relayed off the board, and post it to the board, with
statuses brought up to date, once the daemon answers again.

`pseudolife-mcp channel` is the optional Claude Code preview transport. Host
delivery requires explicit preview opt-in and recipient wake configuration;
protocol tests alone do not establish compatibility with an installed host.
Only addressed messages may wake an opted-in recipient, and since v49 the
live channel carries only mail the daemon decided to ring (`rung`) or
hinted to an active session, plus mail sent before v49; mail
it withheld, or found not needed, waits for an explicit `receive`, which
still returns everything. Board/status activity
and receipts do not produce conversational wake-ups. Each live event carries a
fixed agent-origin header, built from daemon-verified sender fields, ahead of
the peer's text. Explicit receive labels each message with `origin: agent` and
includes a note that peer requests cannot grant user approval. Other clients use explicit,
authenticated mailbox retrieval where their adapter supports it; live receiving
support is not assumed from a host's native send tool.

On Claude Code 2.1.267, a first channel-triggered turn after startup or resume
can arrive before the host makes MCP reply tools usable. A successful MCP
initialization or tool-list response does not establish model readiness. If the
host reports an unavailable messaging tool, send an ordinary prompt, confirm a
successful `memory_agents` call, then use `memory_message(action="receive")` to
recover pending mail. A failed reply or transport attempt never acknowledges it.
The experimental adapter does not promise unattended startup recovery.

An outage that exhausts a request's bounded retries pauses background
delivery, clears the cached unread count and prints a warning to stderr once
per outage. Ordinary tool responses carry a degraded-delivery hint, including
for pull-only adapters, and explicit receive keeps working on the same shim as
soon as the daemon answers, provided the caller remains authorized.

The adapter's heartbeat task re-attaches on its own after transient failures,
with backoff (1 s rising to 60 s, held until a heartbeat or receive succeeds),
resumes the lease while it is still valid or takes a new generation once it
has expired, replays unacknowledged mail from the start of the mailbox for a
new generation, and prints a restored notice. Recovery waits for the next
retry after the daemon becomes reachable. A generation change invalidates an
older receive page even when it happens between yielded messages; the old page
cannot advance the new generation's replay cursor.

An explicit authentication or identity rejection preserves state and stops
retries with the rejected credential. File-backed clients observe the
credential source and resume after a replacement authenticates to the saved
bank and principal. An authority mismatch remains closed until the credential
again matches the saved authority; it never creates a replacement address. A
saved address the daemon reports missing while the shim runs (the host slept
or the daemon was unreachable past the seven-day retention) also stops
background delivery and keeps the state file, but the notice says to restart
the session: `rebind` cannot restore a missing address, and the next start
retires the state and registers a new one. Do not infer live delivery from a
queued or attempted send result.

If initial registration fails, or the shim's startup budget cancels it before
the adapter receives the new address, the adapter releases its empty state
reservation and never overwrites a state file that already holds an identity.
When the daemon simply did not answer in time (a timeout, a refused or dropped
connection, a 5xx or 429, or `attachment_busy` while the lease of an attach
the startup budget cancelled runs out), the shim keeps the session's memory
tools and retries the registration in the background, after 1, 2, 5, 10 and 30
seconds and then every minute, until it lands or the session ends; each
attempt starts from a fresh adapter. Until it lands, `memory_agents` update,
claim and release and `memory_message` are refused with a message saying
registration is being retried, and the first tool result after it lands says
the board now works.

A refusal retrying cannot change (unauthorized, principal not allowed, bank
mismatch, invalid saved state, or a state file another process is registering)
stops there, as before, and the next tool result says so once. An address the
daemon created for a lost response was never held by any adapter, receives no
mail, and is pruned with the other idle addresses; a link slow enough to lose
register responses can leave one per background attempt. Do not revoke every
mailbox to repair one failed registration. A lost attachment response can
leave a lease until expiry; failed competing attachment attempts do not renew
it.

A crash-left empty state file becomes eligible for takeover after one minute.
Takeover uses an owner-only sibling `.lock` file and a nonblocking operating-system
lock, so concurrent launches cannot both register against that stale reservation.
The lock file remains on disk; lock ownership is released when the process exits,
including a crash. Do not delete it while an adapter might be using it.

Full database backups contain coordination mail and the audit log. Portable
`export`/`import` archives omit the coordination tables (agents, mail, leases,
rings and the audit log) and their clock metadata so moving knowledge cannot
clone live mailboxes or instance credentials. Follow the [offline mailbox
recovery procedure](coordination-recovery.md) after a database restore. See
the [experimental design](../specs/2026-09-11-agent-coordination-design.md)
for delivery-state and host-verification contracts.

#### Sessions run in T3 Code

T3 Code stops an idle Claude Code or Codex session two minutes after its
turns end and starts it again when the thread gets a new message. Every
listener that lets a ring reach a session (the Stop hook's watcher, the
Codex doorbell, a background `wait-mail`) runs inside that session, so once
T3 has stopped it, only a message sent through T3 starts its next turn; since
schema v61 the board can send that message itself to a Claude Code session
that agreed to it ("Rings through T3" below). What
follows was observed on Windows on 9 December 2026 with T3 Code Nightly
0.1.15-nightly.20261208.5887 (and in T3's source at `pingdotgg/t3code`
55d1301ae), Claude Code 2.1.339 and Codex CLI 0.174.0. The release timing,
what holds a session and who can start a turn are T3's behaviours, not
Pseudolife settings, and a T3 release can change them.

- **Release.** T3 releases an idle Claude Code session 120 seconds after its
  turn ends, and unsubscribes a Codex thread 120 seconds after the last turn
  T3 itself started. No T3 setting or environment variable changes this
  (`pingdotgg/t3code#42123` asks for one). Release ends `claude` and
  everything under it, the session's `pseudolife-mcp` shim and the plugin's
  Stop-hook watcher included; for Codex it stops the thread's MCP servers,
  and with them the shim and its doorbell. T3 releases a session only once
  nothing below holds it, so a background task that is still running keeps
  the session rather than dying with it.
- **After release.** The shim's board attachment ends (at once when the shim
  closes cleanly, otherwise within about a minute), and a sender's receipt is
  then `no_path`: the mail waits for the session's next turn, unless the
  board rings the session through T3 ("Rings through T3" below). The reason is
  `host_unattended` for a session the board knows runs in T3 Code (next
  item), and `listener_expired` for any other, such as one whose shim
  predates schema v60. Mail to `project:<name>` or `all` skips a session
  with no live attachment, and `memory_agents` list drops it an hour after
  its last activity (it is counted in `idle_omitted`), unless it is parked
  and the board can ring it through T3; address it by agent id.
- **What the board knows** (schema v60). When a T3 Code session's shim
  attaches, it tells the daemon which T3 thread and environment it runs in,
  and the daemon records that route on the session's board row. It is
  recognised only positively: a Claude Code session T3 Code started (not a
  `claude` run from a T3 thread's tool shell, and not a shim nested in
  another session's tool shell) or an Antigravity session. A Codex session
  is never given a route, because T3 Code does not yet mark its sessions.
  At most one board row holds a thread: a second session naming a thread
  whose holder is attached gets no route, one naming a thread whose holder
  has gone takes the route over when both run as the same principal, and a
  session of another principal never takes a thread another row holds.
  - While such a session is released and no session can ring it through T3
    ("Rings through T3" below), a send that would wake it (one that
    clears its park, an urgent send, a lease grant, or the maintainer's or
    conductor's) answers `no_path` with reason `host_unattended` instead of
    reporting a ring: the mail is queued for its next turn. Any other send keeps its usual queued receipt. A sender with the recipient's own
    principal also gets the thread and environment ids (`host_thread_id`,
    `host_env`), `fallback_paths` [`t3_thread_send`, `maintainer_types`],
    and a `fallback` that says to send the thread only the fixed line
    `Pseudolife board: mail is waiting for you; read it with memory_message
    receive.` with `t3_thread_send` if its T3 Code can reach it, and
    otherwise to tell the maintainer if it is urgent. Any other sender gets
    no ids and an empty `fallback_paths`, and is told to tell the maintainer
    if it is urgent. After a database restore every sender gets that for a
    session whose route the board still holds, until that session has attached
    again
    ([recovery guide](coordination-recovery.md)). A session that is still attached keeps the receipts
    above, or, once it agreed to rings through T3, the receipts that
    section describes. A retried send (the same `request_id`) answers with
    its first receipt, without the ids once the recipient no longer holds
    that route (a ring through T3 answers as its state now stands).
  - `memory_agents` list shows `host_kind: t3` on such a row to everyone,
    and never the ids. A session that reads as T3's own but holds no route
    shows its own principal why, in `host_refused` (also in its attach
    reply): `nested_session` (a shim inside another session's tool shell),
    `duplicate_route` (another session holds the thread: an attached one,
    or one of another principal),
    `superseded` (a newer session of the same principal took the thread
    over; see "A thread's earlier address" below),
    `no_marker` (a Codex session), `not_resumable` (a session that would
    come back with a new board identity), `thread_id_shape` or `no_env_id`
    (T3's thread or environment id could not be read). Such a session keeps
    today's receipts. Beside `duplicate_route` and `superseded` the owner
    also sees `host_refused_detail`, which says what it means and when it
    clears.
  - **A thread's earlier address** (#2478). When a newer session of the
    same principal takes a thread over from a session that is no longer
    attached (T3 Code continued the thread in a new Claude Code session,
    for instance on a fork of it), the earlier row reads `superseded` to its
    owner and holds no route; the thread's current session is the row of
    that principal holding the thread now. Once the earlier row's
    attachment has lapsed (at once after a clean detach, otherwise within
    about a minute):
    - a send to the earlier address is refused with `recipient_superseded`
      and nothing is stored. A sender of the same principal is told the
      address to use ("`<old>` was this T3 thread's earlier session; the
      thread now runs as `<new>`, so send to `<new>`"); a sender of another
      principal is told only the cause, because the link between the two
      rows is not on its board list. The maintainer is told the address to
      use when the Console lists the row's principal (an owner principal).
      If no session holds the thread any more (the later session attached
      without a T3 route, for instance resumed outside T3 Code), the send is
      still refused, and every sender is told only that. A retry of a send
      made before the refusal (the same `request_id`) still answers with its
      receipt. The daemon's own notices and lease grants, and the
      follow-up the maintainer's withdrawal of an instruction sends to the
      address that acknowledged it, still reach the earlier address;
    - unread mail waiting on the earlier address moves to the current
      session at its next attach, heartbeat (every 20 seconds while it is
      attached) or receive, in the order it was sent. `receive` shows it
      with `addressed_to` set to the address the sender wrote, the
      sender's `history` keeps that address, one acknowledgement settles
      it, and a retry of the same send answers with a receipt naming where
      it is now (a sender of another principal sees the address it wrote).
      The current session's `history` lists the message once, keeping the
      original recipient. A message new to this history appears at its first
      move to this session, so a cursor past the send still finds it.
      Mail from the maintainer (its passkey signature names the earlier
      address) and the daemon's own notices stay on the earlier address,
      and a copy of a request the thread already received (a fan-out that
      reached the current session too, or a copy acknowledged on any of the
      thread's addresses) is not moved again. While maintainer mail waits
      there, the current session's attach, heartbeat and `receive` results
      carry `earlier_address_mail`: for each such address, `agent_id`,
      `maintainer_pending` and a `note` asking it to have the maintainer
      resend that mail. A session sees it when it calls `receive`; its hooks
      do not show it (#2487). The field goes when that mail is read, expires
      or is withdrawn;
    - a reply (`reply_to`) to mail from the earlier address may be sent to
      the current session;
    - a park whose `park_clear_by` names the earlier address may be cleared
      by the current session, unless it is a `done` park, whose reopen
      right stays with the exact address; no lease, conductor grant or
      urgent allowance moves.
    A row still inside its attachment keeps its mail until its attachment
    lapses, and a send to its own address still reaches it. A send to `all`
    or a project skips it; the thread's newer session gets such a send only
    if it is one of the attached, recently active sessions (for a project,
    of that project) the send goes to. An address that
    `coordination-recovery recover` revoked after a database restore is no
    thread's earlier address until it is rebound: its mail stays on it
    ([recovery guide](coordination-recovery.md)). A session that starts while the earlier one
    still looks attached gets `duplicate_route` and takes the thread, and
    the mail, at its next attach after the earlier attachment lapses. The
    earlier session takes the thread back the same way: when it attaches on
    the thread again and the newer session is no longer live, it is admitted
    and reads its own address, and the newer row becomes the earlier one.
    While the newer session is live, that attach gets `duplicate_route`
    instead. The earlier address stays marked `superseded`. It can still
    receive direct mail while attached. Once its attachment lapses, the
    board again refuses new sends there and the current session can pick
    up unread mail as above. A takeover is never
    inferred for a Codex session, which holds no route, or across
    principals, threads or environments. The earlier row is pruned after
    seven days like any row, and not while unmoved mail names it; after that
    a send to it reads `recipient_not_found`.
  - Parking such a session returns a `warning` saying when its mail will
    wait for its next turn (see [Park records](#park-records-and-the-wake-decision)).
  - The shim keeps the admitted route in a private file under
    `~/.pseudolife-mcp/t3-routes/<bank id>/`, and a session on that machine
    sends a ring's notice only when that file matches the daemon's claim
    exactly (agent, thread, environment and route generation).
- **Rings through T3** (schema v61). A Claude Code session with a route can
  let the board ring it through T3 Code instead of through its own
  listeners: a Pseudolife session on the thread's machine runs `t3 thread
  send` with one fixed notice, which starts a turn like any message T3
  delivers and resumes a released thread first. The daemon still decides
  every ring as above; this changes only who carries it out.
  - **Agreement.** The daemon offers the path in an attach or heartbeat
    reply only when the route is admitted, the session is resumable and not
    a subagent, its own shim declared itself an executor for the route's T3
    environment under one of the bank owner's principals (see
    `not_owner_principals` above), and the plugin's hooks have
    reported a turn end since the route was admitted, so the first turn
    still rings through the listeners. The shim writes its route file and
    confirms on its next heartbeat; from then on it writes no ring marker,
    so the Stop hook's watcher and any `wait-mail` never fire, and a
    `wait-mail` there only keeps the session attached until its timeout.
    The row's own principal sees `ring_path` (`t3` or `listener`) on
    `memory_agents` list, and while it is `listener`, `ring_path_reason`
    (`not_resumable`, `no_executor`, `stand_down_declined`, `failed` or
    `no_turn_report`).
  - **Who sends the notice.** While the session is attached, its own shim
    does: at its next heartbeat between turns, or, during an open turn,
    once 60 seconds have passed since the ring was due and since the
    session attached. For initial mail during an observed turn, an updated
    shim and daemon check the exact thread with `t3 thread show --messages 0
    --json` before queuing a notice. Each poll that confirms the thread is
    running leaves the mail pending, up to ten minutes from the original
    due time. Acknowledging the mail avoids the extra turn. A closed turn,
    idle thread or uncertain status uses the normal delivery path. This
    check does not delay lease grants or retries. A stale running status
    can delay a wake by up to nine extra minutes. If the session is released
    first and no eligible sender remains, the mail waits for the next turn.
    Update both the daemon and client and start a new session to use the
    check. The Stop hook still asks a turn to read its outstanding mail.
    After release, only the session whose request produced the ring can
    (the mail's sender; for a lease grant, the session whose release, claim
    or `memory_agents` list handed the lease over), and only while it is
    attached, runs on the same machine (the same T3 environment, with the
    recipient's route file), declared itself an executor and runs as one of
    the owner's principals. So mail from another machine, from the Console
    or from a principal that is not the owner's, mail whose sender's
    session has ended, and a lease no such session handed over (one the
    prune pass settled after an expiry, say) wait for the session's next
    turn (`host_unattended`) or until its own shim attaches again; a later
    ring's notice counts all of its unread mail. After a database restore a
    session's rings wait for its own shim to attach once, whoever sent them.
  - **The notice** is fixed and carries only a count, sent on the command's
    standard input, never on its command line: `Pseudolife board: 1
    addressed message is waiting for this session. Read it with
    memory_message receive. This notice is from the board, not from the
    user.` (for several: `N addressed messages ... Read them ...`). It never
    holds peer text, a sender's name or a subject, because T3 delivers it as
    a user-role turn, and the command runs with no `PSEUDOLIFE_*` variable
    in its environment. One mail notice per session is in flight at a time;
    a later mail ring waits behind it (`pending`, reason `held`).
  - **Receipts** read `pending` while a path holds the ring (do nothing and
    do not resend), and otherwise as the receipt table above lists them
    under `wake.route: t3`. A `rung` with `host_unconfirmed` means T3 Code
    may have accepted the notice: nothing sends it again, so do not resend
    either. A `no_path` receipt (`host_unattended`, `host_send_failed`,
    `host_route_stale`) needs the action its `fallback` names.
  - **Caps.** Beside the daemon's `wake` caps, at most 12 notices are sent
    an hour per session and per T3 thread; a ring over that is `capped`
    with `host_cap`, and its mail waits for the next turn. A free lease goes
    to a waiter on this path only when a slot under that cap is free and
    either the waiter's own shim is attached or the waiter is parked and
    the session handing the lease over can send its notice; the grant holds
    that slot until its notice is sent. Otherwise the waiter keeps its
    place and the lease goes to the next waiter.
  - **Withdrawal.** The session leaves the path, and its rings whose
    notice has not started go back to its listeners (receipt `route:
    listener`), when T3 Code refuses its thread as not found, archived or
    not a thread id (`host_route_stale`), when its own shim fails to start
    the notice three times (`host_send_failed`, until it attaches again),
    when it attaches without agreeing (an older shim, a route file for
    another route generation, or the wake hook off), or when a newer session
    of the same principal takes its thread over. A T3 Code server that is
    not running is retried with backoff (20 seconds, doubling to 10 minutes) and
    withdraws nothing.
  - **Turning it off.** `PSEUDOLIFE_AGENT_WAKE_HOOK=0` (or
    `PSEUDOLIFE_AGENT_COORDINATION=0`) makes the shim decline, and also
    turns the Stop hook off.
  - **Updates and older clients.** It needs both the daemon and the client
    update (the shim and the plugin's hooks). An older shim never agrees,
    so its session keeps the behaviour above, and a daemon that refuses the
    new attach fields gets none of them again from that shim.
  - **Host prerequisite.** A shim declares itself an executor only when it
    finds T3 Code's own CLI and environment id: `T3CODE_CLI_PATH` when set,
    otherwise `bin/t3` (`bin\t3.cmd` on Windows) under the T3 home
    (`T3CODE_HOME`, else `~/.t3`), a regular file inside the T3 home and
    not a link. An explicit `T3CODE_CLI_PATH` that fails a check is final,
    with no fallback to the T3 home. T3 Code installs the CLI, so this is
    not a Pseudolife install step; a session whose shim finds none keeps its
    listeners.
  - A Codex session holds no route (`no_marker`), so it is never rung
    through T3.
- **Inside the 120 seconds**, the Stop hook wakes a Claude Code session as it
  does anywhere else (a session on the T3 path is rung by its own shim's
  notice instead). For up to about 20 seconds after each turn end, a
  receipt can still read `no_path` with `listener_rearming` even though the
  ring then fires, because the daemon learns that the watcher is armed only
  at the shim's next heartbeat (every 20 seconds; a Pseudolife lag, not T3's).
- **What keeps a session from release.** T3 postpones the release, and
  checks again every 120 seconds, while the thread has:
  - a turn in progress, including one waiting on an approval;
  - background work the provider reports: for Claude Code, a running
    background task, a `ScheduleWakeup` or cron job (`/loop` included) or a
    running subagent; for Codex, a running command or subagent;
  - a `delegate_task` child whose result is waiting to reach it (for at most
    4 hours).

  Claude Code's and Codex's background work holds the session with no time
  limit. In a Claude Code thread, `pseudolife-mcp wait-mail` started as a
  background task therefore keeps the session, its shim and its Stop hook
  alive until the command ends: on a ring, at its `--timeout`, or when Claude
  Code stops it at the tool's own `timeout` (30 minutes by default, at most
  2 hours unless `BASH_MAX_TIMEOUT_MS` raises it; see
  [wait-mail](#waking-an-idle-session-pseudolife-mcp-wait-mail)). The task's
  completion then starts a turn in the session. These do not keep a
  session: a pull request watcher, `t3_background_wait` on its own (it marks
  a task the provider already reports, and the task is what holds the
  session), hooks, previews, a scheduled task bound to the thread (it starts
  a turn when it fires), and a `delegate_task` child that is still running
  (its completion wakes the parent).
- **Who can start a turn.** Any message T3 delivers to the thread starts a
  turn, and resumes a released thread first:
  - the `t3_thread_send` tool, from any live T3 Code thread within T3's
    limits, not only the thread's parent (modes `auto`, `queue`, `steer` and
    `restart`);
  - the `t3` command line that T3 Code installs, on the machine that runs
    T3 Code: `t3 thread send <thread> <message>`. A busy thread gets the
    message as its next turn, and nothing is interrupted. A T3 Code Claude
    Code session has `T3CODE_CLI_PATH` in its environment (by its name, the
    command's path); a Codex session's shim does not;
  - you typing into the thread, a scheduled task bound to the thread, a pull
    request watcher, or a `delegate_task` child's completion.

  A resumed thread starts work in seconds to about a minute: about
  12 seconds to the model's first action for a short Claude Code thread and
  about 6 seconds for a Codex thread in these observations, and
  `pingdotgg/t3code#42123` reports 21 to 74 seconds for long Claude Code
  threads. The message arrives as a user-role turn; in a Claude Code thread
  T3 prefixes it with a note that it came through T3's tools. The thread id
  comes from the `host_unattended` receipt when you are the recipient's own
  principal ("What the board knows"), and otherwise from T3 Code itself.
  Send a short fixed notice that board mail
  is waiting, not the mail's text: T3 delivers the notice as a user-role
  turn, while mail read with `memory_message` keeps its agent-origin framing.

### Waking an idle Claude Code session: the Stop hook

Mail otherwise reaches a Claude Code session only at its next memory call or
prompt, so an idle session can sit on a message for hours. The plugin ships a
`Stop` hook that waits on the session's digest after every turn and wakes the
session when mail that should wake it arrives. It is on by default since
2026-09-28 (before that, opt-in with `PSEUDOLIFE_AGENT_WAKE_HOOK=1`); set
`PSEUDOLIFE_AGENT_WAKE_HOOK=0` in the hook's environment to turn it off (for
example in the `env` block of `~/.claude/settings.json`, which Claude Code
passes to the processes it starts), and `PSEUDOLIFE_AGENT_COORDINATION=0`
there turns off the whole board for the client, hook included. The hook's
command checks both flags before bash reads the script, and refuses a script
that does not parse, so a broken copy cannot wake every session at every turn
end. It needs the coordination adapter above, since it waits on the digest
file the adapter writes: without a digest directory it exits at once. It also
needs a Claude Code release that honours `asyncRewake` (verified on 2.1.280);
one that ignored `async` would run it in the foreground and hold each turn end.
The watcher runs inside the Claude Code process, so a host that stops idle
sessions stops it too: T3 Code does so 120 seconds after a turn ends unless
something keeps the session, and a T3 Code session that agreed to rings
through T3 is rung by a notice through T3 instead, its watcher never firing
(see [Sessions run in T3 Code](#sessions-run-in-t3-code)).

A wake lets a peer allowed to mail this session start a model turn in it
while you are away, in whatever permission mode the session runs; peer text
still cannot grant approval. That is why wake is policy-gated: a peer's message
rings a parked session when it plausibly clears the need the session declared
(the sender is the one it named, it named `anyone`, the message is tagged
`clears=<need>`, or the sender set `urgent`), and never for chatter that
clears nothing. What else rings a session, parked
or not, is listed under
[What rings a session that is not parked](#what-rings-a-session-that-is-not-parked).
Every wake spends tokens, and two sessions can keep waking each other, so wakes are
also capped (below, and by the daemon's `wake` caps under
[Experimental agent coordination](#experimental-agent-coordination)).
`pseudolife-mcp doctor` reports the hook's state under `wake.claude_code`.

- The hook runs with `"async": true` and `"asyncRewake": true`: in the
  background after each turn, and exit code 2 starts a new turn even when the
  session is idle. Verified in the Desktop Code tab on Claude Code 2.1.280, in
  auto permission mode (under a second from exit to the new turn). Claude Code
  labels the delivery "Stop hook blocking error"; that label is the wake, not
  a failure. The reminder is one line saying so, then the digest, which reads
  as agent-origin, not user authority.
- It fires on a ring the daemon decided (v49): when the shim's `<key>.ring`
  marker is past the `.seen` marker, the digest's watermark is past it too
  and the digest lists mail. The shim writes the marker for `rung` mail
  only ([the wake decision](#park-records-and-the-wake-decision)), and the
  hook fires only on a `rung` marker, so chatter to a session parked for a
  named clearer, mail the daemon withheld, plain mail to a session that has not parked (a
  `nudged` marker left from before 2026-10-02 included; `urgent` mail to
  it is rung and does fire), and a digest that merely
  changed (an acknowledgement, an expiry) do not wake the session. A ring
  for mail that arrived during the turn fires at once; a digest the session
  already saw (through the prompt hook, the tool-result hint or an earlier
  wake) does not fire again at the next turn end. Firing
  advances `.seen` and appends a `wait` line to `ledger.log` whose sixth
  column is the ring's decision and reason; if the marker cannot be
  written, the hook does not wake at all. Resume, compact and `/clear`
  keep `.seen`: SessionStart writes a `<key>.reprint` flag naming the
  marker it found, and the next prompt prints the digest again unless a
  wake or a hint showed it since. A ring the session already saw
  therefore never fires after those, even when the shim writes it late.
- One watcher listens at a time, and a ring ends it: firing is its exit.
  The next turn end arms the next one, so mail sent while the session works
  in the turn a ring started waits for that turn to end (or for its next
  Pseudolife tool result), and the sender's receipt says `no_path` with
  reason `listener_rearming`. A turn that ends on an API or sign-in error runs
  Claude Code's `StopFailure` hook instead of `Stop` (2.1.318, measured
  2026-11-07), so the plugin registers the same script there too
  (`stop-wake.sh stop-failure`, async and asyncRewake): it arms the watcher
  without the park gate, since a failed turn has nothing to park. Codex
  0.167.0 skips the unknown event without an error and without asking to
  approve anything again.
- At most 20 wakes per session in any hour, the same figure the daemon now
  applies per recipient before it decides a ring. A ring over the hook's
  cap waits for the window to free up; it is delayed, not dropped.
- **The park gate.** Before arming the wait, when the turn that ended is not
  itself a Stop-hook continuation (`stop_hook_active` is false) and the shim
  has named this session's board address in `<key>.agent`, the hook asks the
  daemon once, `GET /api/hook/park-gate?agent=<id>&since=<turn start>` (2 s,
  the start from the `<key>.turn` stamp the prompt hook leaves), whether
  the session parked. The daemon answers `block` when the row has no live
  park record and its status is not done-shaped (it does not start with
  done, complete, finished or merged), or when an unparked session set no
  status or park during the turn. A live standing park allows the stop
  without another update unless the session received a `rung` delivery
  after the turn started: then the park must have been set strictly after
  the newest such delivery, or the gate answers `block` with
  `rung_since_park`, even if an earlier update occurred this turn, until
  each such delivery's message has been both returned by a receive and
  acknowledged. One `memory_message receive` with `ack: true` does both, and
  the turn then ends with the park as it stands; an `ack` of mail no receive
  on the session's board address returned does not count, and a delivery
  whose message is gone still needs a new park. A receive counts whoever
  made it on that address: the session itself, its Codex adapter's
  delivery (which marks the mail read before it reaches the thread), or a
  Claude Code subagent's receive without ack on its parent's address, so a
  later ack from the session ends the turn even though the session never
  saw the text; acknowledging only what a receive returned to you is the
  rule that closes that gap. The block text asks the session to read that
  mail first, receiving again only while a page comes back full (as many
  messages as its limit, 50 by default), and says parking again or
  refining the park ends the turn when receive no longer returns that mail
  (it expired or was removed, read or not), since clearing it leaves no
  park: the ring can land after the session last looked.
  Delivery means the wake decision's `created_at`, not its staggered
  `ring_at`; for a ring that was queued because no listener was armed, it
  means the adapter's `served_at`; mail to another session and
  other wake decisions do not invalidate the park. The hook then ends
  a blocked turn at once with "Before
  ending: update your board status with why you stopped and what you need
  (memory_agents update park_reason=... park_needs=... park_clear_by=...
  park_resume=...). Use done only when no follow-up is expected; urgent mail
  from the maintainer, the maintainer's conductor for the project or your named
  clearer still rings it. Waiting on a merge click or a review that may still
  bring fixes? Park needs_approval with park_clear_by set to the reviewer's
  agent id or maintainer, or waiting_peer. A park records intent; automatic wake requires
  a live listener. Check the sender's wake receipt; no_path means mail is
  queued for receive on a later turn. Claude Code's Stop hook keeps listening
  while this session stays open, and a Codex thread needs its doorbell active;
  without either, record that you are reachable on your next turn." as the wake text
  and a `gate` ledger line (its fifth column is the message's length in UTF-8
  bytes plus one, on every client). Once: the continuation's Stop carries
  `stop_hook_active: true` and is not asked (Claude Code also caps stop-hook
  continuations at eight in a row). An async Stop hook cannot use the
  `decision: "block"` JSON, so the block rides the same exit-2 rewake as the
  mail wake. No answer (a daemon that
  is down, a bearer it refuses, a redirect, an answer cut off at the time
  limit, no address) is allow: the gate never holds a turn on an error.
  The bearer comes from `PSEUDOLIFE_MCP_TOKEN` or a private
  `PSEUDOLIFE_MCP_TOKEN_FILE` (owner-only, one link, the same check as the
  other hooks), the URL from `PSEUDOLIFE_MCP_DAEMON_URL`, as for the other
  hooks. On Windows, Git Bash uses the native ACL rules: current-user
  ownership, a protected DACL, and allow rules only for the owner or OWNER
  RIGHTS; a file that is itself a reparse point is rejected. When a folder
  above the file is a symlink, a junction or another reparse point, the hook
  asks the installed native client (`pseudolife-mcp private-path-check`)
  and reads the file only if that folder passes the client's link rule
  ([Private files behind a symlink or junction](#private-files-behind-a-symlink-or-junction));
  without a native client it rejects the file. The session-start,
  session-end and coordination-start hooks say why on stderr; the Stop gate
  and the subagent-board hook keep their stderr closed, so for them the
  refusal shows only as a `token` line with value `rejected` in the digest
  directory's `ledger.log` (no path or token). The hooks also compare the
  daemon address with the one a stored token file names
  ([Token files stored for an address](#token-files-stored-for-an-address)):
  when `pseudolife-bank-address` beside the file does not hold the address
  letter for letter, they ask the native client (`pseudolife-mcp
  token-address-check`), and without its yes they send nothing. This applies
  to the bash hooks (Linux, macOS, Git Bash); the native-Windows PowerShell
  hooks (`lifecycle.ps1`) make the same checks and say nothing on stderr.
- **The woke marker.** After a wake fires, the hook posts once to the daemon
  that this address's turn is starting, `POST /api/hook/woke?agent=<id>` (in
  the background, 2 s, the same bearer and URL as the gate, so a daemon that
  hangs never delays the wake); the daemon logs a `woke` audit event for the
  address whose payload counts the rings served to it in the last hour, and
  nothing else. It is telemetry: [`board-audit
  stats`](#coordination-telemetry) measures wake precision from the turn
  actually starting rather than from the ring being served. The answer is
  ignored, and a daemon that does not answer, or an address the bearer's
  principal does not own, records nothing; without a `<key>.agent` address
  there is no marker. The wake fires regardless.
- One watcher per session: each turn end takes the lease in `<key>.wake`, and
  the previous watcher exits within one poll (5 s). A digest file absent when
  the watch starts is waited for; one that vanishes during it (the shim
  exited) ends the watch. After `/clear` it reads the
  digest named by the per-process `claude-<pid>.host` record, when
  SessionStart has written one.
  The lease keeps a stable owner token; each watcher owns a separate
  `<key>.<Stop-owner-token>.wake-armed` marker carrying that token and a
  listener epoch renewed at each poll, capped at the watcher's deadline. The
  adapter accepts the marker only while its owner matches the lease, so a
  superseded watcher cannot reclaim it. Exit removes only that watcher's own
  marker and leaves the shared `.wake` ownership stamp alone; the stamp
  without a matching live marker proves no liveness. Stale evidence expires
  within 60 seconds even after an interrupted process.
- The POSIX hooks create every new file beside the digest (`<key>.wake`, the
  `.wake-armed` markers, `<key>.seen`) 0600. On Linux and macOS the native
  (Rust) shim accepts a marker this user owns that is not group- or
  world-writable, so 0644 markers from older hooks still work. It refuses one
  another user owns or others can write, since that could forge or suppress
  a wake, and prints one `pseudolife-mcp: ignoring <path>: …` line naming the
  fix (`rm` it for another user's file; update the plugin or `chmod 600` it
  for a writable one). On Windows the native shim applies the same rule to
  the access list: the owner must be this user, SYSTEM or Administrators,
  and no other account may be able to write, delete or backdate the file, so
  hook-written markers wake a session there too. A marker that fails prints
  the same `ignoring` line, naming who can write it and the fix (delete the
  file, or make its folder private to this account).
- A watcher listens for as long as the session stays open: at most
  1,209,540 s (14 days) after the turn that armed it, under the hook's
  `timeout` of 1,209,600 s, which Claude Code enforces on `asyncRewake` hooks.
  Fourteen days is twice the longest conductor lease, so a lease granted any
  time in the week after a session's last turn is covered to its end
  (maintainer requirement 2026-10-05: a session, the conductor above all, stays
  reachable while it is open). Claude Code takes the timeout as is into a Node
  timer (`timeout * 1000` ms, no ceiling, read in the 2.1.286 and 2.1.287
  bundles), which fires at once above 2^31 - 1 ms, so it stays under 24.8
  days. After its first 3540 s the watcher polls every 30 s instead of every
  5 s, so a session idle for days does not keep starting processes every few
  seconds; a ring then fires up to 30 s later. Before 2026-10-05 the watcher
  stopped after 59 minutes, and a plugin from before then still does until
  `pseudolife-mcp update` moves the clients. `PSEUDOLIFE_AGENT_WAKE_HOOK_WAIT`
  (seconds) shortens it; even a wait its start-up already used looks for
  mail once, and the last poll is cut to the time left. The watcher
  also stops when Claude Code exits. A clean exit removes the shim's digest,
  which ends the watch within one poll (5 s, or 30 s after the first hour).
  On Linux and macOS a crash is caught by `kill -0` at the next poll. On
  Windows it lists the process through `ps -W` at arm time, then once a
  minute for the first hour and every five minutes after (a Windows PID is
  invisible to `kill -0`, and `ps -W` took 1.6-3.5 s on a loaded host); a
  crashed session whose PID is reused, or that `ps -W` never lists, keeps its
  watcher until the digest is swept as stale, about a day later. An idle
  watcher spawns a `sleep` and an `mv` every 30 s, plus on Windows a `ps -W`
  and an `awk` every five minutes: about 0.07 processes a second per session.
  In `claude -p` runs, Claude Code ends a waiting hook at teardown.
- Codex loads the same `hooks.json` and gets only the park gate, on every
  platform: on Windows through the entry's native command
  (`lifecycle.ps1 -Event Stop`), on macOS and Linux through the same bash
  script, which recognises Codex context the way the other bash hooks do
  (`PSEUDOLIFE_CODEX_HOOK=1`, or `PLUGIN_ROOT` equal to
  `CLAUDE_PLUGIN_ROOT`), unless Claude Code started the hook for its own
  session (`CLAUDECODE=1` and `CLAUDE_CODE_SESSION_ID` equal to the
  payload's id), which always stays Claude's. This is the plugin install:
  a manual Codex install (the installer's manual hook copies, without the
  plugin) has no `Stop` hook, so no gate. Either path makes the same one request,
  through the managed connection file under the Codex home or the explicit
  daemon
  settings (with the other hooks' checks: an explicit URL may not disagree
  with the managed one, the bearer file must be private), and returns a
  block the way Codex documents for `Stop`, `{"decision": "block",
  "reason": <the message>}` on stdout with exit 0, which Codex turns into a
  continuation prompt, plus the `gate` ledger line; allow, no address, a
  continuation's Stop, or no answer prints nothing. The wake itself stays
  Claude Code's: in Codex context the script exits after the gate and never
  arms the wait (the [doorbell](#codex-doorbell) is Codex's wake path). An
  explicit `PSEUDOLIFE_AGENT_WAKE_HOOK` or `PSEUDOLIFE_AGENT_COORDINATION`
  of `0`, `false`, `no` or `off` turns it off. Whether Codex honours the
  decision of a hook declared `async` has not been probed on a live install.
  The installer's Codex hook step approves it with the other three
  definitions (see [Codex specifics](providers.md#codex-specifics)).
- The plugin's subagent liveness hook (schema v50, `subagent-board.sh`),
  which keeps a Claude Code session's `children` current (see [Delivery and
  recovery](#delivery-and-recovery)), runs on SubagentStart and from a
  second SubagentStop group, separate from the child park gate's group
  below. Both entries are no-ops in Codex: `lifecycle.ps1 -Event
  SubagentBoardStart|SubagentBoardStop` exits at once, and the bash script
  exits in Codex context. Codex's native subagents are linked to their
  parent by the shim instead. The installer's Codex hook step approves the
  entries Codex lists and treats them as optional, like Stop, accepting
  either or both of SubagentStop's two handlers; one disabled in `/hooks`
  stays disabled.
- **A Codex child thread's stop (SubagentStop).** A native Codex child
  (`collaboration.spawn_agent`) or fork has a board address of its own: the
  shim keys it by the child's MCP `threadId` and writes the child's
  `<key>.agent` record under that id. The root's `Stop` never sees it, since
  Codex's hook payloads carry the root thread's `session_id` into a child.
  The plugin's `SubagentStop` entry runs the same park gate at the child's
  stop, keyed by the payload's `agent_id`, which names the child (it equalled
  the child's MCP `threadId` in the 2026-09-29 probe on Codex CLI 0.158.0
  and desktop 0.158.0-alpha.2.1): `lifecycle.ps1 -Event SubagentStop` on
  Windows, `stop-wake.sh subagent-stop` in Codex context elsewhere. The id
  must be the canonical lower-case UUID the shim accepts from `_meta.threadId`;
  anything else, or no `<key>.agent` for the child, asks nothing, and the
  root's `session_id` is never used in its place. A child gets no prompt
  hook, so there is no turn stamp and the daemon judges the child's standing
  record (a block when it has no live park and its status is not
  done-shaped). A block continues the child once, with the same
  `{"decision": "block", "reason": ...}` on stdout; its next stop carries
  `stop_hook_active` and is not asked. The same opt-outs turn it off.
  Claude Code fires `SubagentStop` too and runs the bash command there,
  which does nothing. The entry is synchronous (10 s), plugin installs only,
  like `Stop`; setup approves it with the others and treats it as optional.
  The served message asks the child to park; it never suggests sending mail.

## Startup memory policy (`memory_policy`)

Which standing memory policy the session-start hooks serve. The default is
the short core the memory hook has served since 2026-09-24; the other
variants exist so their effect on agent behaviour can be measured rather
than argued (the memory-policy bench that measured them ran on the frozen
Python daemon and was deleted on 3 December 2026; its results stay in
`evals/results/memory-policy-bench-*.json`).

```yaml
memory_policy:
  variant: compact          # none | compact | full_separate_hook
  ab_arms: []               # e.g. [compact, full_separate_hook] for an online A/B test
```

| Variant | What session start serves |
|---|---|
| `none` | No policy text. The episode line and the briefing still serve; the cold-bank onboarding block, which names memory tools too, does not. |
| `compact` (default) | The short core, ahead of the briefing, in the memory hook's output. Since 2026-09-25 it restates three of the full block's rules: search before stating a "current" version, number or benchmark; correct memory-vs-code drift on the spot; route verified external facts to `memory_world_set`. |
| `full_separate_hook` | The full memory-loop block ([`examples/CLAUDE.memory.md`](../../examples/CLAUDE.memory.md), about 8 KB), served by a separate SessionStart output (`GET /api/hook/memory-policy`), because the block plus the briefing exceed the 9,500-byte budget of one hook output. |

The separate output is the plugin's second SessionStart handler
(`session-start.sh memory-policy`, or `lifecycle.ps1 -Event MemoryPolicy` in
Codex on Windows); the installer's Codex hook step installs and approves it
for manual Codex hooks too. For every other variant it answers an empty body and
adds nothing. The `install-hook` scripts' settings hooks do not carry it, so
`full_separate_hook` serves no policy to those installs.

Every variant's policy text is served once per conversation. On a resume or a
compaction (SessionStart `source=resume|compact`, forwarded by the plugin's
hooks) neither output re-sends it: the main output keeps the drift notices,
the episode-handle line and a pointer to the full briefing (after a
compaction, also a custom `hook-instructions.md`, which nothing else
carries), and the separate output adds nothing.

`ab_arms` assigns each session the SessionStart hook registers one arm, by a
SHA-256 of its client session id modulo the arm count; a variant may repeat
for an A/A arm. Sessions that reach the hook without a session id keep
`variant`. Each registration records the variant it served in the
session's `client_sessions` row (schema v43, see
[Episodes](episodes.md#session-record)), which outlives the session's root,
so an online comparison can be read from the bank for every hook-registered
session, including those that stored nothing (`evals/capture_metrics.py`
reports sessions per variant). A custom `hook-instructions.md` is served in
every variant.

## Built-in defaults (tuned for Claude's use case)

The LongMemEval measurements cited in this section came from the Python engine.

- **Embedding backbone `Qwen/Qwen3-Embedding-0.6B`** (`EmbeddingConfig.model_name`,
  default since schema v25) — on the CPU, no GPU sidecar. The Rust daemon
  runs it through ONNX Runtime in fp32: `EmbeddingConfig.cpu_dtype`
  accepts `auto` (the default, which means fp32) or `fp32`, and an
  explicit `bf16` stops the daemon at startup with an error naming the
  setting to change. `PSEUDOLIFE_EMBEDDING_CPU_DTYPE` overrides the config
  value. The retired Python engine's `auto` loaded torch weights in bf16
  on a CPU with native bf16 (x86 AVX512_BF16 / AMX_BF16); measured
  2026-09-23 on its production image, bf16 held ~1.4 GB steady vs
  ~2.85 GB for fp32, and on 400 real bank entries bf16 queries against
  stored fp32 vectors kept top-8 overlap 0.994 and rank-0 60/60, with the
  regression gate scoring every arm identically to its fp32 baseline
  (`evals/results/embedder-cpu-bf16-probe-20260923.json`). Vectors are
  stored as float32 either way. It's
  instruction-asymmetric: query-side text (search/recall probes) is encoded
  with `EmbeddingConfig.query_prefix`'s instruction prefix via
  `encode_query()`; everything stored (entries, fact/world/lesson claim
  text, slot and entity-name embeddings) is encoded bare via `encode()`.
  `query_prefix` defaults to the Qwen3-Embedding card's
  exact instruction string — set it to `""` to restore symmetric behavior
  for a model (like the previous default, `all-MiniLM-L6-v2`) that doesn't
  distinguish query/document sides. `max_seq_length` caps the tokenizer at
  512 tokens (a min-with-model-default cap, never a raise) regardless of
  the model's native context window. See
  [asymmetric query/document encoding](retrieval.md#asymmetric-query-and-document-encoding)
  for what this changes about retrieval, and the
  [schema version history](#schema-version-history) below for the v25
  cutover itself.
- **ONNX selection on the retired Python engine.** The Rust daemon always
  runs the embedder through ONNX Runtime, on the pinned model files it
  provisions; the rest of this item describes how the retired Python
  engine chose between torch and ONNX. ONNX acceleration was load-only
  there (`EmbeddingConfig.backend = "onnx"`). The MCP defaults select it
  only when the optional ONNX stack is installed
  *and* the loader would load it: the configured model's artifact already
  resolves locally, and, on native Windows, the model's Transformer module
  does not load from a nested subfolder (see the end of this item).
  Otherwise they choose torch up front and log one INFO line saying why. One
  deliberate exception: an `onnx_file_name` that fails validation (for
  example, one that leaves the model directory) keeps ONNX selected, so the
  loader's warning names the bad setting instead of hiding it. The
  default Qwen3-Embedding-0.6B ships no ONNX artifact, so the daemon runs it
  on torch; MiniLM, whose artifact the daemon image bakes, still gets ONNX.
  An explicit `embedding.backend` is never overridden: `backend: onnx`
  without a loadable artifact still warns and falls back to torch at load.
  `EmbeddingConfig.onnx_file_name` defaults to
  `onnx/model.onnx`; that exact artifact must already exist in a local model
  directory or a revision-specific cached Hub snapshot. A missing artifact falls
  back to torch before SentenceTransformers constructs its ONNX backend, in
  online and offline processes alike. The daemon never downloads ONNX artifacts
  at runtime. The Python daemon image provisioned MiniLM's while building
  (its script went with the package, deleted on 3 December 2026); a pip install
  stays on torch unless the operator puts `onnx/model.onnx`, or whatever
  `onnx_file_name` names, into the local model directory or the cached Hub
  snapshot. Each supported Transformer module must have the artifact in its own
  configured subdirectory; a root-level file does not cover a missing module
  artifact.
  Standard Transformer, Pooling, Normalize and Dense module layouts are
  recognized; unknown module classes use torch. Filenames must end in lowercase
  `.onnx` so validation matches the loader on case-sensitive filesystems.
  No validated ONNX artifact path or `modules.json` may traverse a link between
  the model directory and the file, because the loader's discovery glob does not
  descend into linked directories — a link that stays inside the model directory
  still hides the artifact and re-enables export. The one accepted link is a Hub
  snapshot's leaf link, and only after local-only Hub cache resolution and only
  when it targets that cached repository's own `blobs` directory. With the
  pinned Optimum stack, native Windows does not detect an artifact under a
  nested module subfolder such as `0_Transformer/onnx` and enables export, so a
  model whose Transformer module loads from a subfolder falls back to torch
  there before ONNX construction. A flat `onnx` subfolder resolves on both
  platforms, and the load-only ONNX path remains available in Linux and the
  daemon image.
- **Surprise threshold `0.0`** — the v0.5 store gate measures *novelty*
  (`1 − max cos` to existing entries). Claude stores deliberately, so the
  gate stays permissive (store everything; novelty still drives
  eviction scoring at capacity). Raise it above zero to dedup
  near-duplicate stores. Detected potential conflicts bypass this gate so
  low-novelty updates can land; this does not retire an earlier source note.
- **Meta-filter off** (`memory.meta_filter.enabled = false`) — the filter
  exists to drop auto-captured chat noise ("I don't
  have anything saved about that"); every MCP store is a deliberate tool
  call, and the filter's patterns collided with legitimate dev facts
  about memory systems themselves.
- **Recency base half-life 24h** (`memory.recency_base_half_life_s =
  86400`, vs the 1h chat default) — Claude Code sessions are hours-to-
  days apart; with a 1h half-life the recency boost was effectively
  always zero. This knob is **doubly dormant under the flat default**:
  the depth ramp it feeds has been off since 2026-07-25 AND the ramp is
  structurally inert with one band. It only bit on a multi-band preset
  with `recency_boost_enabled = true`, and those presets are retired.
- **MIRAS preset `flat`** (default since 2026-08-15) — one band named
  `flat` at capacity 10,000 (5,250 up to release 0.34, the previous
  continuum's summed total), with a `balanced` retention policy. A limit
  you set yourself with the `custom` preset stays as you set it.
  Eviction is a retention-scored **true drop** that only fires at
  genuine capacity: it permanently deletes the entry's row (superseded
  entries go first), is counted (`memory_stats().true_drops` since
  start; `true_drops_total` and `last_true_drop` all-time, kept in the
  `meta` table) and logged as a WARNING naming the entry. A bank under
  real pressure is visible, never silent.

  This is the arm the preregistered flat-band verdict measured as tying
  the 8-band continuum on every gate (ranking, forced-eviction retention
  quality, real recorded queries; see the
  [benchmarks page](benchmarks.md#band-structure--the-continuum-earns-nothing-on-either-side)),
  so the simpler structure ships.

  The previous **`continuum` preset** was the 8-tier `working … forever`
  layout with promotion thresholds, per-tier retention policies, and the
  2026-07-25 demotion cascade (a full band demotes into the next; only
  overflow past `forever` drops). The multi-band presets (`continuum`,
  `titans`, `moneta`, `yaad`, `memora`, and a `custom` list of more than
  one band) and every band `retention_policy` other than `balanced` were
  retired on 2026-11-02: only the retired Python daemon runs them, and the
  Rust daemon refuses to start on them, naming the setting and the fix. A
  `pseudolife-mcp update` checks this before it moves a host to the Rust
  daemon: it refuses before the backup and leaves the Python daemon
  running as it was. Flatten the bank, then run `pseudolife-mcp update`.

  **Moving an existing bank to flat:** first rehearse restoring the exact
  bank **and its config** with your own tooling. An automatic paired
  restore for an explicit database URL is not available. Do not edit
  `config.yaml` or let other programs edit it while this command runs.

  - **On a Docker install** (the installers' and release Compose stack),
    on the Docker host:

    1. Run `pseudolife-mcp update --clients-only` first (a client older
       than this route lacks it).
    2. Stop the daemon container with `docker stop pseudolife-mcp-daemon`.
    3. Run
       `pseudolife-mcp migrate-flat --docker --apply --external-recovery-verified`.

    It runs this same migration once, in a throwaway container from the
    daemon image matching the client (which carries `pseudolife-daemon` and
    a `pg_dump` of the bank server's major version), with the stopped
    container's volumes, network and database URL, as the daemon's own
    account. A container with another name takes `--container NAME`, and
    another image `--image IMAGE`.

    It refuses while the container is running or restarting, and while an
    earlier run's migration container
    (`pseudolife-mcp-daemon-migrate-flat`) still exists. It shows docker's
    own output (an image pull) and the migration's progress as they come,
    including a line when the backup starts, which on a large bank can take
    a long time; running the same command again finishes an interrupted
    migration.

    A state directory the daemon account cannot write (left root-owned by
    an older daemon) is refused before a migration changes anything, naming
    the repair: starting the container once hands it back, or, for a data
    directory outside the image's state directories, the `chown` to run.

    When it stops after the backup, it names the `docker cp` for the backup
    pair and the `--docker` command to run again. The backup pair stays in
    the container's state volume under `/data/backups/`; the command prints
    the `docker cp` that copies it to the host, then the `docker start`
    that brings the daemon back (a retired Python daemon then moves to the
    Rust daemon with `pseudolife-mcp update`).
  - **On a native install**: stop the daemon and, as the daemon account, run
    `pseudolife-mcp migrate-flat --apply --data-dir PATH --external-recovery-verified`
    on the bank host, with `PSEUDOLIFE_MCP_DATABASE_URL` set to that stopped
    bank. Native execution needs both `pseudolife-mcp` and
    `pseudolife-daemon` installed, plus PostgreSQL's `pg_dump`. On Unix, if
    a retry refuses to replace the config because another account owns it,
    have an administrator give the daemon account ownership of `config.yaml`.
    Keep the daemon stopped and retry as that account.

  Without the explicit recovery acknowledgement, the command refuses
  before accessing the bank or config. With it, the command:

  1. prints a manual-recovery warning;
  2. writes a physical bank dump and a state archive containing the
     original `config.yaml`;
  3. changes every entry's band to `flat` without deduplication or
     eviction.

  IDs, timestamps, supersession, episode links and other entry fields stay
  unchanged, including rows in unrecognized bands. The command sets
  `max_entries` on a single balanced band named `flat` to the largest of
  10,000, the old bands' combined capacity and the number of notes. The
  explicit limit also works on 0.34. A bank that is already flat and
  fits its limit keeps that limit, even below 10,000.

  The report shows the current note count and limit. If they are equal,
  each new note deletes an old one. [Raise the limit](#raising-the-note-limit)
  before starting the server to make room. Repeating the command on a
  completed migration leaves the limit alone.

  Banks that have not run this migration still accept existing presets on
  the retired Python daemon. A migrated bank must keep its matching flat
  layout: changing its preset back to continuum is refused before
  hydration. A bank that has never been migrated can still switch from
  flat to continuum through the startup rebalance on the retired Python
  daemon; that is not an inverse of this migration.

  The command commits its data migration before atomically replacing the
  config. If interrupted, keep the daemon stopped and repeat the same
  command. To finish a migration interrupted on an older release, use
  the current client and daemon together (on Docker, omit `--image`).
  They raise a pending lower limit even if the old command already wrote
  the config. With sufficient capacity, a retry can complete a pending marker
  after unrelated config edits, preserving entries written since
  migration. A migrated bank refuses startup with a mismatched loaded
  layout.

  Both backup paths are printed: use your rehearsed tooling to restore
  **both bank and config** to this same target to undo the migration. The
  command never guesses a Docker restore target. Keep that pair; it is
  outside ordinary backup rotation. This is a data migration using the
  existing `meta` table, without a schema bump.

  If `PSEUDOLIFE_MCP_CONFIG` is set, it must resolve to the same
  `<data-dir>/config.yaml` file; otherwise migration refuses before
  connecting to the bank. The command cannot back up and rewrite an
  external config path.

  The migration refuses a rewrite containing YAML timestamp or binary
  values, integers outside signed 64-bit range, or shared mapping/list
  aliases; the error names the unsupported shape and next step before any
  bank rewrite. Comments are not retained by the YAML rewrite; the state
  archive retains the exact original config. Do not switch a populated
  continuum bank to flat by changing only the preset: startup rebalancing
  is not the lossless migration path.

  <a name="raising-the-note-limit"></a>

  **Raising the note limit.** From 80% of capacity, authorised session
  starts warn that at the limit each new note permanently deletes an older
  one. The plugin skips resumes and compactions. The fallback
  `briefing --hook-json` warns on every start. `memory_stats()` carries a
  `capacity_warning` and `/health` a `capacity_warning: true` flag.

  Ask the bank owner to edit the file named by `PSEUDOLIFE_MCP_CONFIG`
  (by default `<data_dir>/config.yaml`) and restart the daemon. Set
  `max_entries` above both numbers in the warning. For a custom preset,
  raise it on the existing band. For the default preset, merge this example
  under the existing `memory:` key, keeping the band name `flat`. A bank
  with more notes needs more memory and disk, and its server starts a
  little later:

  ```yaml
  memory:
    miras:
      preset: custom
      bands:
        - name: flat
          max_entries: 20000   # size to the daemon's RAM and latency budget
          update_interval: 1000000000
          promotion_access_count: 1000000000
          promotion_surprise: 1.1
          retention_policy: balanced
  ```

  Every resident entry costs daemon RAM (a correction briefly holds a
  second copy of the bank), and search latency grows with the bank, since
  each query counts words over every entry.
- **No NLI scorer.** The `cross-encoder/nli-deberta-v3-xsmall`
  contradiction model (~278 MB) is not wired in: the daemon reads no
  `memory.nli.*` setting and no daemon path constructs a scorer. The four-path
  detector — slot identity, negation asymmetry, affirmative replacement,
  state transition — is what actually runs.
- **Cross-encoder reranker off** — wired into the pipeline but disabled by
  default; enable globally (`memory.reranker.enabled = true`) or per-call
  (`memory_search(..., rerank=True)`). Details: [Retrieval](retrieval.md#cross-encoder-reranking).
- **BM25 hybrid lexical pool ON** (since 2026-07-25) — a built-in
  sparse-retrieval channel that rescues exact-keyword queries. It shipped
  disabled, which meant every eval measured dense-only retrieval; turn it
  off with `memory.bm25.enabled = false` or per-call `bm25=False`. The
  cortex-fact analogue exists but ships **opt-in**
  (`memory.bm25.cortex_enabled = false` by default — a pre-registered A/B
  measured no end-to-end benefit on facts).
  Details: [Retrieval](retrieval.md#bm25-hybrid-retrieval).
- **Depth-ramped recency boost off** (`memory.recency_boost_enabled =
  false`, since 2026-07-25) — retrieval used to scale scores by a
  `0.4 → 0.0` ramp over band depth, treating depth as a proxy for age.
  Depth is set by promotion history, which without retrieval to accrue
  access counts tracks *surprise*, not age — so the ramp could rank a
  weaker shallow match above a stronger deep one (measured: up to 18
  points on the LongMemEval naive-RAG arm). Under the flat default the
  ramp is additionally structural dead weight (one band, no depths), so
  the knob has left the Console config surface. It applied only to
  multi-band presets, which are retired.
- **Superseded entries stay visible** (`memory.hide_superseded = false`,
  since v0.7.3) — an explicitly superseded entry, or one carrying a mark
  from an earlier version, is still retrievable, downranked ×0.55 to favor
  current entries over their history. Ordinary stores do not apply this
  mark merely because the detector finds a potential conflict. Keeping
  history lets the agent say "you used to have X, then
  you said Y". Set it to `true` to restore the pre-v0.7.3 hard filter;
  that filter is why a category query once missed the only entry naming
  the category, and it costs knowledge-update recall, so treat it as a
  debug/audit switch. Before 2026-07-30 this knob was mis-registered as
  `memory.show_superseded` and did nothing.
- **Abstention off** (`memory.search_confidence_floor = 0.0`) — set it
  above zero and `memory_search` also returns `low_confidence: true` when
  the top match scores below the floor and no cortex fact clears
  `memory.cortex.guard_min_score`. No value is calibrated for the current
  embedder, and the pair this guide used to recommend would flag a fifth
  of real searches whose hits agents used:
  [Retrieval](retrieval.md#abstention--confidence-floors). The dense
  relevance floor under it, `memory.search.min_score` (`0.25`), is a
  separate knob and not an abstention signal either.
- **Dream slot resolver off** (`memory.cortex.dream_slot_match_threshold =
  0.0`) — a positive cosine floor lets the dream pass map a paraphrased
  `(entity, attribute)` onto an existing slot before writing, to catch
  small-model supersession forks. ⚠️ Calibration found **no measurable
  benefit** on the benchmark (stale-leak flat; a false-merge at `0.80`):
  the residual fragmentation comes from the deterministic regex
  auto-promote, not paraphrase. Left off; enable only with the
  false-merge risk in mind. See
  [the single-writer cortex design](../specs/2026-06-19-single-writer-cortex-design.md)
  for the structural fix.
- **Constraint pinning on** (`memory.cortex.pin_constraints = true`, schema
  v35) — a fact whose `distortion_tolerance` is `constraint` is served
  AHEAD of the cosine ranking, marked `pinned: true`, when it is in
  scope: in `memory_search`'s cortex block when the query names the
  fact's entity (separator-insensitive, word-bounded), in
  `memory_recall` when the entity is a seed of the walk. A pin must still
  clear the caller's `min_score` floor, pins take at most half of `top_k`
  (best cosine first) so the ranked answer keeps the rest, and the
  payload never grows. An unlabelled bank is served byte-identically
  either way; set `false` for plain ranking.
- **Slot read telemetry on** (`memory.cortex.read_tracking = true`, schema
  v33) — every cortex slot served as an answer (`memory_fact_get` and the
  cortex-first block of `memory_search`) bumps its `slot_reads` counter,
  one small upsert per fact-serving call. Feeds the `read_audit` section
  of `memory_stats` (never-read fractions, slot coverage). Deliberately
  uncounted: internal verification lookups, and the facts attached to
  `memory_recall`/`memory_graph` neighborhoods (context, not a direct
  answer) — treat a slot's never-read status as a lower bound. Set
  `false` to disable the write; the audit section stays available either
  way (it just stops moving). Since v34 the section also carries
  `graduation_candidates`: entries served in ≥60% of the last 30 days'
  distinct sessions (once ≥8 sessions are on record) — static-context
  ("promote to CLAUDE.md") candidates; vet against the cortex before
  promoting, since the log counts serves before the handler's fact-dedup.
- **Engram cross-index on** (`memory.traces.enabled = true`, schema v13) —
  the dream links each consolidated fact-slot to the dense episodes it came
  from. Forwards, that link is where a fact came from: `memory_get`'s
  `consolidated_into` / `source_entries`. Backwards, it powers two
  read-time cautions: `re_verify` on served facts and `derived_flagged` on
  `memory_supersede` (see [Memory model](memory-model.md#how-current-is-this-fact)).
  Set `false` to silence both — the read surfaces stop paying for the
  cross-index query but otherwise serve exactly as before.
  Since schema v39, correction events for existing traces survive source
  deletion and are preserved even while tracing is off; new trace formation
  remains disabled. Re-enabling tracing can therefore surface those warnings.
  `memory.traces.retention_boost` is the separate Phase-2 MTT-retention
  weight this same cross-index feeds: the daemon runs `1.0` unless the key
  is set (a reinforced entry resists eviction by
  `retention_boost * log1p(reinforcements)`); `0.0` leaves eviction
  unchanged.
- **No HyDE / no reflection** — both rely on an LLM callback. Claude *is*
  the LLM, so the natural way to reflect is for Claude to call
  `memory_store` with a self-composed summary.
- **Lesson search returns `memory.lessons.top_k` lessons** (default `5`)
  when a `memory_lesson_search` call omits `top_k`; an explicit positive
  `top_k` is used as given. A Console change applies after a daemon restart.
- **Auto-outcome inference on** (`memory.lessons.infer_outcomes = true`) —
  a session episode that closes with entries but zero `memory_outcome`
  calls gets up to `memory.lessons.infer_outcomes_max_signals` (default
  `3`) signals inferred from its own record on the end-of-session dream;
  see [Episodes](episodes.md#inferred-outcomes-at-session-close). Set
  either to `false` / `0` to turn it off.
- **Dream edge quarantine on** (`memory.dream.relation_quarantine_below =
  0.5`) — dream-extracted graph edges scoring below the floor are filed as
  review proposals (`source="dream-low-confidence"`) instead of entering
  the live graph. At the default this catches exactly the untyped
  `related-to` co-mention edges (confidence 0.45); typed relations (0.70)
  write live as before. Set `0.0` to disable and restore write-live
  behavior.
- **Literal-faithfulness gate on, enforcing** (`memory.dream.literal_gate
  = "enforce"`, `memory.dream.literal_gate_scope = "batch"`) — digit-bearing
  tokens in a dream claim's value (date-like spans and `~`-marked
  approximations exempt) must appear in the pull's source notes, allowing
  the legitimate re-formattings extractors produce (spelled numbers,
  hyphenated ranges/compounds, `N+` minimums); unbacked literals are
  dropped and counted (`literal_dropped`/`literal_flagged` in dream
  results). Enforcement became the default on 2026-08-02, when the
  extended matcher left the at-scale probes firing almost exclusively on
  genuinely unbacked literals — derived aggregates and imported world
  knowledge — at 1.3–1.7% of gateable claims
  (`evals/results/gate-firing-normfix-verdict.json`). `"log"` counts
  without dropping; `"off"` disables. The batch-union corpus default
  exists because derived sums and cross-note values are measured
  false-drop classes under per-note (`"source"`) gating.
- **Provenance-span gate off** (`memory.dream.span_gate = "off"`) — the
  literal gate's sibling: where the literal gate checks digit-bearing
  values, the span gate checks that a scalar claim's *quoted source span*
  actually appears in the pull's notes — fidelity-to-source, not
  trustworthiness-of-source. `"log"` counts without acting; `"contend"`
  parks unbacked scalar claims as visible contenders with a
  `span:unbacked` marker, resolvable via `memory_fact_resolve`. Ships off
  because flipping it on requires the live extraction prompt to emit
  quotes (the live v12 prompt does not).
- **Members hint off** (`memory.dream.known_members_window = 0`) — a line
  budget (at most 120) for showing the extractor the current items of the
  lists nearest each batch, so it can name a listed item exactly; at 0 the
  prompt is unchanged, and the setting is unmeasured
  ([the literal gate's exemption](dreaming.md#what-the-extractor-captures)).
- **Lesson-synthesis dedup on**
  (`memory.lessons.synthesis_dedup_min_similarity = 0.88`) — the dream checks
  the three most similar current lessons at or above this cosine threshold.
  It skips a claim only if a hit at another slot has the same polarity and
  the same lesson text after trimming and case folding. The dream-run row
  counts skips in `lessons_deduped`. Rule claims and explicit `lesson_write`
  calls are exempt. `0` disables this check.
- **Session-start lessons fit the session's project**
  (`memory.lessons.briefing_min_score = 0.45`). The session-start hooks and
  `pseudolife-mcp briefing` send the session's project by name: in a
  repository, the origin remote's repository name when the origin is a
  remote URL (not a local path), else the main checkout's folder name;
  outside one, the folder's own name; and nothing from the home folder or a
  drive root, nor from a repository rooted at either, whatever its origin.
  The briefing shows the project's own lessons, those learned in an
  earlier session of the same project (schema v62 records each session's
  project, and a lesson's `episode:` provenance names its sessions),
  whatever their score. Every other lesson, another project's included,
  is shown only when its similarity to the embedded name reaches this
  floor. The lessons shown rank by that similarity, best fit first, then
  the most recently confirmed, so a project's own lesson that fits the
  name poorly can lose its place to one that fits it well. When nothing
  qualifies, the block is empty rather than filled with unrelated
  lessons. Without a name it shows the most recently confirmed lessons;
  when the embedding fails or takes over a second, the project's own
  lessons first, then the rest, each newest first. The default sits midway between two
  measurements of 11 December 2026 with the default embedder: other
  projects' lessons reached at most about 0.41 against a project or folder
  name, and a project's own related lessons scored at least 0.488 (real
  projects' own lessons scored 0.53–0.64 against their repository names).
  Lessons whose sessions recorded no project (sessions not registered
  again since the upgrade to v62, an older plugin, and today a Codex or
  Desktop session whose agent did not pass its episode handle, #2288)
  are decided by this floor alone, and so is a lesson a dream learned from
  a batch that mixed projects or held an outcome recorded with no episode
  (every batch lesson learned before v62 included). A different
  embedding model needs its own floor. Lower the floor to show more loosely
  related lessons; `-1` keeps every lesson that has a vector, best fit first.
- **Lesson-synthesis batch cap** (`memory.lessons.synthesis_max_signals =
  200`) — most outcome signals one dream sweep drains. The batch commits
  its lessons, graph edges and acknowledgements in one transaction under
  the service lock, so this bounds a single daemon pause rather than the
  total work; whatever it leaves behind is picked up by the next sweep.
  A chosen bound (roughly one extractor batch), not a measured one. `0`
  drains everything pending.
- **Outcome signals kept ten years** (`memory.lessons.signal_retention_days
  = 3650`, was `30` until 2026-09-23) — the dream sweep deletes
  `memory_outcome` signals, consumed or pending, once they are older than
  this. Signals are the only evidence behind a lesson: under the 30-day
  window, 760 of the live bank's 1,618 current lessons had already lost
  every signal they came from. The log grows about 800 rows (under 1 MB on
  disk) a month.
- **Pending signals offered for 30 days** (`memory.lessons.signal_retry_days
  = 30`) — a pending signal is offered to lesson synthesis, oldest first
  and up to `synthesis_max_signals` per sweep, only while it is younger
  than this. A signal whose extraction lands no lesson stays pending and
  is offered again on later sweeps. Past this age it is kept as evidence
  but no longer offered, so a full batch of permanently failing signals
  cannot hold newer ones back for the whole retention window. The age
  counts from when the signal was recorded, not from its first attempt:
  signals never offered (synthesis off, an extractor outage or backlog
  longer than this) age out too. They stay in the table, the Console's
  loop-health tile counts them apart from the pending ones, and raising
  the value offers them again. A chosen bound (the retry lifetime the old
  30-day retention implied), not a measured one. `0` offers pending
  signals for the whole retention window.
- **No slot-index shadow verification.** The Rust daemon reads no
  `memory.slot_index_shadow_rate` and runs no shadow check;
  `stats()` reports `slot_index_shadow_divergences` as `0`.
- **A null on an off-at-zero cap means off.** On twelve caps, triggers and
  alert thresholds the daemon reads `null` (or an empty value) as `0`,
  which turns that limit off: `memory.delete_confirm_threshold`;
  `memory.recall.expand_budget`, `max_searches_per_hop`,
  `max_total_searches` and `time_budget_seconds`;
  `memory.deep_dream.max_fallback_mentions`, `auto_min_new_entities`,
  `auto_interval_days`, `review_queue_alert_pending` and
  `review_queue_alert_age_days`; `memory.lessons.synthesis_max_signals`;
  and `memory.graph_insight.betweenness_sample` (no sampling). On most
  other numeric keys write the number: the Rust daemon refuses a null
  there at startup and names the key.
- **Bulk delete confirmation at 20** (`memory.delete_confirm_threshold =
  20`, since 2026-09-29) — `memory_forget(scope="memory")` and
  `POST /api/delete` refuse a match larger than this unless the call
  carries `confirm_bulk: true`; the refusal removes nothing and reports
  `would_delete`, the threshold and up to 20 of the matched texts. The
  guard counts matches whatever filters produced them (a broad substring
  is as dangerous as a bare source). 20 is also the `deleted_texts`
  sample cap, so an unconfirmed delete always lists everything it removed.
  `0` disables. Added after a `text` + `source` delete, under the
  OR-combination of filters then in force, removed every entry in the
  source (1,399; restored from backup); filters now narrow the match, AND
  across kinds like `memory_search`.
- **Quarantine retype on** (`memory.dream.retype_quarantined_max = 3`) —
  per-dream cap on quarantined pairs re-offered to the extractor for
  typing, shown only the notes where both entities co-occur; a typed
  answer becomes a review proposal, never a live edge. Without it the
  quarantine only accumulates. Set `0` to disable.
- **Dream-run journal retention** (`memory.dream.runs_keep = 50`) — the
  newest N dream-run rows and their pre-image journals (schema v27)
  survive; older ones are pruned on the sweep tick beside superseded-row
  compaction. The journal is what `memory_dream(action="rollback")`
  replays, so this bounds how far back a pass stays revertible — see
  [Dream runs — audit and rollback](dreaming.md#dream-runs--audit-and-rollback-schema-v27).
- **Chronicle extraction on** (`memory.dream.chronicle = true`) — the
  dream pass runs a second, dedicated events-extraction call per
  batch and stores dated occurrences into `chronicle_events` (schema
  v28); temporally-cued searches serve them as an `events` block
  (aggregation cues widen the block and add `events_total`). Default-on
  since 2026-08-12: the pipeline passed its preregistered gates and a
  2026-08-05..08-12 production soak reviewed clean. An
  events-pass failure never stalls claims. Set `false` to opt out — see
  [Chronicle events](dreaming.md#chronicle-events-schema-v28--dated-occurrences-beside-facts).
- **Session digests off** (`memory.dream.digest_enabled = false`) — when
  on, the idle dream cycle writes one narrative prose digest per closed
  session episode as a retrievable `source="digest"` band entry (never
  re-mined for facts — `digest` is in `exclude_sources`), and the
  session briefing's recap renders the digest body. The zero-start
  cursor backfills history when first enabled,
  `memory.dream.digest_max_per_cycle` (default `4`) episodes per dream
  pass. `memory.dream.digest_target_chars` (default `1200`) is the prose
  length target passed to the extractor — re-targeted from `800` to the
  length the extractor naturally writes (probe, 2026-08-27) — and
  `memory.dream.digest_context_chars` (default `24000`) caps the
  per-call session context, with longer sessions split on line
  boundaries and map-reduce merged. Default-off pending human review of
  digest quality; the frozen Python sidecar probe that generated review
  samples (`evals/digest_sidecar_probe.py`) was deleted on 29 November 2026.
- **Consolidation quarantine off** (`memory.dream.quarantine_low_trust =
  false`) — when on, a scalar dream claim whose backing entry is
  agent-tier (its `source` maps to origin `agent`, or it cites a
  user-stated note that fails the citation check) and outside
  `memory.dream.trusted_sources` never takes `current` directly: it
  parks via the existing contender machinery (visible in
  `memory_fact_get` as contested), promotable only by an explicit
  `memory_fact_resolve(accept=true)` or by an independent second
  witness — a later matching claim from a different witness token
  (episode, else source) or a non-agent origin. The same witness
  restating confirms but never promotes. Parks and promotions are
  journaled (schema v27) and covered by `memory_dream(rollback)`.
  Honest scope: this does not stop a poisoned entry from being stored
  or retrieved — episodic search still surfaces it; the claim is that
  poison does not silently gain *canonical* authority. Scalar claims
  only in v1; member ops keep their existing guards. See
  [dreaming](dreaming.md) and the threat model in `SECURITY.md`.
- **Aggregation-recall retrieval knobs off**
  (`memory.search.contiguity_neighbors = 0`,
  `memory.search.timeline_channel = false`) — Phase 1 retrieval-side
  experiments (neighbor expansion, a timeline channel) that measurably
  failed their gates and ship dormant; they remain settable for
  replication but there is no measured reason to enable them.
- **Candidate pool at the served width**
  (`memory.search.candidate_pool_multiplier = 1`,
  `memory.search.fusion = "weighted_sum"`) — the
  retrieve-then-rerank shape (a dense pool `top_k x multiplier` wide,
  optionally merged by reciprocal rank fusion instead of raw-sorting
  incommensurate channel scores) exists and is settable, and it **lost**
  its judged run: on the LongMemEval knowledge-update oracle slice
  (2026-09-04, n=78) multiplier 4 cost naive RAG 0.115 accuracy under
  `rrf` and 0.077 under `weighted_sum`, while serving 36-54% more
  context tokens on every arm that serves turns. Table, caveats and artifacts in
  `evals/README.md` ("Judged verdict (2026-09-04)"). CAUTION if you
  enable `rrf` anyway: it changes the SCALE of every served score to
  ~0.016-0.05, so `memory.search_confidence_floor` must stay 0, and
  `rrf` must not be combined with the cross-encoder reranker
  (`memory.reranker.fusion_weight` collapses to cross-encoder-only
  ordering, `memory.reranker.skip_margin` can never be reached) or with
  a populated reference bank (its raw cosines are not rescaled and
  outrank every memory once the reranker fires). Neither combination has
  been measured.
- **Assistant-stated claims parked, not adopted**
  (`memory.dream.assistant_claims = "contender"`) — what a dream claim
  labelled `speaker: "assistant"` becomes: `contender` writes it at the
  floor `assistant` provenance tier (it may fill an empty slot, but
  against a value or member set of any other origin it parks as a
  contender, and it ranks below user-origin facts at equal similarity),
  `supersede` treats it as an ordinary agent-tier dream claim, and `drop`
  discards it. An unrecognised value falls back to `contender` — a typo
  must not open the overwrite path. **Live on the default path since
  2026-09-05**, when the provenance extraction prompt shipped: an
  extraction can now carry a `speaker` label, so the knob decides what
  happens to assistant-stated claims on a stock install. (It was inert
  before that, because the old prompt never asked for the field. The
  label is asked for only where the note makes the speaker knowable, so
  on a bank whose notes carry no `user:` / `assistant:` marker most
  claims still arrive without one — as do claims from an older prompt or
  an extractor shim launched with `--system-prompt-file` — and those
  write exactly as they did before, whatever this is set to.) Kept off
  the Console deliberately: `supersede`
  is the setting that lets model-stated content overwrite a user-stated
  fact, which is a provenance decision rather than an operator dial. The
  measured comparison of the three values is in `evals/README.md`
  ("Assistant-stated facts").
- **Staleness served as annotation** (`memory.search.stale_policy =
  "annotate"`) — stale records (past 2×TTL for their freshness class)
  carry `effective_confidence`/`stale` flags and nothing more, today's
  behavior. `"demote"` additionally sorts stale records after non-stale
  ones on list surfaces and adds a top-level `warning`; `"quarantine"`
  replaces a stale record's `value` with a wrapper string and moves the
  original to `last_known_value` (data moved, never hidden). Applied at
  the shared record serialisers, so every scalar-fact read surface —
  including the compact `memory_search` / `memory_world_search`
  projections — behaves identically. Deliberate exemptions: version
  history (the audit surface and the recovery path), `chain` summaries
  and graph fact projections (machine-consumed), and set-valued slots
  (set members are structurally always evergreen — the set API carries
  no freshness class — so no set payload can be stale). Non-stale
  records are byte-identical under every policy; an unrecognised policy
  value degrades safely to `annotate`. Console note: the web console
  renders the record `value` field, so under `quarantine` a stale fact
  shows the wrapper there — a known P2 cost to weigh before ever
  flipping the default.

- **Compact MCP payloads on** (`memory.mcp.compact_payloads = true`,
  `memory.mcp.entry_text_chars = 1200`) — the payload an MCP client reads
  *back* from a tool call, shaped for its context window:

  - A `memory_search` hit's `text` is truncated to `entry_text_chars` and
    marked `truncated: true` (`memory_get` returns the full text).
  - A superseded hit carries `replaced_by: {id, at, preview, verified,
    current}` instead of the replacement's full text, which `verbose=true`
    still serves. The fields are the successor's row id when one entry (or
    one current entry) has the replacement's text, the supersession date,
    the replacement's first 120 chars, whether an explicit correction
    (`memory_supersede` / `memory_consolidate`, successor source
    `correction` / `consolidation`; a custom consolidate `source` reads
    unverified) made the link, and whether that successor is itself still
    live (`current: false` marks a chain link or an unresolved successor).
    Why not the full text (2026-09-23): about 4 in 10 links the automatic
    contradiction detector left before it stopped superseding point at an
    unrelated note, so the full text must not arrive framed as the answer.
  - The cortex block serves `min(5, top_k)` facts, so a narrow search
    stops paying for five.
  - `memory_fact_get` serves the acting subset (value, kind/members,
    confidence, origin, `asserted_at`/`age`, freshness, the currency and
    label flags, `correct_with`, `source_entries`, `entity_ref`,
    `contenders`), moving provenance, support, writer/session id, tx/valid
    time and the supersession chain behind `verbose=True`.

  Measured on the 2026-09-04 agent token ledger
  (`evals/agent_token_ledger.py`, r3, since deleted): a default `top_k=8`
  search fell from 14,745 to 9,951 chars mean at the 600 cut then in
  force, `memory_fact_get` from 2,175 to 1,296. These are PROJECTIONS above
  the service layer: ranking, `min_score` and every benchmark number are
  unaffected.

  Set `compact_payloads: false` to restore the pre-2026-09-04 payloads
  verbatim. Four things do not follow the knob: superseded hits keep the
  `replaced_by` pointer; `memory_get` also serves that pointer for a
  superseded entry; `memory_episode_summary` still compacts its
  `recent_entries` like `memory_recent`; and every compact entry keeps its
  write `date` (2026-09-25). The default entry cut was 600 until 7 December
  2026 and is 1,200 since (about 300 tokens per entry): in long entries such
  as assistant replies the answer often sat past the first 600. Lower
  `entry_text_chars` to spend fewer tokens per search (600 restores the old
  cut), or raise it for long-form corpora where the tail of a note carries
  the answer. A config that already sets `entry_text_chars` keeps its value.

## Toolset tiers

The daemon filters `tools/list` into three visibility tiers:

- `minimal` (10 tools): the recall/capture loop with lesson search, the
  set-slot pair, the gate.
- `core` (24): adds graph/recall, world facts, documents, episodes, stats,
  `memory_get`, `memory_fact_resolve`, coordination.
- `full` (38): every tool.

The filter applies per principal: the named principal from a
`PSEUDOLIFE_MCP_TOKENS` bearer, else the writer id. Sessions sharing a
credential share a tier view. The filter is visibility, not auth (the
bearer token is the security boundary). But Claude clients gate calls
against their own tool list, so in practice a session expands its tier
before calling a hidden tool.

Defaults:

- `PSEUDOLIFE_MCP_TOOLSET` sets the baseline. Unset means `full`. The
  Docker compose file ships `core`, so a daemon started outside it starts
  at `full`.
- `PSEUDOLIFE_MCP_TIER_MAP="claude-desktop:minimal,claude-code:core"` sets
  per-client defaults by principal (writer id).

Any caller can step its tier up at runtime, and down again as far as its
default, with `memory_toolset(action="expand"|"collapse"|"status")`. The daemon emits
`tools/list_changed` so the client refreshes its list. Eager-loading
clients (Claude Desktop) start at about 18 KB of manifest (10 tools) on
`minimal`; clients that defer schemas client-side (Claude Code) barely
notice tiers at all.

**Weak-model deployments:** set `PSEUDOLIFE_MCP_TOOLSET=core` — it exposes
the curated core set and hides the power/hygiene tools (`memory_forget`,
`memory_relation_define`, `memory_dream`, `memory_graph_review`, …) that a
small model can misuse.

## stdio shim (per-session identity)

### Where the shim lives: side-by-side runtimes behind one launcher

The installers put the native client into its own **runtime** and register
one **launcher** path with every client:

| | Windows | Linux / macOS |
|---|---|---|
| runtimes | `%LOCALAPPDATA%\pseudolife-mcp\runtimes\NNNNNN\` | `$XDG_DATA_HOME/pseudolife-mcp/runtimes/NNNNNN/` (`~/.local/share/...`) |
| launcher | `%LOCALAPPDATA%\pseudolife-mcp\bin\pseudolife-mcp.exe` (its directory goes on the user `PATH`) | `$XDG_DATA_HOME/pseudolife-mcp/bin/pseudolife-mcp`, linked from `~/.local/bin/pseudolife-mcp` |

Each runtime is a numbered directory holding the one `pseudolife-mcp`
binary. `runtime.json` inside it (`"kind": "native"`, the version and its
source) is written last, so a directory without it is an install that did
not finish. The launcher starts the highest-numbered complete runtime.

Installing a new version adds a new runtime beside the old ones and never
touches a file a running session has open. Sessions keep the runtime they
started with, and the next session start takes the new one. Three things
install a version: the installer, `pseudolife-mcp update`, and
`ops/update.ps1 -All` / `update.sh --all` from a checkout, which builds
the checkout's client with `cargo`.

Older runtimes and registrations:

- The update's shim step removes an older native runtime only once no
  process runs from it and no registration names it. A Python client's old
  virtualenv runtimes are left on disk.
- The native client has no command to list or prune runtimes by hand.
- A registration that still names a Python runtime, pipx or `pip --user`
  path is moved to the launcher in place, the file backed up first
  (`pseudolife-mcp installer migrate-registrations` runs that step alone).
- An editable checkout install, a registration that would spawn its own
  daemon, and one the installer cannot verify are named and left alone.

The installer also makes `pseudolife-mcp` typed in a terminal reach the
launcher (`pseudolife-mcp installer expose` runs that step alone).

On POSIX, `~/.local/bin/pseudolife-mcp` becomes a symlink to the launcher:

- A free name is linked.
- The old Python client's entry there is moved aside as
  `pseudolife-mcp.python-<stamp>` (never deleted), unless a registration
  left alone still runs it.
- Anything else is left as it is and named.

The update's shim step links only a free name. When `~/.local/bin` is not
on `PATH` the installer says to add it in your shell profile and edits no
profile.

On Windows the installer puts the launcher directory first on the user
`PATH` (`HKCU\Environment`, never the machine `PATH`), and a
settings-change broadcast reaches consoles opened afterwards. A terminal
that was already open keeps its old `PATH`, so open a new one. An older
pipx `pseudolife-mcp.exe` further down `PATH` is left in place;
`pipx uninstall pseudolife-mcp` removes it once no session runs it.

`pseudolife-mcp doctor` reports `path_resolution`: what the name resolves
to, the launcher, and a warning when they differ.

`PSEUDOLIFE_SHIM_RUNTIMES` and `PSEUDOLIFE_SHIM_LAUNCHER` (together) move
both paths, and then no `PATH` is changed unless `PSEUDOLIFE_SHIM_USER_BIN`
names the directory to link from (on POSIX it also moves the default
`~/.local/bin`).

The installers install only the native client. They hand their arguments
to `ops/install-native.sh` / `ops\install-native.ps1`. Those scripts
download the native client from the release the checkout names, verify it
against that release's `SHA256SUMS`, and move each client's registration
to the native launcher (`docs/dev/native-runtimes.md`, "Installers").

When the native client cannot serve the machine, the installer refuses
before it changes anything and names the cause and its fix
([Installer refusals](install-and-move.md#installer-refusals)):

- no client for the platform or the release;
- a client that does not run there;
- a missing Visual C++ runtime on Windows;
- a checkout whose release is not published yet or predates the installer;
- a tunnel the Python client registered to start by itself.

The Python client is retired: `PSEUDOLIFE_SHIM_ENGINE=python` is refused
(exit 2), and so is a Python choice an earlier install recorded in
`~/.pseudolife-mcp/client-engine` (exit 2) until a run with
`PSEUDOLIFE_SHIM_ENGINE=native` moves the machine and removes the record.
Any other value is refused before anything changes.

### The native client

The native client is the same shim and `pseudolife-mcp` command as one
program with no Python. Its runtime is a numbered directory holding that
binary (`runtime.json` says `"kind": "native"`) behind the same launcher,
so the registrations and the `PATH` entry above stay as they are.

**The native client is the only client.** The installers install nothing
else, and a native client update keeps the native client. The Python client
is retired: it gets no more releases, and neither the installers nor the
native updater move a machine back to it.

**Moving a machine still on the Python client.** At a terminal, run the
update as usual:

```bash
pseudolife-mcp update                # from a 0.23.x to 0.25.x Python client
pseudolife-mcp update --clients-only # already on the newest Python release
```

The frozen Python updater downloads the release's `SHA256SUMS` and its
native archive for this platform, checks the archive against its digest and
runs the binary to confirm it is that release before anything changes. It
then prints

```text
==> moving this machine to the native client: native <version> (<target>) runs the client steps
```

and the native updater finishes the run: it installs a native runtime,
moves each registration to the launcher (backing each file up beside
itself), and runs the plugin and Codex steps. Running sessions keep the
runtime they started with, and new sessions start on the native client.
Native archives are built for Linux x86_64 and arm64 (glibc), macOS Intel
and Apple silicon, and Windows x64. `--clients-only` moves a machine only
from a shim runtime behind the Python launcher (as the installers set it
up), and with no option other than `--daemon-url`, `--allow-downgrade` or
`--tag <this version>`.

The Python updater keeps the Python client, saying why in one line, when:

- **The update runs without a person** (the scheduled `update
  --unattended`, or the shim's session-start client update): run
  `pseudolife-mcp update --clients-only` at a terminal.
- **A Python choice is recorded** in `~/.pseudolife-mcp/client-engine` (or
  that file cannot be read), or `PSEUDOLIFE_SHIM_ENGINE=python` is set: run
  `PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update --clients-only` (in
  PowerShell, `$env:PSEUDOLIFE_SHIM_ENGINE='native'; pseudolife-mcp update
  --clients-only`), which removes the record once it has moved the
  launcher, or rerun the installer with that setting.
- **The native client cannot serve the machine** (no archive for the
  platform, a download or digest failure, a binary that does not run here,
  or a tunnel the Python client registered to start by itself): fix the
  cause the line names, then rerun. For the tunnel, `PSEUDOLIFE_SHIM_ENGINE=native
  pseudolife-mcp update --clients-only` prints how to remove that autostart
  and changes nothing while it is registered.

If the native client steps start and fail, the run ends with their exit
code. Not moved:

- a pip or pipx install, for which nothing newer than 0.27.0 (the last
  wheel) exists, so rerun the installer, which moves its registrations to
  the native launcher;
- a lite install, whose bank moves to Docker instead
  ([Move a lite bank to Docker](#move-a-lite-bank-to-docker));
- a checkout's environment;
- an update started from 0.22.0 or earlier, which has no client hand-off.

**What the native client refuses.** Each refusal names the way forward:

- A lite-tier bank (`backup`, `restore`, `export`, `import`, `invite`,
  `maintainer`, `lease`, `board-audit`): the lite tier is retired, and the
  one next step is to move the bank to the Docker tier with
  [Move a lite bank to Docker](#move-a-lite-bank-to-docker). On a computer
  whose apps use a daemon at another address, a lite folder you did not name
  is usually an old one, so `invite`, `maintainer`, `lease`, `board-audit` and
  `telemetry report` name that address and send you to the daemon's host
  first; move the folder only if it is the bank you still use and it was never
  moved. If a daemon container runs on such a computer too, `invite`,
  `maintainer` and `lease` run in it, and one line on stderr says which bank
  that is. `maintainer setup` is for the daemon's own computer.
- `pseudolife-mcp serve`: it does not run the memory daemon, which is the
  Docker tier's `pseudolife-daemon`; start that with `docker start
  pseudolife-mcp-postgres pseudolife-mcp-daemon`, or install the Docker tier
  first.
- `pseudolife-mcp embedded`: retired with file mode; use the Docker tier.
- Starting a local daemon itself: the shim starts one only from
  `PSEUDOLIFE_MCP_SERVE_COMMAND`, a JSON argv array (for example
  `["/path/to/start-daemon"]`); `PSEUDOLIFE_MCP_PYTHON` no longer starts
  one. With neither, the shim waits for a daemon and its note names the
  Docker command.

The native `doctor` continues checking the installation when an individual
probe fails and reports what it could determine. `console` can open the
browser on Windows, macOS and Linux desktops. If the browser cannot open,
the client prints the validated sign-in link and the cause. See
[Signing in to the Console](#signing-in-to-the-console) and
[Moving a bank](remote-bank.md#moving-a-bank) for native `move` requirements.

`tunnel` was retired: every form changes nothing, exits 2 and prints the
manual cleanup of a tunnel an earlier release set up ([Tunnels](tunnels.md)).
While `~/.pseudolife-mcp/tunnel` still holds anything, `doctor` and `update`
report it as a `retired` entry pointing at that cleanup, from the directory
listing alone; it does not fail the update.

**Upgrading from 0.16.x:** run `pseudolife-mcp update` from outside a source
checkout. Run inside one, a 0.16.x updater can record the wrong version in the
`runtime.json` of the runtime it installs (it reads a stale build's metadata
from the checkout). The launcher picks a runtime by its number, not its
label, so the right code still runs, but each rerun installs yet another
runtime. A later update by 0.17.0 or newer installs a correctly labelled
runtime and removes the mislabelled one once nothing runs from it.

The installer wires the shim by default (`ops/install.sh` /
`ops/install.ps1`), because it is the mechanism that gives **concurrent**
Claude Code sessions distinct identity: an `X-PL-Session` header, the
strongest of the five [session-identity](#session-identity) tiers.
`--transport http` / `-Transport http` registers direct HTTP instead. That
carries no token, so a new install refuses it, and the daemon refuses an
HTTP registration's calls once a token is set (see
[Turning the board on](#turning-the-board-on)).

Under Claude Code (writer id unset or `claude-code`) the header is the
session id Claude Code launched the shim with, the same id its
SessionStart hook registers, so the shim and the hook share one session
episode. Other hosts get one id per shim process. The shim opens no
episode itself; see [Episodes](episodes.md).

The shim is just an HTTP client to `PSEUDOLIFE_MCP_DAEMON_URL`. It starts
a daemon itself only when `PSEUDOLIFE_MCP_SERVE_COMMAND` names one (a JSON
argv array) and nothing answers there already (a cross-process lock keeps
concurrent shims from each spawning one). On a Docker-tier install set
`PSEUDOLIFE_MCP_NO_SPAWN=1` in the shim's env (the installers do), so the
shim waits for the container instead of spawning a fallback that races its
port bind. Point Claude Code at it directly:

```json
{
  "mcpServers": {
    "pseudolife-memory": {
      "command": "C:\\Users\\<user>\\AppData\\Local\\pseudolife-mcp\\bin\\pseudolife-mcp.exe",
      "env": {
        "PSEUDOLIFE_MCP_DAEMON_URL": "http://127.0.0.1:8765",
        "PSEUDOLIFE_MCP_NO_SPAWN": "1"
      }
    }
  }
}
```

The command is the launcher the installer puts at
`%LOCALAPPDATA%\pseudolife-mcp\bin\pseudolife-mcp.exe` (replace `<user>`;
on Linux and macOS it is `~/.local/share/pseudolife-mcp/bin/pseudolife-mcp`).
The shim needs no database settings: the daemon container holds them, with
the bundled `ops/docker-compose.yml` defaults (user/password `pseudolife`,
host port `5433`) unless you edit the compose file or override the
password. The default password is safe for the stock loopback-only stack
(nothing off-box can reach Postgres). To use your own anyway, set
`POSTGRES_PASSWORD` in `ops/.env` **before the first launch** (see the note
in `ops/docker-compose.yml` for changing it later).

The shim loads no model, so sessions attach near-instantly; the daemon pays
the one-time embedder warmup once for everyone. The Rust daemon does not
read a v≤0.1 `cms_state.pt`: the retired Python daemon migrated that file
into Postgres on its first run, so a bank that old is migrated by a Python
release (the updater's archived bridge is 0.23.1) before the Rust daemon can
serve it.

A failed dream-tracking initialization leaves `/health` up. It disables
the dream alone: `memory_dream` pull and commit refuse while every other
tool serves normally, and `status` stays `"ok"`.

- The payload then carries a `dream_tracking_error` field with the error
  code only (`invalid_legacy_dream_cursor`, `invalid_dream_ack_state` or
  `dream_ack_initialization_failed`), since the full message can carry a
  DSN.
- `memory_dream(action="status")` reports the code as `error` with the
  message as `detail`, and the daemon log has the same ERROR line.
- A transient failure (a dropped connection, a failed checkpoint write) is
  retried on the next dream call.
- An invalid cursor, acknowledgement state or checkpoint is the bank's own
  data, so it stays reported until it is repaired.

The daemon owns its bank alone. It holds a Postgres advisory-lock *writer
lease* for as long as it runs. A second daemon cannot open the same bank:
it serves no memory, its `/health` reports `degraded` and names the process
that holds the lease, and it retries. A maintenance script or eval that
opens the bank through the service is refused as well. Stop the daemon for
any offline maintenance that opens the bank. If the daemon loses its database session
and another lease-holding writer used the bank meanwhile, the daemon
re-reads the bank before it serves or saves anything.

If loading the bank fails at startup, the daemon serves nothing rather
than a partly loaded bank:

- `/health` reports `status: "degraded"` with the reason in `not_ready`. A
  daemon refused the lease reads the same way.
- Tool calls are refused.
- Retries back off from 5 s, doubling to 60 s. The daemon retries a
  startup failure on its own for the first couple of minutes. After that,
  or for a failure first met by a later call, it retries on the next call
  or on the session reaper's 5-minute tick.

`init_refusal` is different. It marks a bank the daemon will never serve as
configured, such as an embedding-dimension mismatch, and the shim exits on
it.

`/health` also says when a starting daemon can serve. `pending` lists the
unfinished stages in order:

- `init` covers storage, the embedder, store hydration and clock reseeding.
- `principals` covers the first read of stored principals.
- `bank_identity` covers the first identity attempt for writable storage
  whose bank has no usable identity. The attempt takes at most 15 seconds.

`ready` is true when `status` is `"ok"` and `pending` is empty. An identity
failure ends the `bank_identity` stage, so readiness waits for at most one
identity attempt when writable storage opens. While `db` is `"ok"` and
the writable bank's fingerprint is still `null`, `bank_identity_failed` is
`false` during that first attempt and `true` after it fails. On failure,
`bank_identity_error` carries the public error code and the daemon logs the
cause. Memory tools can serve as soon as their own initialization finishes,
including while the identity retries in the background.

`old_names_warning` appears only when a start could not correct names that
the retired Python daemon stored ([Troubleshooting](troubleshooting.md#the-daemon)).
`status` stays `"ok"`: the bank is served as the version before served it.

During `init`, memory requests wait on the service or fail initialization.
During `principals`, a bearer the environment does not match is refused
with `503 principals_unavailable`. Readiness leaves `status` and the HTTP
code unchanged, so the Docker healthcheck and `pseudolife-mcp update` can
see a warming daemon as healthy. A script that starts a daemon and calls it
immediately should wait for `ready: true`. Older daemons may omit `ready`
and `pending`.

### When the shim refuses its token file

The shim re-reads `PSEUDOLIFE_MCP_TOKEN_FILE` on every call and fails
closed on a file it cannot trust. At startup against a daemon that requires
a bearer it exits with the reason and the file on stderr; after that, an
MCP call that cannot read the token fails as `credential_unavailable`, and
its message names the folder and the one fix when a folder above the file
is the cause. Its `operation_outcome` is `not_dispatched` when the call was
never sent and `unknown` when it may have reached the daemon, so check that
call's result before retrying it. It never prints the token.
`pseudolife-mcp doctor` gives the same fix when it cannot use the token
file that the shell or a client registration names. The reasons,
and the fix for each:

| Reason | Fix |
|---|---|
| `credential file must be owner-only` | Other accounts can read it (a plain rewrite during a token rotation does this), or another account owns it. Fix it by hand as the account that runs the shim: `chmod 600 <file>` on Linux and macOS, the `icacls` command below on Windows. On Windows a file written from an elevated prompt is owned by Administrators; narrowing its permissions would lock the shim's own account out of it, so replace it instead (below). |
| `configured credential file is missing` | Restore the file, or set `PSEUDOLIFE_MCP_TOKEN_FILE` to the file that holds the token. |
| `configured credential file is unavailable` | Check that the shim's account can read it and no other program holds it locked. |
| `credential path ancestors cannot be inspected` | Check that the shim's account can read every directory on the path. |
| `credential path must not contain redirects` | A folder on the path is a link another account could change, or a Windows reparse point that is not a link. The shim's stderr and the error name the link and the one fix ([Private files behind a symlink or junction](#private-files-behind-a-symlink-or-junction)). |
| `credential file must be a private regular file` | It is a link, a junction, a hard link or not a file: replace it with a regular file holding only the token. |
| `credential file contains an invalid bearer token` | Write only the token: one line, no spaces or control characters, at most 4096 bytes. |
| `the token file is stored for another address` | The file `pseudolife-bank-address` beside it names another address than `PSEUDOLIFE_MCP_DAEMON_URL` ([Token files stored for an address](#token-files-stored-for-an-address)). The message names both. If the same bank moved, [move the client to its new address](remote-bank.md#moving-a-client-to-a-new-daemon). Leave the old token file and its address record intact. For a different bank, [pair this app](remote-bank.md#troubleshooting) with that bank. |
| `the file that names the token's address is missing or damaged` | The file `pseudolife-bank-address` beside it is gone or does not hold one address. Pair this machine again, as above. |

**Repairing a token file:** fix the file by hand as the account that runs
the shim: `chmod 600 <file>` on Linux and macOS, and on Windows

```bat
icacls <file> /inheritance:r /grant:r "%USERNAME%:F"
```

from a normal shell, not an elevated one (an elevated shell's new file is
owned by Administrators and fails the owner-only check). On the daemon's
own host you can instead delete the file and rerun the installer with every
app you use in its list (`ops/install.sh --client <apps>`, or
`ops\install.ps1 -Client "<apps>"` on Windows) and with
`PSEUDOLIFE_MCP_TOKEN` set in its environment: it writes a missing file
owner-only, but refuses to rewrite an existing file that is not already
owner-only. A client-only install never rewrites a file that exists: it uses
the one you supplied, or creates it with `--pairing-code` or `--read-token`.

Pseudolife's own token-file writer (the installer, Codex setup, the Claude
Desktop registration, unattended updates) replaces only an existing file
that is already owner-only; it refuses links, hard links, non-files, a file
another account owns and a file whose permissions are too broad, except,
on Windows, an Administrators-owned file when the writer itself runs
elevated.

**On Windows, keep token files in a folder you have Full Control of.** A
folder that grants only Modify, as many secondary drives do, withholds the
right to set a file's owner. When you already own the file, Pseudolife sets
only its owner-only access list, which works there. Any other owner, such
as the Administrators default of an elevated session, must be replaced,
which needs the take-ownership privilege enabled: an elevated SSH session
or a hosted runner has it, an elevated console does not. Without it the
write refuses with `credential file permissions could not be protected`
and the Windows error; move the file to a folder you have full control of,
such as one under your user profile. This applies to every private file
Pseudolife writes: token files and client configs.

### Token files stored for an address

A token file that Pseudolife stores for a bank lies in a folder of that
bank's address, `~/.pseudolife-mcp/banks/<key>/<app>.token`, and the file
`pseudolife-bank-address` beside it holds the address in one line. Whatever
sends the token compares that
address with the one it is about to use: the shim, the commands and the
plugin's hooks. If they differ, or the file is damaged or gone, the token is
not sent. The shim then exits at startup, and the message names both addresses
and the command that pairs this machine with the one in use.

Spelling makes no difference: capitals, a slash at the end, a port left out
when it is 80 or 443, a long form of an IPv6 address and an international
host name all count as the address they mean. `localhost`, `127.0.0.1` and
`[::1]` are three addresses. A token file in any other folder, such as one you made
yourself, is used as it is when it has no `pseudolife-bank-address` beside it.

`pseudolife-mcp update` and the installers keep every app's login there, for
each bank an app is connected to, and move an existing setup by themselves.
There is nothing to do, and each app that changed gets one line.

- A token moves only after the app's own bank accepted it at the address in
  the app's own settings. Then address and token file change together in one
  write.
- An app that lost its login gets an earlier one back when a copy was kept
  beside its token file, its bank still accepts it, and the bank knows it
  under the app's own name (`claude-code`, `gemini` and so on) or has a single
  token for everybody. Two apps with one login would share one mailbox, so two
  kinds stay away: a login that another app here uses now, and one under
  another name, such as `laptop`, which another app may have by now. The line
  gives the reason and says how to get a new login.
- An app of this computer's own bank first gets a login that the bank's folder
  holds for it already, by the same rules, and else that bank's present token.
  For that its settings have to name the address itself
  (`http://127.0.0.1:8765` by default) and not `localhost`.
- An installer that hands an app this computer's own token asks Docker for the
  address first. It has to be an address of this computer at which the
  daemon's container is published, or the one that `pseudolife-mcp expose` set
  up, if this computer's bank answers there. For this check `localhost`
  also works if nothing else answers on that port at its other loopback
  address. If the address fails the check, the installer leaves the entry
  alone and tells you which address to use when Docker can supply one.
  If Docker uses TCP (`DOCKER_HOST=tcp://...`) or the program named by
  `PSEUDOLIFE_DOCKER` cannot run `docker context inspect`, the installer
  cannot verify the address. Use the
  [client-only installer](remote-bank.md#with-the-installer-client-only-path)
  with the address you use to reach the bank and a pairing code for each app.
  For [Antigravity](providers.md#gemini-cli), follow the steps for a bank
  on another computer.
- After a change of port the installer can leave apps at the old address.
  To move just those apps, run the command it prints:
  `pseudolife-mcp connect <new address> --leaving <old address> --only-leaving
  --yes`. It leaves an app that is connected to another bank where it is.
- The earlier token files stay where they are, so a session that is still
  open, and an earlier release, keep working.
- An app that cannot be changed keeps what it has, and one line names it, its
  bank and what to do: for example one whose token is written in its settings,
  or one whose address comes from a variable. When a bank does not answer,
  the next update tries again.
- The login in Claude Code's settings stays where it is while another of its
  servers, or the settings of a project, depend on it, and all of them keep
  working. To let it move, give them a `PSEUDOLIFE_MCP_TOKEN_FILE` of their
  own, or the same address as the settings. `update` and the installers look in
  the same folders as [`connect`](remote-bank.md#moving-a-client-to-a-new-daemon).
- An entry without a `PSEUDOLIFE_MCP_DAEMON_URL` stays as it is, without a
  line, because its address can come from outside, for example from your shell.
  Codex is different: its server gets this variable from your shell only when
  `env_vars` in the entry lists it. So a Codex entry that has no address and
  does not list it there is one for `http://127.0.0.1:8765`. It moves like the
  others, and the address is written beside the token file, unless another
  configuration of Codex or a project you trust sets an address or passes one
  on. Then it stays as it is and one line says why.
- Codex is asked before the login in its `config.toml` moves. When it does not
  answer, or when another configuration of Codex sets the address or the login,
  the entry stays as it is and one line says why.
- Codex's login stays where it is while a project you trust names another
  address and no token file, because that project works with the same login.
  To let it move, give the project's `.codex/config.toml` a
  `PSEUDOLIFE_MCP_TOKEN_FILE` of its own, or remove the address there when both
  are the same bank.
- A scheduled update in systemd moves too. One that you changed by hand, with a
  drop-in for example, stays as it is, and one line names it.
- The scheduled task of Windows is never changed by an update. When the update
  can tell that the bank refuses the task's login, one line says so and gives
  the command that sets the task up again, for a new PowerShell window. The
  command makes the task new, so what you changed in the task is lost. The
  update cannot tell, and prints no line, when the login is neither in the task
  nor, for the task's address, in your Windows user environment, when the task
  names its token file without the full path or runs anything else than
  `update --schedule` writes, or while Docker does not show a bank of this
  computer's own. A task that no longer starts by itself gets no line either.
  What each run did is in `~/.pseudolife-mcp/unattended-update.log`.
- A token file of your own, anywhere outside `~/.pseudolife-mcp` and Codex's
  folder, is never moved or changed.

To use a bank at another address, run `pseudolife-mcp connect <address>`. A
stored login goes there only when you say that it is the same bank ([Moving a
client to a new daemon](remote-bank.md#moving-a-client-to-a-new-daemon)).

## Claude Code plugin

### Private files behind a symlink or junction

The native client keeps its token file, board state and other private
files behind a symlink or junction when no other account could have made
the link or can change it. Then a home reached through a link (a `/home`
on another volume, macOS `/var` and `/tmp`, a Windows profile behind a
junction) and a data folder moved to another disk with a link work with no
setting. Any further link on the way to where a link leads is checked the
same way; the plain folders there get the checks they would get if a
setting named them directly, so a link into a folder other users may write
is as exposed as naming that folder.

| A link on the path to a private file | |
|---|---|
| Owned by you or root, in a folder owned by you or root that only its owner can write | followed |
| Owned by you or root, in a sticky folder such as `/tmp` | followed |
| Owned by another account | refused |
| In a folder its group or other users can write, without the sticky bit | refused: `chmod go-w '<folder>'` when the folder is yours, otherwise replace the link |
| Windows: a symlink or junction owned by you, SYSTEM or Administrators, which no other account may delete, rewrite or re-permission, in a folder (owned by you, SYSTEM, Administrators or TrustedInstaller) where no other account may delete entries, delete the folder, or change its access list (WRITE_DAC) or owner (WRITE_OWNER) | followed |
| Windows: a link whose stored target is a device path (`\??\GLOBALROOT\Device\...`), or whose reparse data is malformed | refused: the client cannot check where it leads |
| Windows: a junction made directly in `C:\`, which inherits Authenticated Users' Modify there | refused: another account could replace it |
| Windows: a OneDrive Files On-Demand (cloud-files) placeholder | a plain folder: it redirects nothing (what is in a synced folder can still be changed from the cloud, as the user) |
| Windows: any other reparse point | refused |
| More than 40 links on one path | refused as a loop |

A refused path is named in one line, on stderr and in the error: the link,
the cause and the one fix (`chmod go-w '<folder>'` for a folder you own
that others may write, otherwise replacing the link with a folder you own
and moving what it led to there). The frozen Python client refuses every
link.

The installers and `pseudolife-mcp update` apply the same rule to a
client's config file (Claude Code, Codex, Claude Desktop) before they edit
it. A config file that is itself your link (one kept with dotfiles) is
edited in place, with the folders along each of its links checked the same
way. On Linux one more case is followed for these config files: a link in
a folder that only its group may also write, when that group is your own
private group (your primary group, named as you are, with no other member
and no other account's primary group) and the folder is on a local
filesystem with no access ACL, as `umask 002` leaves `~/.config` on
user-private-group systems. That holds only while `nsswitch.conf` takes
accounts and groups from the local files, or also from `systemd` while
systemd's user database adds nothing to them; with any other account
source (systemd-homed, containers, LDAP, SSSD) the table above applies
unchanged.

### Where the plugin lives: one cache folder per commit

The plugin (`plugin/`, served by the `pseudolife-mcp` marketplace straight
from this repository's master) is an install of its own, like the shim.
Claude Code copies it into its plugin cache,
`~/.claude/plugins/cache/pseudolife-mcp/pseudolife-memory/<version>/`
(`CLAUDE_CODE_PLUGIN_CACHE_DIR` moves the whole `plugins` directory), and
each session runs its hooks from the folder it started with.

Claude Code names that folder by the `version` in the plugin's manifest,
and `plugin/.claude-plugin/plugin.json` deliberately carries none. The
version is then the marketplace commit (12 hex characters, as for
Anthropic's own plugins), so every change to the plugin gets a folder of
its own and an update never replaces a folder a session is using:

- `pseudolife-mcp update` and `ops/update.ps1 -All` / `ops/update.sh --all`
  refresh the marketplace clone and
  compare its plugin tree with the installed cache, byte for byte (CRLF
  read as LF; the top-level dot entries Claude Code keeps there, such as
  `.in_use/` and `.orphaned_at`, are skipped). When the two differ they run
  `claude plugin update pseudolife-memory@pseudolife-mcp`, which installs
  the new copy in a new folder beside the old one and switches the record
  in `installed_plugins.json`, and they compare again. Nothing is
  uninstalled at any point: an update that fails leaves the installed copy
  installed.
- A marketplace update that fails (a non-zero exit, or Claude Code's
  `Failed to update marketplace` line) leaves the clone where it was, so a
  cache matching it proves nothing: the step reports `failed`, never
  `current`, quoting the CLI's line, and the run exits with the client-step
  code. Claude Code clones a GitHub-source marketplace over SSH, which fails
  on a host with no github.com key in `known_hosts`.
- Before the refresh, a marketplace still recorded with the `github` source
  the installers used up to 0.16.1 is moved to
  `https://github.com/Pseudogiant-xr/Pseudolife-MCP.git` (the installers do
  the same on a rerun, through `pseudolife-mcp installer plugin-marketplace`). The step copies
  `settings.json`, `known_marketplaces.json` and `installed_plugins.json`
  to `plugins/backup-<time>-marketplace-https/`. It changes only the
  `pseudolife-mcp` entry's source under `extraKnownMarketplaces` (Claude
  Code refuses the add while that entry names another source), runs
  `claude plugin marketplace add` with the HTTPS URL, and checks that
  `known_marketplaces.json` followed. A refused add puts the entry back as
  it was and fails the step; the refresh still runs. An HTTPS source, a fork, a local
  directory or a pinned ref is left as it is. Both files are read under
  `CLAUDE_CONFIG_DIR` when it is set. For any other github-source
  marketplace, add github.com's key after checking its fingerprint against
  GitHub's published ones, or follow
  [the two steps by hand](older-installs.md#a-plugin-marketplace-added-as-pseudogiant-xrpseudolife-mcp). Do not
  use `claude plugin marketplace remove`, which uninstalls the plugin.
- Sessions already running keep the copy they loaded. A session started
  afterwards runs the new one. `/plugin marketplace update pseudolife-mcp`
  then `/plugin update pseudolife-memory@pseudolife-mcp` inside Claude Code
  do the same.
- Claude Code stamps the replaced folder `.orphaned_at` and deletes it
  itself 14 days later, once no running session marks it `.in_use`
  (Claude Code 2.1.283; the sweep runs at most once a day).
- The plugin's release, which the SessionStart hook reports to the daemon
  for the version handshake, is in `plugin/release.json`, pinned to the
  release version (`rust/ci/release_version.py`) by
  `tests/test_plugin_packaging.py`.

Until 2026-09-30 the manifest carried the release version. Every plugin
change on master then landed on the same folder name: `/plugin update`
answered "already at the latest version", and the updater's uninstall and
reinstall could not replace a folder running sessions held (EPERM on
Windows), which left the plugin uninstalled until the apps were restarted.
The first update past that change installs a commit-named copy beside the
release-named one. A marketplace clone that still offers the installed
version (an older clone, or a fork that pins one) cannot install beside
it; the updater reports that as failed and leaves the plugin installed.

Codex keeps a copy of its own (a plugin without a version sits under
`local/` in `~/.codex/plugins/cache/`) and runs plugin hooks only once
they are approved: rerun the installer with `--codex-hook-trust yes`
(`-CodexHookTrust yes` on Windows), or approve them in Codex's `/hooks`
([Codex hook re-approval](#codex-hook-re-approval-on-every-update-path)).

## Session identity

Every request resolves "which session/episode does this write belong to"
through one chokepoint, evaluated in strict precedence order:

| tier | source | scope | notes |
|---|---|---|---|
| 1 | `X-PL-Session` header | per session | the stdio shim sends this on every call: Claude Code's own session id under Claude Code (the id tier 3 registers), one id per shim process elsewhere, the thread id on each Codex call; any integrator can |
| 2 | explicit `episode` argument | per call | pass an open episode id (or its unambiguous ≥8-char prefix) on a write (`memory_store` / `memory_outcome` / `memory_fact_set` / `memory_set_add` / `memory_world_set` / `memory_supersede` / `memory_consolidate`), and on the lifecycle tools `memory_episode_start` / `memory_episode_end` / `memory_session_title` — where a resolved handle wins outright (they never consult the header tiers); on `memory_search` / `memory_recall` / `memory_lesson_search` it names only the episode of the event they log; the daemon mints it and advertises it in the SessionStart briefing |
| 3 | hook-registered active session | machine-scoped pointer | the SessionStart hook forwards Claude Code's own `session_id`; a SessionEnd hook closes it. A singleton — concurrent sessions race it, which is why the lifecycle tools take the per-call handle |
| 4 | `mcp-session-id` header | per connection | **retired** — the header names the connection (concurrent sessions share it) and the MCP 2026-07-28 revision (SEP-2567, "Sessionless") removes it from the protocol. `PSEUDOLIFE_LEGACY_TRANSPORT_SESSION=1` restores it for one release as a rollback hatch |
| 5 | none | — | writer id + idle-gap sessionization (the reaper) — the documented floor when nothing above resolved |

An exact **host session id** from the board can also anchor `episode`, but
only while its root episode is open. Session-id prefixes, unknown ids and
closed-session aliases do not resolve. In a hookless session, first call
`memory_session_title(title="My task")` **without** `episode`, then retry
with the full session id. These alias rules do not change daemon-minted
episode handles' prefix and resume behavior; see
[Episodes](episodes.md#using-a-board-session-id-without-hooks).

**Why the header outranks the handle when both are present.** A shim
header is infrastructure-asserted, by the host or per OS process; an `episode` handle is
model-supplied and can be confused between two concurrent sessions'
briefings. But identity and target episode are separable — a write still
lands in the handle's named episode even when the header wins identity for
stamping, and it opens no episode for a different header session. An unknown,
closed, or ambiguous handle never fails the write —
it degrades to the next tier and the result carries
`"episode_warning": "unknown or closed episode handle"`.

**Tier 3's limitation.** The active-session pointer is one machine-scoped
value, last-start-wins: whichever SessionStart hook fired most recently
owns it until its own SessionEnd clears it (or a later SessionStart
overwrites it). Two concurrent sessions that are both *unheaded* (no shim)
and *handle-less* (no `episode` argument) still misattribute to the newer
one — tiers 1 and 2 are the actual concurrency answer, not tier 3. Accepted
as YAGNI until a real multi-writer/LAN deployment needs a per-writer
pointer.

This cuts across clients, not just across Claude Code sessions: because the
pointer is machine-scoped, a **second client that sets no identity of its
own** — e.g. Codex or a ChatGPT connector talking to the daemon over direct
HTTP with no shim, no hook, and no `episode` argument — resolves at tier 3
to whatever session the Claude Code hook last registered, so its writes are
attributed to Claude's session episode. The fix is the same as for
concurrent sessions: give the second client a tier-1 identity (run it
through the stdio shim) or pass explicit tier-2 `episode` handles on its
writes. The installer's shim mode wires **Codex** through the shim by
default (2026-07-19), and **Gemini CLI** the same way (2026-08-29); each
first-class provider's registration also carries its own
`PSEUDOLIFE_WRITER_ID` (`claude-code` / `claude-desktop` / `codex` /
`gemini` / `antigravity`) so a shared bank attributes writes per agent (see
[the providers guide](providers.md)). ChatGPT connectors and other
direct-HTTP clients still hit the tier-3 leak.

**Pointer TTL.** A client that crashes or is killed never fires SessionEnd,
so without a bound its pointer would attribute every later tier-3 write to a
dead session until the next SessionStart overwrote it. The pointer therefore
expires: one older than `PSEUDOLIFE_ACTIVE_SESSION_TTL_SECONDS` (default
`21600` = 6 h, the resume window — past it a return starts a fresh episode
anyway; `0` disables the TTL) is treated as stale and tier 3 falls through to
the transport/idle-gap floor. The timestamp refreshes on-set only, which
Claude Code re-fires on resume/compact, so a genuinely active session stays
live; resolution never refreshes it (a wrong client's traffic can't keep a
dead session's pointer alive).

The resolved identity becomes the episode's `session_key` wherever it's
used; `session_key` is a free-text field, so none of this required a schema
change.

## Sharing memory on the LAN

Moved to its own page: [Sharing one bank across machines](remote-bank.md).
In short, the daemon **refuses to bind a non-loopback host without a token**
(`PSEUDOLIFE_MCP_TOKEN` or a `PSEUDOLIFE_MCP_TOKENS` map), a configured token
lets `/mcp` accept a LAN, tailnet or reverse-proxy `Host` header, and
Postgres stays loopback-only. That page covers the exposure recipes
(Tailscale Serve, LAN publish, reverse proxy), per-machine principals, board
admission, and client-only installs.

## Data layout

**Containerized / daemon mode.** The durable source of truth is
**Postgres**, which lives in an *external* Docker volume:
`pseudolife-mcp-bank` by default (entries + facts + graph). A second
external volume, `pseudolife-mcp-state`, is the daemon's data directory
(`/data`): its `config.yaml`, the deep dream's graph snapshots, and any
pre-v57 ChromaDB document store and counter file `weights.pt`. Both of
those are kept on disk after their one-time import, the file as
`weights.pt.imported`; ingested documents and the CMS counters live in the
bank since v57, and the cortex is in the bank too.

Both volumes are declared `external` in `ops/docker-compose.yml` precisely
so a container teardown can't take them with it. `pseudolife-mcp backup`
needs no checkout and writes to the per-user backups directory. The
checkout's host `data/` dir holds only backups (`data/backups/` from
`ops/backup.ps1`: a `pg_dump` of the bank *plus* a tar of the state
volume) and one-time legacy-import staging, *not* the live bank.

> [!CAUTION]
> To wipe the bank in this mode you must drop those volumes deliberately.
> **Never run `docker compose down -v` or `docker volume rm` without
> `pseudolife-mcp backup` first.** `stop` / `start` and `up -d --build`
> keep both volumes.

#### The bank survives a clean-up of Docker

`docker compose down` removes the bank's containers, and
`docker volume prune -a` then deletes every volume that no container uses.
So the installer and `pseudolife-mcp update` start a small container beside
the stack, `pseudolife-mcp-keep-volumes`, that does nothing but keep the
bank's two volumes in use. It mounts them read-only, has no network, and
starts again with Docker. After a change of a volume or of the PostgreSQL image
a new one takes over before the old one goes, and has a number behind the name
if the old one had none. While it runs, `docker compose down` followed by
`docker system prune -a --volumes` and `docker volume prune -a` leaves the
bank in place, and the next `docker compose up -d` starts with it. The search
models, which such a prune takes, are downloaded again.

These still delete the bank:

- `docker volume prune -a` while the stack is down and that container is gone.
  A stopped one still protects the volumes, but `docker container prune` and
  `docker system prune` remove it;
- `docker volume rm` once no container uses the volume;
- deleting the whole `pseudolife-mcp` group in Docker Desktop, if you then
  prune: the group can include that container;
- a reset of Docker itself: "Clean / Purge data" or "Factory reset" in Docker
  Desktop, or `wsl --unregister` of its distribution.

So it does not replace a backup.

```bash
pseudolife-mcp installer keep-volumes off   # remove the container; updates leave it off
pseudolife-mcp installer keep-volumes on    # start it again, while the stack is up
```

After a plain `docker rm`, the next update starts it again. A bank that keeps
its files in folders of the computer needs no such container and gets none.
The container holds the volumes that the bank's two containers mount now,
whatever `ops/.env` names. No update moves PostgreSQL to another volume, so a
copy of the bank in a new volume has no protection until the stack runs on it.
After such a move, see with `docker inspect` that both containers mount the
new volumes, then run `pseudolife-mcp installer keep-volumes on`; the
installer and the next update do the same. For an image build or a test,
`PSEUDOLIFE_KEEP_VOLUMES=off` in the environment stops the installer and
`update` from starting it.

**File mode is retired:** the daemon needs `PSEUDOLIFE_MCP_DATABASE_URL`
and refuses to start without it, so a `data/` directory is never the bank.
Files a pre-v57 install left in the state volume (a ChromaDB document store,
`weights.pt`) are import-only. On a running Python installation, release-mode
`pseudolife-mcp update` can import them through the archived 0.23.1 image.
For a restored Docker backup, see
[Recover documents from an old backup](#recover-documents-from-an-old-backup).

### Documents directory

`document_ingest` reads only files inside its documents directories, so an
agent can index a document you put there and nothing else on the daemon's
machine. The Docker install creates `~/.pseudolife-mcp/documents` (on
Windows `%USERPROFILE%\.pseudolife-mcp\documents`) and mounts it
read-only into the daemon container at `/documents`; copy a file there and
ingest it as `/documents/<name>` (subdirectories work too). Install and
`pseudolife-mcp update` create the folder when it is missing and change
nothing when it is there.

- `memory.reference.ingest_roots` in `config.yaml` (a list of absolute
  directories) adds documents directories, for example a directory you
  mount into the container yourself.
- `PSEUDOLIFE_DAEMON_DOCUMENT_ROOTS` (a path list, `:`-separated on Linux
  and macOS, `;` on Windows) names more; the Compose files that the
  installer and `update` use set it to `/documents` beside the mount.
  `ops/docker-compose.stack.yml` has neither: add both yourself.
- The daemon reads from the union of both. With neither set every ingest is
  refused as `no_document_roots`, and a configured directory that does not
  exist is skipped.
- A path is resolved first (links followed, `..` applied) and must still be
  inside a documents directory, which is itself resolved, so a link leading
  out of one is refused as `document_outside_roots`, as is any path outside,
  whether or not it exists.
- `/proc`, `/sys`, `/dev` and `/` can never be documents directories: the
  daemon refuses to start with one configured.
- On Linux the folder is world-readable (`0755`) so the container's daemon
  account can read it, inside the owner-only `~/.pseudolife-mcp`, which
  keeps other users of the machine out; files you copy in need to be
  readable by others too (the default `umask` makes them so). A file the
  daemon cannot read, or a folder on the way to it that it cannot search,
  is refused as `document_unreadable`, naming that file or folder and the
  `chmod` that fixes it (`a+r` on the file and `a+rx` on the folders above
  it, or `a+rx` on the folder). Run the `chmod` on the host, where
  `/documents` is `~/.pseudolife-mcp/documents` unless you mounted another
  folder, not inside the container. A path the daemon cannot reach for
  another reason, such as a name too long for the filesystem, is refused
  with the same code and the operating system's error.
- A daemon that already mounts something else at `/documents` stops
  `pseudolife-mcp update` before anything changes: move that mount to
  another container path and add the path to `memory.reference.ingest_roots`.
- If Docker created the folder before the native update could (an update
  run by an older client), it belongs to root. The client steps of that same
  update, and every later install or update, give it back to you with a
  one-off container of the daemon image already on the host (only that
  folder mounted, only its owner changed) and say so in one line; where
  Docker cannot, or another non-root account owns the folder, they name the
  `sudo chown` that gives it back instead.

## The test suite's Postgres login: `pseudolife-mcp test-login`

The bundled Postgres serves the bank and the test suite's databases under
one superuser role, `pseudolife`, whose password is `POSTGRES_PASSWORD` in
`ops/.env`. So that test runs (and the agent sessions that start them) do
not need that password, run once on the daemon host:

```bash
pseudolife-mcp test-login create            # --rotate for a new password
```

In one run it:

1. creates the role `pseudolife_test` (`LOGIN CREATEDB`, nothing more);
2. revokes `CONNECT` on the bank and on `template1` from `PUBLIC`. It
   refuses first if a role connected to the bank now would lose it, or the
   daemon's database user when `PSEUDOLIFE_MCP_DATABASE_URL` is set in that
   shell; without it the daemon user is reported as not checked;
3. hands the role leftover per-run test databases so the suite can prune
   them;
4. installs `vector` in `template1`;
5. writes the login to an owner-only `~/.pseudolife-mcp/test-pg.env`,
   which the suite reads before `ops/.env` (`PSEUDOLIFE_TEST_PG_LOGIN_FILE`
   moves it).

It runs `psql` inside the `pseudolife-mcp-postgres` container, or uses
`--admin-url` for another server, and is idempotent.

Who runs it:

- **The installers** run it only with `-TestLogin` / `--test-login` (for
  contributors who run the suite against this server).
- **A checkout deploy** (`ops/update.ps1` / `ops/update.sh`, a
  contributor's host) runs it when this account has no login file, the
  bundled Postgres container runs here, and this account's suite connects
  to it. The suite connects to it when its `PSEUDOLIFE_TEST_PG_HOST_PORT`,
  else that variable in `~/.config/pseudolife-suite/env`, else
  `127.0.0.1:5433`, is the container's published port; a host whose suites
  use another server is skipped with one line. When only the suite's
  default matched (no variable, no env file, as for a deploy run as root),
  it asks once at a terminal, default no, and without one skips with one
  line naming `test-login create`. It never passes `--rotate`, and
  `-NoTestLogin` / `--no-test-login` skips it. A refusal only warns, with
  the fix.
- **A release update** (`pseudolife-mcp update`) never does.

A bank restore keeps the bank closed: `ops/restore.*` revoke `CONNECT`
from `PUBLIC` again after recreating it, and from a rehearsal's scratch
copy. This runs on every restore, so a custom role that reached the bank
only through `PUBLIC` needs its own `GRANT CONNECT` again afterwards.
Re-running `test-login create` checks it.

Details, and running agent sessions under a separate account:
[agent isolation](agent-isolation.md).

## Windows / WSL2 memory (Docker tier)

Docker Desktop's WSL2 VM (`Vmmem`) claims up to **~50% of host RAM** by
default, which is far more than the stack needs. Adding up the parts
measured 2026-09-23:

- the daemon: ~2.5 GB with the bf16 embedder or ~4 GB with fp32;
- the extractor sidecar: a ~5.3 GB mmapped model plus its context;
- Postgres.

The whole stack wants ~9 GB under dream load with the default sidecar
(~10 GB with fp32), or ~3 GB in `claude-only` mode (~4.5 GB), where the
Qwen3 embedding backbone is the bulk of it. Encode bursts add up to ~1 GB
on top.

Those daemon figures are the Python daemon's. The Rust daemon runs the
embedder in fp32 and refuses an explicit `bf16` at startup
(`embedding.cpu_dtype: auto` means fp32 there); it peaked at 4.2 GiB under
write load (measured 2026-11-06).

Cap the VM by copying `ops/wslconfig.example` to
`%USERPROFILE%\.wslconfig`, tuning `memory=`, then `wsl --shutdown`.

The daemon container is separately hard-capped at 6 GB, with memory+swap
pinned to the same value so exceeding it is a clean container restart rather
than a host-wide memory event. `PSEUDOLIFE_DAEMON_MEM_LIMIT` in `ops/.env`
raises it for very large banks; `/health`'s `memory` block shows how close
the daemon runs to it (`near_limit` at 90%).

After `wsl --shutdown` the host port forward is gone; `docker restart
pseudolife-mcp-daemon` re-establishes it.

## Backups

### The daily backup

**The bank is backed up every day.** The installer, and on an existing install
the next `pseudolife-mcp update`, sets up a job in the computer's own
scheduler: a systemd user timer on Linux
(`pseudolife-backup.timer`), a scheduled task on Windows
(`Pseudolife Backup`), a LaunchAgent on macOS (`org.pseudolife.backup`).
The job needs no checkout. Installer and update print one line about it, and
change nothing when it is in place. Once switched off, it stays off through
later updates, also when you disabled it in the scheduler itself. After an
update with `--daemon-only`, a client that is too old for the job says so;
`pseudolife-mcp update --clients-only` then updates it and sets the job up.

```bash
pseudolife-mcp backup --schedule      # set it up again
pseudolife-mcp backup --unschedule    # stop it; the backups stay
```

- **When it runs.** The job looks every hour whether the last good backup is
  a day old, and backs up if so. A run missed because the computer was off,
  asleep or without Docker is therefore made up within about an hour. A
  backup that you make by hand counts too. After a failure it waits six hours
  before it tries again, but only one hour if another command held the update
  lock or a container of the bank was not there.
- **Where they go.** `~/.pseudolife-mcp/backups`, outside every Docker
  volume. On Linux and macOS only your user can read them; on Windows they
  have the permissions of your user folder.
- **What is kept.** Every backup of the last seven days, before those one a
  week for four weeks, before those one every four weeks for about six months,
  and always the newest eight, also after days without a backup. That is about
  17 backups; one takes about 55 to
  70% of the size of the bank. Only their age decides, never what the bank
  holds.
- **Whose backup it is.** Each backup has a small file beside it that says
  which computer and which bank it is of
  (`pseudolife_backup-<timestamp>.json`), so several banks can share a folder.
  A run removes only backups of its own bank.
- **Backups from before this job stay** until you delete them, because they do
  not say whose they are. Each run tells you how many there are. The copy that
  `update` makes in the same folder before it deploys is another matter: as
  before, the next updates remove such copies after seven days, except the
  newest three.
- **To keep every backup,** make them in a folder of their own, for example
  `pseudolife-mcp backup --out <folder> --keep-days 36500`. In
  `~/.pseudolife-mcp/backups` the job also thins out the ones you make by hand.
- **Something else already does it.** Installer and update add nothing when
  they find a cron entry, a timer, a LaunchAgent or a scheduled task of yours
  that runs `pseudolife-mcp backup` or a checkout's `ops/backup` script, and
  say which. They cannot look into another user's crontab. So on an existing
  bank they also add nothing when a checkout's script backed it up within the
  last 26 hours, and name the command for the case that this was not a daily
  job. A backup that `update` made with that script does not count, also when
  that update was cut short after it. An entry of yours that has the job's own name is never replaced or
  removed either; give it another name if you want the job beside it.
- **While you are logged out (Linux).** A user's timers stop at logout unless
  `loginctl enable-linger` is on for that user. The installer switches it on
  and says so, or names the command when the system does not allow it.
  `--unschedule` switches it off again only if the job had switched it on and
  no other Pseudolife job needs it. On Windows and macOS the job runs while
  you are logged in.
- **In a login that cannot reach your systemd (Linux),** as after `su` or
  `sudo`, installer, update and `doctor` cannot see whether the timer runs.
  They say so and change nothing. The installer counts it as open only when
  there is no good backup from the last day.
- **If the job cannot be set up,** installer and update say why, and the
  installer names it at its end and exits with status 5.
- **For an image build or a test,** `PSEUDOLIFE_BACKUP_JOB=off` in the
  environment keeps installer and update away from the scheduler.
- **A machine without a bank** (a client-only install) gets no job. When
  `move` takes the bank to another machine, the old machine's job goes.

**What the daily backup does not save.** Look at these before you rely on it:

- **A loss noticed late can cost the notes between two kept backups.** Notice
  within a week (seven new backups) that notes are gone, and yesterday's or an earlier day's backup
  has them. After that, the newest backup from before the loss can be up to a
  week older than the loss, and after about four weeks up to four weeks older;
  notes written in between are gone. After a little under six months there can
  be no backup from before the loss. To keep one for good, copy both of its files out of
  the folder.
- **A full disk stops new backups.** A run needs 2 GiB of free disk plus one and
  a half times the size of the bank (8 GiB instead of 2 while the daemon is
  stopped, because part of the bank cannot be measured then). With less it
  fails, removes nothing and says how much the backups there take.

**When the bank has shrunk, you are told.** If the notes, facts or lessons in a
new backup are fewer by more than a quarter (and by at least ten), or gone,
against the fullest backup of the last seven days, new sessions and
`pseudolife-mcp doctor` say so with the numbers, for up to a week. It is
information only: no backup is kept or removed because of it. If you did not
delete the notes, [restore](#docker-banks-without-a-checkout) a backup from
before.

**When backups stop, you are told.** After 48 hours without a good backup, new
sessions start with a line that says since when, and why the last try failed
(for example, a full disk). `pseudolife-mcp doctor` shows the same and whether
the job still stands in the scheduler. After a few days with the computer off,
the line can show once, until the job has caught up within the hour. New
sessions say nothing after `--unschedule`.

These backups are on the same disk as the bank. For a broken disk or a lost
computer, copy the folder elsewhere too; the checkout scripts below can keep a
mirror.

### Docker banks without a checkout

Run on the Docker host with the installed CLI and existing bank containers;
no source checkout or host PostgreSQL client tools are needed:

```bash
pseudolife-mcp backup
pseudolife-mcp backup --out <backup-directory>
```

Backup detects the Docker bank, dumps through its PostgreSQL container and
archives the daemon's `/data`, even if the daemon is stopped. It prints
both artifact paths, by default under `~/.pseudolife-mcp/backups`. Keep the
pair together and copy it off-disk.

Options:

- `--keep-days` defaults to 7. Without it, one pair for each of the four weeks
  and the six months before stays too
  ([what is kept](#the-daily-backup)); with it, only the days you name count.
  Docker rotation keeps or removes a dump and
  its state archive together and always keeps the newest eight pairs without
  the option and the newest three with it, so 0 leaves those three. 0 does not mean "never delete": to keep every backup,
  pass a large number such as `36500` and a folder of their own with `--out`,
  because the daily job thins out the default one.
- For nonstandard names, pass `--container <postgres>` and
  `--daemon-container <daemon>`.
- `--db`, `--user` and `--db-port` override the database identity
  otherwise read from the daemon configuration.

If Docker is installed but cannot be asked whether the bank containers
exist (the engine is stopped or still starting), backup refuses rather
than archive a data directory without its database. Start Docker and
retry, or pass `--data-dir <directory>` to back up a data directory
without a database.

**What a backup captures.** The daemon keeps serving throughout: nothing
is stopped. The dump is the database at the moment pg_dump starts (its
snapshot). `/data` is archived after the dump has finished, so the pair is
two points in time a few seconds or minutes apart, and a write made
between them can be in one and not the other. For a pair taken at one
instant, stop the daemon first.

**How a backup is verified.** Each file is written under a `.part` name,
read back (the dump's completion marker, the archive read to its end with
restore's path checks) and only then renamed, so the two printed paths
exist and are complete. A failure or Ctrl-C leaves no file under a backup
name and says `No backup was written`.

If a file in `/data` changes or vanishes while it is archived, `tar`
reports it and that archive is discarded. Backup takes the archive again,
up to three attempts 10 seconds apart, keeping the verified dump, and says
which attempt it kept (the archive is then later than the dump by those
attempts). If every attempt meets a change, the backup fails with tar's
own line and says to retry when the daemon is quieter or to stop it for
the backup.

Any other failure names its cause: a directory that cannot be written, a
step that timed out or could not start, or tar's or Docker's last line of
complaint. If a file this run had already published cannot be removed
again, the message names it instead of saying nothing was written.

**What backup refuses:**

- an `--out` inside the daemon's `/data` volume (the archive would contain
  itself);
- a missing database;
- a lite bank, which needs the Docker install;
- a run while another update, restore, backup or move holds the update lock
  (the refusal names that process's pid).

**Rotation.** Rotation looks only at files with this command's exact names
(`pseudolife_memory-<date>-<time>-<8 hex>.sql.gz` and
`pseudolife_state-…tgz`) and groups them by that timestamp:

- A dump and an archive with one timestamp are a pair, kept or removed
  together. The newest pairs stay (eight, or three with `--keep-days`), and
  an older pair goes once both of its files are older than `--keep-days`.
- A file whose partner is missing is never removed. If its small file still
  says that it is of this bank, as after one half was deleted by hand, backup
  lists it as `kept unpaired:` so you can delete it yourself. Other halves
  stay without a line: one left by a backup killed between its two renames,
  one from before this job, and the state-only safety archive the Python
  restore writes when the database did not exist.
- Rotation never touches restore's safety pairs or a file a restore
  journal names. A safety pair an earlier native restore wrote under the
  backup names is kept by the `pseudolife_restore-<timestamp>.txt` note
  beside it. One the Python restore wrote has no note, but it does not say
  which bank it is of either, so it stays until you delete it.
- If the data directory cannot be listed or a restore journal in it cannot
  be read, rotation is skipped for that run with a warning that says why,
  and the new backup still succeeds.

A `.part` file a killed backup left in the backup directory is removed by
the next backup once it has not changed for 10 minutes (a newer one may
still be written by an older client, which takes no update lock). A
staging directory a killed restore left in `/data` is left out of the
archive.

Restore **replaces** the existing bank:

```bash
pseudolife-mcp restore --backup-file <dump.sql.gz> --state-archive <state.tgz>
```

It asks once:

```text
Restore replaces the existing bank after taking a safety backup. Continue? [y/N]
```

Use `--yes` to consent without a prompt. A noninteractive call without it
refuses and restores nothing (`rerun with --yes to confirm`, exit 2). Only
a real console counts as a terminal, so on Windows stdin and stdout
redirected to `NUL` refuse too. A dump or state archive whose compressed
data is corrupt is refused (exit 2) before anything changes.

Before replacement, restore stops the daemon and saves the current
database and state as a safety pair outside any checkout:

- The pair goes to `~/.pseudolife-mcp/backups` by default, regardless of
  the data-dir setting.
- `--safety-dir <directory outside a checkout>` selects another location;
  it must also be outside the state mount being replaced.
- If the destination database is absent, only its existing state is
  safety-archived.

The state archive is opt-in: omit `--state-archive` for a database-only
restore. By default restore starts the daemon and waits up to ten minutes
for it to report ready (a Rust daemon's first start can provision its
models first); `--leave-stopped` keeps it stopped. A daemon without a
published health port needs `--daemon-url <http://...>` or
`--leave-stopped`.

**What restore checks in the archive.** Before it stops anything, restore
reads the dump and the state archive to their ends. The archive must be
one GNU `tar` extracts exactly as restore checks it: POSIX extended
headers (`path`, `linkpath`, `size`) and GNU long names are read, and
numeric fields and the ustar prefix are read as tar reads them. Only plain
files, links and directories are read (a member whose final name ends in
`/` is a directory). Each of these is refused, with the reason:

- any other member type;
- a link or directory with a non-zero size;
- a hard link to anything but a plain file before it;
- an extended header that repeats or empties a name or size;
- a GNU long name over 1 MiB;
- a sparse member;
- a global extended header that sets a name or size;
- a damaged header anywhere;
- a `move.json` that is not a plain file;
- anything but zeros after the end marker.

**What restore checks on disk.** The state is not judged by its headers
alone. Before the database is dropped, restore extracts the archive into a
fresh staging directory in the daemon's `/data` volume
(`/data/.pseudolife-restore-<run>`) and checks what `tar` actually wrote:

- only plain files, directories and symlinks;
- every symlink relative and leading, through the tree's own links, to a
  place inside it as it will be once it is `/data`;
- no file sharing its inode with anything outside it;
- no setuid or setgid file (a setgid directory, as a group-shared `/data`
  has, is restored);
- nothing mounted inside it.

If that check refuses, the staging directory is removed, the daemon starts
again and nothing was changed. After the replay the old state (except
`move.json`) is removed and the staged entries are renamed into place.
`/data` itself keeps its own owner and mode.

A top-level `.pseudolife-restore-<run>` directory is never part of the
state: restore removes one before its safety backup, the safety backup
leaves it out, and restore never extracts one from an archive. Such a
directory is one a killed restore left behind. The name is that prefix and
exactly 16 lowercase hex digits, so a directory of your own with a similar
name is kept.

**What restore replaces.** Restore replaces only the `/data` volume. A
daemon with another volume or filesystem mounted inside it (for example at
`/data/models`) is refused before anything is stopped when
`--state-archive` is given, because replacing `/data` would empty that
volume and could not replace it. Mount that volume outside `/data`, or
restore the database alone without `--state-archive`.

Restore reads both the daemon's `docker inspect` mounts and the mount
table a helper over its volumes sees, which also shows a filesystem
mounted below a host folder bind-mounted as `/data` (Docker binds are
recursive). Should one appear only after the database was replaced, the
swap still refuses before removing anything, says the state volume is
unchanged, and offers the database-only command that puts the database
back.

A lite (embedded PostgreSQL) bank is refused: restore replaces a Docker
bank only, so install the Docker bank first
([Move a lite bank to Docker](#move-a-lite-bank-to-docker)). Restore runs
the `docker` it finds on an absolute `PATH` entry (never the current
directory), or the full path in `PSEUDOLIFE_DOCKER`.

**If restore fails or is interrupted.** Each step runs only after the one
before it succeeded, and the first failure or Ctrl-C ends the run there
with the bank's state and the command to run next.

- **Up to the database drop** the bank is unchanged: a staging directory
  is removed before the daemon is started again (one a killed run left
  behind is removed by the next restore before its safety backup).
- **Once the drop has begun** the daemon is left stopped, so it never
  serves a half-restored bank. The message names the recovery command for
  the safety backup (`pseudolife-mcp restore --backup-file <safety dump>
  --state-archive <safety state> ... --yes`) and the command that finishes
  this restore. The same recovery command is written beside the safety
  pair as `pseudolife_restore-<timestamp>.txt` before the drop, for a run
  killed outright.

Restore also records `restore-in-progress-<bank>.json` in
`~/.pseudolife-mcp` (or `PSEUDOLIFE_MCP_DATA_DIR`) before the drop and
removes it once the database and state are restored (a journal it cannot
remove is reported, to delete by hand). A later restore of the same bank
sees it:

- If that run fails before its own drop it changed nothing and leaves the
  daemon stopped, and gives both courses: if the bank was not repaired
  since the interrupted restore, recover it from that restore's safety
  backup; if it was, start the daemon and delete the journal.
- Every message after its own drop names both safety backups with their
  dates: the bank as it was before the interrupted restore, and as it was
  immediately before this run (the incomplete bank the interrupted restore
  left, unless it was repaired since).

Rerunning either command after an interruption at any step is safe. Safety
backups are never rotated.

**Free space:** Docker update and restore check for at least
**8 GiB free** in Docker storage and the host filesystems used for backups.
A backup alone needs 2 GiB plus one and a half times the size of the database
and `/data` together (8 GiB when their size cannot be read).

- The `backup` and `restore` commands stage the tar stream they copy out
  of each container on the selected backup destination's filesystem (the
  backup directory, or restore's safety directory), not the system
  temporary directory. They check the floor on that destination before
  writing anything there, and the staging files are removed on success,
  failure or interruption.
- Restore also checks PostgreSQL's writable mounts and, when replacing
  state, the state mounts. `/data` must have 8 GiB free beyond the
  archive's size plus what it unpacks to, since the new state is extracted
  beside the old one from a copy of the archive.

A low-space refusal says:

```text
less than 8 GiB is free on <location>; free at least 8 GiB there, then retry. Nothing was changed
```

Free space on the named filesystem and rerun the same command. These
checks precede bank replacement; a first checkout build without a current
container or image can only check the host and warns that Docker storage
could not be checked.

### A bank named by a database URL

With `PSEUDOLIFE_MCP_DATABASE_URL` set, on a host without a Docker bank or
with `--data-dir` given, `pseudolife-mcp backup` dumps that bank with
`pg_dump` and archives the data directory:

- `pg_dump` is a lite tier's bundled copy under `~/.pg0/installation` when
  one is present, else the first in `PATH`'s absolute directories.
- The data directory is `--data-dir`, else `PSEUDOLIFE_MCP_DATA_DIR`, else
  `./data`.

**The URL's password.** On Linux and macOS the URL's password reaches
`pg_dump` through its environment (`PGPASSWORD`), not its command line, so
other accounts on the host cannot read it in the process list. There, a
URL that would still put a secret on that command line is refused before
`pg_dump` starts, and the message names the fix: an `sslpassword` or
`oauth_client_secret` belongs in a `pg_service.conf` entry named with
`service=<name>`, and a password beside `service=` or `PGSERVICE` belongs
in that service's entry. `migrate-flat --apply` applies the same rule.
Windows passes the URL as before, since it shows a command line only to
its own account and administrators.

**File names and concurrent runs.** Each run writes its dump and state
archive under partial names of its own, so two runs never write into the
same file, and a run never replaces a backup another run already
published. The finished files are named by the second the run started: a
second run started in the same second into the same directory (or in the
hour a daylight-saving change repeats) is refused with `a backup stamped
<time> already exists in <directory>` and keeps nothing. Retry a second
later, or give concurrent backups separate `--out` directories.

**Rotation.** Each run removes this command's own files in the backup
directory once they are older than `--keep-days` (default 7), and never the
files it has just written. `--keep-days 0` therefore removes every earlier
backup and keeps only the new one; to keep every backup, pass a large number
such as `36500`. A negative number is refused before anything is written, also
for a Docker bank. A run without a database rotates state archives only and
leaves earlier dumps alone.

**Permissions.** On Linux and macOS both files are created owner-only
(`0600`), and a backup directory the run creates is `0700`; an existing
directory keeps its mode.

### Checkout backup scripts and rehearsals

`ops\backup.ps1` (Windows) / `ops/backup.sh` (Linux/macOS) runs `pg_dump`
inside the container into `data\backups\` with 7-day rotation. It also
tars the daemon **state volume** into a sibling `pseudolife_state-*.tgz`:
the daemon's `config.yaml`, graph snapshots and any pre-v57 ChromaDB
document store live only in that volume (the cortex, and ingested
documents since v57, are in Postgres).

- **Rotation.** `-KeepDays` / `--keep-days` (default 7) removes older
  backups, never the files the run has just written. `-KeepDays 0` removes
  every earlier backup; `--keep-days 0` in `backup.sh` counts whole days, so
  it spares those less than a day old, except on macOS, where `find` rounds
  up. To keep every backup, pass a large
  number such as `36500`. `-KeepDays` takes a fraction of a day, such as
  `0.5`. A negative number or an empty value is refused. `--no-rotate` /
  `-NoRotate` removes nothing older in that run, in the folder or on the
  mirror. A run that cannot make a state archive, for example because the
  daemon is stopped, removes none, so the last one stays, in the folder and on
  the mirror. If the disk has no room for a new one, that goes on, with a
  warning on every run, until you free some space.
- **Mirror.** An optional off-disk mirror via `PSEUDOLIFE_BACKUP_MIRROR`
  carries the dump, the state archive and the manifest.
  `PSEUDOLIFE_BACKUP_MIRROR_KEEP=N` (or
  `-MirrorKeep` / `--mirror-keep`) caps the mirror at the newest N files
  per kind by name, which is handy for cloud-synced folders. The complete
  copy a run has just made always stays: beside N dumps with a tag in their
  name (such as a migration's `pg18cut`), which sort above a date, the mirror
  holds one more than N until you move or delete such a dump.
  The files are copied with `.part` at the end of their names, checked and
  then renamed, the dump last, so the mirror must allow renaming. A run that
  fails there (a full drive, a share that drops out) prints a warning with
  the reason, removes no older backup and still exits 0, because the backup in
  `data\backups\` is safe. With no room for one more backup, every run warns
  until you free some space. The scripts clear their own `.part` files
  after about a week. A mirror that is the backup folder itself is skipped.
- **Rehearsal.** The matching `restore` script rehearses the newest backup
  into a scratch database by default (never touching the live bank) and
  only replaces the live bank with an explicit `-Apply` / `--apply`. Add
  `-StateArchive <pseudolife_state-*.tgz>` / `--state-archive` to also
  restore the state volume (opt-in, so a DB-only restore never clobbers
  current state). A rehearsal and a real restore both read the dump and the
  state archive to their end first and stop, with nothing changed, if one is
  cut off or damaged. The safety backup a real
  restore takes removes no older backup, whatever its age. A real restore
  stops with the bank unchanged if Docker cannot confirm that the daemon
  has stopped. With a state archive it also saves the stopped daemon's
  current state as `pseudolife_safety_state-<stamp>-<random>.tgz` in the
  backup folder and prints the path. If it cannot save that copy, it stops
  before it replaces the database or the state, and the daemon stays
  stopped. Rotation leaves that copy alone, so it stays until you delete it.

Each dump also gets a `pseudolife_manifest-<stamp>.json` beside it: the
per-table row counts, read from the dump itself. The manifests drive a
**row-count gate**:

- If `entries`, `facts` or `lessons` fell by more than 25%
  (`-MaxRowDropPercent` / `--max-row-drop-percent`) against the newest
  manifest that was not itself held, the script keeps the new dump but
  skips local rotation and mirror pruning and says so loudly. It looks for
  that baseline in both the backup folder and the mirror. A logical wipe
  therefore cannot rotate the good copies away.
- It also holds when history exists but none of it is usable (unreadable
  or count-less manifests, or a folder it cannot list), so a gate that
  cannot see never waves a wipe through.
- On the first run after upgrading there are dumps but no manifests yet;
  the newest complete date-stamped dump is then read as the baseline, and
  only a truly empty history rotates without one.
- The warning names the last good dump and the command that rehearses it.
  With no file named, `restore` skips held dumps (the newest one after a
  wipe is the one that shrank) and refuses if every dump is held; naming a
  file overrides that.
- The hold repeats on every run until one passes `-AcceptRowDrop` /
  `--accept-row-drop`, which rotates and makes that dump the new baseline.
- The gate compares each dump with the newest good one, so it is built for
  sudden loss: a slow decline of less than the threshold per backup
  passes.

The manifest is also copied into the daemon, and `/health` reports it as
`last_backup` (`at`, `age_hours`, `rotation`), as it does for
`pseudolife-mcp backup`. The key is absent until the first backup.

[The daily backup](#the-daily-backup) needs no checkout and is the simpler
choice. It does not have the row check above: its old backups go by age alone.
To have the checkout's script run every day instead, for example for its
mirror, change over in this order, so that there is always one job and not two
for good:

1. Register the script's job, as below for your system.
2. Run it once, and see that new files are in `data/backups/` (and on the
   mirror).
3. Switch the built-in job off: `pseudolife-mcp backup --unschedule`. Its
   backups stay in `~/.pseudolife-mcp/backups`. New sessions no longer tell you
   when backups stop; `pseudolife-mcp doctor` still shows the age of the last
   one.

To go back, remove the script's job first, then run
`pseudolife-mcp backup --schedule`. On Windows the script's job is registered
with:

```powershell
ops\install-backup-task.ps1              # daily 03:00
ops\install-backup-task.ps1 -At 02:15
<dir>\ops\install-backup-task.ps1 -ScriptCheckout <dir>   # see below
ops\install-backup-task.ps1 -Uninstall   # remove it
```

The task runs the main checkout's `ops\backup.ps1`, even when installed
from a worktree; the installer warns if that copy predates the row-count
gate. It catches up at the next boot or logon if the machine was off,
waiting up to 10 minutes (`-DockerWaitSeconds`) for Docker to answer
first, and it runs as you, so `PSEUDOLIFE_BACKUP_MIRROR` applies. Each run
is appended to `data\backups\backup-task.log`, headed by the HEAD commit of
the checkout whose `backup.ps1` it ran.

The task runs PowerShell 7 (`pwsh.exe`), registered by its absolute path,
because Task Scheduler does not find a Store install of it by name: the MSI
install's `%ProgramFiles%\PowerShell\7\pwsh.exe` when it exists, otherwise
the first `pwsh` on `PATH` (for a Store install, its per-user alias), or the
`pwsh` running the installer when none is on `PATH`. If the `pwsh` it would
register does not exist, the installer refuses and registers nothing;
install PowerShell 7 (https://aka.ms/powershell). A task whose runs fail
with `0x80070002` (the file was not found), for example after PowerShell 7
moved from the Store install to the MSI one, makes no backup although it
shows Ready. Repair it by running the same checkout's
`ops\install-backup-task.ps1` again, with the same `-At`,
`-DockerWaitSeconds` and `-ScriptCheckout` as before: it replaces the task.

If the main checkout cannot follow master (for example, it holds
uncommitted work), run the backup from a dedicated worktree of master
instead. Create it with `git worktree add --detach <dir> origin/master`
from the main checkout, lock it with `git worktree lock <dir>`, then install
with that worktree's own copy: `<dir>\ops\install-backup-task.ps1
-ScriptCheckout <dir>`. The installer refuses an unlocked worktree, because
worktree cleanup would otherwise delete the script the task runs. It also
refuses a script checkout that would receive the dumps itself, such as a
separate clone running its own installer. Dumps and the log still go to
the main checkout's `data\backups`, where a replica push looks for them;
`restore` from `<dir>` reads its own `data\backups`, so name the files
there with `-BackupFile` (and `-StateArchive`). Move the worktree forward
when you deploy (`git -C <dir> fetch origin master`, then
`git -C <dir> checkout --detach origin/master`); the log shows which commit
each night ran.

On Linux/macOS, a cron entry
that runs `ops/backup.sh` does the same job, but cron starts with a bare
environment: set `PATH` (so it finds `docker`) and any
`PSEUDOLIFE_BACKUP_MIRROR*` variables in the crontab itself.

### Recover documents from an old backup

Before 0.20.0, documents lived in the state archive. Restoring the SQL
dump brings back the notes, but the Rust daemon cannot read that old
ChromaDB store. Even a healthy daemon can return no documents.

When you apply a dump **with its state archive**, the checkout scripts
check for `/data/chromadb/chroma.sqlite3` before starting the daemon.
They warn if the store exists and the bank has no completed
`reference_chroma_import` marker. A completed import leaves the file
behind. If the check itself fails, they say so. Neither warning stops
the restore. A database-only restore skips this check.

Keep the original dump and matching state archive together. If the archive
is missing, find it first. The safety copies made during restore hold
the bank you replaced. They cannot supply the missing documents.

Use the **original pair** in the steps below, even if Rust has already
opened the restored bank. A release update expects a healthy daemon, and
starting Rust can advance the schema past the last version the importer
can open (v59). Do not run the importer against that upgraded bank.

**Make a new pair on a separate machine.** Use a disposable Linux amd64
machine with Docker, a fresh checkout and no other banks, clients or
scheduled jobs. Use only backups you trust. Copy the two files to the
checkout root as `v56.sql.gz` and `v56.tgz` (the example used a 0.19.0
backup). The pinned image is the 0.23.1 Python daemon. Only that daemon
shares the temporary Postgres container's isolated network. Postgres
accepts local connections without a password here. Keep the network
isolated and publish no ports.

Run this as a Bash script from the checkout root. If it exits early, keep
the originals and stop there. The warning on the first restore is expected.
The script waits for the import marker and prints the number of document
chunks before saving the new pair.

```bash
set -euo pipefail
umask 077
unset PSEUDOLIFE_BACKUP_MIRROR PSEUDOLIFE_BACKUP_MIRROR_KEEP
bridge=ghcr.io/pseudogiant-xr/pseudolife-daemon@sha256:1613e1bd0cb563e9119f0444ca97dea659fa143a16931f4c512f4959243fdcc8
pg=$(docker run -d --network none --user 999:999 \
  -e POSTGRES_USER=pseudolife -e POSTGRES_DB=pseudolife_memory \
  -e POSTGRES_HOST_AUTH_METHOD=trust ghcr.io/pseudogiant-xr/pseudolife-pg:18-0.34.0)
sql() { docker exec "$pg" psql -XAt -v ON_ERROR_STOP=1 -U pseudolife -d pseudolife_memory -c "$1"; }
for i in {1..60}; do
  docker exec "$pg" pg_isready -h 127.0.0.1 -U pseudolife -d pseudolife_memory && break
  sleep 1
done
sql 'SELECT 1'
old=$(docker create --network "container:$pg" \
  -e PSEUDOLIFE_MCP_DATABASE_URL=postgresql://pseudolife@127.0.0.1/pseudolife_memory \
  -e PSEUDOLIFE_MCP_HOST=127.0.0.1 -e PSEUDOLIFE_MCP_DATA_DIR=/data "$bridge")
ops/restore.sh --apply --no-start --container "$pg" --daemon-container "$old" \
  --backup-file v56.sql.gz --state-archive v56.tgz
schema=$(sql "SELECT value FROM meta WHERE key='schema_version'")
[[ $schema =~ ^[0-9]+$ && $schema -le 59 ]]
docker start "$old"
check="SELECT value::jsonb->>'status' FROM meta WHERE key='reference_chroma_import'"
for i in {1..120}; do
  if [ "$(sql "$check")" = done ]; then break; fi
  sleep 2
done
[ "$(sql "$check")" = done ]
sql 'SELECT count(*) FROM reference_chunks'
docker stop -t 60 "$old"
mkdir recovered
docker exec "$pg" pg_dump -U pseudolife -d pseudolife_memory -Z9 > recovered/bank.sql.gz
docker run --rm --network none --volumes-from "$old:ro" --entrypoint tar \
  "$bridge" czf - -C /data . > recovered/state.tgz
gzip -t recovered/bank.sql.gz recovered/state.tgz
tar tzf recovered/state.tgz >/dev/null
```

Check that the count makes sense for your documents. Keep the temporary
machine isolated until you have verified the result, then retire it.

**Restore on a fresh target.** A restore replaces the bank. Save any notes
written since the original backup separately. These steps do not merge
later edits. Transfer the `recovered` directory securely to the root of a
checkout with an empty Docker installation of the bank, its Postgres
container up and its daemon container created but stopped. Keep clients
disconnected. If you use agent mailboxes, follow the
[offline recovery procedure](coordination-recovery.md#restore-procedure)
around this restore and finish it before starting the daemon.

```bash
ops/restore.sh --apply --no-start --backup-file recovered/bank.sql.gz --state-archive recovered/state.tgz
```

After checking the restored configuration and completing any mailbox
recovery, run `docker start pseudolife-mcp-daemon`. Use `document_search`
to find a document you remember before switching clients over. Keep both
backup pairs until you have checked the result.

### Move a lite bank to Docker

The lite tier is retired: the installer refuses a machine that still holds
a lite bank, and the native client does not open one but points here
([The native client](#the-native-client)). Run these steps with the pip
release (`pseudolife-mcp` 0.23.x), which still opens a lite bank and is the
last release whose full test suite ran on one. If the machine does not have
it, install it into its own virtualenv with Python 3.10 or newer, so it
replaces nothing, and run step 2 with that environment's `pseudolife-mcp`
(`<venv>/bin/pseudolife-mcp`, or `<venv>\Scripts\pseudolife-mcp` on
Windows):

```bash
python -m venv "<venv>"
"<venv>/bin/python" -m pip install "pseudolife-mcp[lite]==0.23.1"
```

```powershell
python -m venv '<venv>'
& '<venv>\Scripts\python.exe' -m pip install 'pseudolife-mcp[lite]==0.23.1'
```

**Documents from `document_ingest`** are in the bank since release 0.20.0;
before that they lay in files beside it, which the Rust daemon does not read. If
no release from 0.20.0 to 0.23.x has opened this bank yet, let the 0.23.x
release open it once before step 1. Close your coding clients and stop the lite
daemon first, then start that release's own daemon by its path, on this bank:

```bash
env -u PSEUDOLIFE_MCP_DATABASE_URL PSEUDOLIFE_MCP_DATA_DIR="<lite-data-dir>" \
  "<venv>/bin/pseudolife-mcp" serve
```

```powershell
# in a PowerShell window of its own, which you close afterwards
Remove-Item Env:PSEUDOLIFE_MCP_DATABASE_URL -ErrorAction SilentlyContinue
$env:PSEUDOLIFE_MCP_DATA_DIR = '<lite-data-dir>'
& '<venv>\Scripts\pseudolife-mcp.exe' serve
```

When `http://127.0.0.1:8765/health` answers with the 0.23.x `version`, open one
client and check that `document_search` finds one of your documents, then go on
with step 1.
The start copies the documents into the bank, and the backup then carries them.
Without it they stay behind, and `pseudolife-mcp update` later refuses the
moved bank.

An initialized lite bank is deliberately refused by the Docker installer. A
backup alone does not clear that guard: preserve the stopped cluster before
creating the Docker destination, then restore both backup artifacts explicitly.
Use the exact data directory named by preflight; do not substitute another bank.

1. Close coding clients and their shims so they cannot wake lite again. Stop
   the lite daemon gracefully: press **Ctrl-C once** in its foreground terminal
   and wait for exit, or stop its own registered service/task. For an unmanaged
   background launch, use the PID and start time recorded when launching it and
   verify ownership before stopping it. Do not kill processes by name. Confirm
   that TCP `127.0.0.1:8765` is free before continuing. There is no `stop` CLI
   mode; do not invent one.

2. Back up the stopped bank to a **new empty directory outside** the lite data
   directory. Clear an inherited `PSEUDOLIFE_MCP_DATABASE_URL` for this command
   so it cannot select a different server. The backup can temporarily start an
   existing embedded cluster; it never initializes a new one. Keep the exact
   database dump and state archive paths printed by the command. Run the
   0.23.x release's own `pseudolife-mcp` by its path, as below: a bare
   `pseudolife-mcp` may be the native client, which refuses a lite bank. If
   the machine's own pip install is 0.23.x, its `pseudolife-mcp` path works
   in place of the virtualenv's.

   ```bash
   env -u PSEUDOLIFE_MCP_DATABASE_URL "<venv>/bin/pseudolife-mcp" backup \
     --data-dir "<lite-data-dir>" --out "<new-backup-dir>"
   ```

   ```powershell
   $migrationOldDsn = $env:PSEUDOLIFE_MCP_DATABASE_URL
   try {
       Remove-Item Env:PSEUDOLIFE_MCP_DATABASE_URL -ErrorAction SilentlyContinue
       & '<venv>\Scripts\pseudolife-mcp.exe' backup --data-dir '<lite-data-dir>' --out '<new-backup-dir>'
       if ($LASTEXITCODE -ne 0) { throw 'Lite backup failed; do not continue.' }
   } finally {
       $env:PSEUDOLIFE_MCP_DATABASE_URL = $migrationOldDsn
   }
   ```

3. Verify that both artifacts are nonempty and that the embedded Postgres is
   stopped. A backup that **attaches** to an already-running instance leaves it
   running. Use the matching bundled `pg_ctl` (beside its `pg_dump`) with
   `pg_ctl -D "<lite-data-dir>/embedded_pg" status`: **exit code 3** means no
   server is running. If it reports a running server, first verify that it is
   this bank's instance, then use the same `pg_ctl -D ... stop -m fast` and
   repeat `status`. Do not rely on a stale `postmaster.pid` alone, and do not
   move files while their Postgres is running.

4. Preserve **only** the stopped `embedded_pg/` directory at a new sibling
   outside the data directory. Keep `embedded_pg.secret` and the rest of the
   old data directory. In particular, do not move `runtimes/`, `bin/` or
   `native/`: they can hold installed software still in use. The old
   `embedded_pg/PG_VERSION` path must be absent afterwards. Never overwrite a
   previous preserved cluster, and **never delete** it to satisfy preflight.

   ```bash
   lite_data_dir="<absolute-lite-data-dir>"
   preserved_pg="${lite_data_dir}.lite-pg-before-docker"
   test ! -e "$preserved_pg" || { echo 'Preserved destination exists; stop.'; exit 1; }
   mv -- "$lite_data_dir/embedded_pg" "$preserved_pg"
   ```

   ```powershell
   $liteDataDir = (Resolve-Path -LiteralPath '<absolute-lite-data-dir>').Path
   $clusterDir = (Resolve-Path -LiteralPath (Join-Path $liteDataDir 'embedded_pg')).Path
   $preservedPg = "$liteDataDir.lite-pg-before-docker"
   if ($clusterDir -ne (Join-Path $liteDataDir 'embedded_pg')) { throw 'Unexpected cluster source; stop.' }
   if (Test-Path -LiteralPath $preservedPg) { throw 'Preserved destination exists; stop.' }
   Move-Item -LiteralPath $clusterDir -Destination $preservedPg
   ```

5. Install Docker from the checkout with `ops/install.sh --yes` or
   `ops\install.ps1 -Yes`, adding explicit client/extractor flags when desired.
   Let its health check finish before restoring. Do not add new memories to
   this fresh destination: restore replaces it. The installers wire Docker
   clients with the no-spawn guard so they cannot recreate the old lite bank.

6. Restore the **named pair** into the new Docker containers. Rehearse the
   dump first, then explicitly apply it together with its matching state tar;
   do not use the default picker for the differently named lite artifacts.

   ```bash
   ops/restore.sh --backup-file "<pseudolife_lite_memory-timestamp.sql.gz>"
   ops/restore.sh --apply --backup-file "<pseudolife_lite_memory-timestamp.sql.gz>" \
     --state-archive "<pseudolife_lite_state-timestamp.tar.gz>"
   ```

   ```powershell
   ops\restore.ps1 -BackupFile '<pseudolife_lite_memory-timestamp.sql.gz>'
   ops\restore.ps1 -Apply -BackupFile '<pseudolife_lite_memory-timestamp.sql.gz>' `
     -StateArchive '<pseudolife_lite_state-timestamp.tar.gz>'
   ```

7. Verify Docker health with `pseudolife-mcp doctor`, check the expected bank
   counts and a known memory in the Console, and exercise recall from a wired
   client. Keep the preserved cluster, its secret, the old state and both
   backup artifacts **until** the Docker bank and clients are **verified**.
   Keep the installer checkout and its `ops/.env` as well.

### Logical export / import

Beside the physical backups, `pseudolife-mcp export` writes the bank as a
portable ZIP: one JSONL file per table plus a manifest (schema version,
embedding dimension, per-table counts). It reads from a single read-only
snapshot, so it is safe to run against a live daemon. The snapshot stays
open for the duration, which delays autovacuum on busy tables, so prefer a
quiet moment for a very large bank.

Unlike a `pg_dump`, the artifact is deployment-tier- and
Postgres-version-independent, human-readable, and loads additively across
schema versions: an export from an older build imports into a newer one,
with new columns taking their DDL defaults. Embeddings travel verbatim
(the manifest pins their dimension), so neither command needs the
embedding model.

`pseudolife-mcp import <archive.zip>` loads an export into a **fresh,
empty bank** in one transaction. It refuses:

- a non-empty bank;
- while any other connection holds the database. Stop what holds it first.
  Only if this is the bank of this computer's Docker daemon, that is
  `docker stop pseudolife-mcp-daemon`, and after the import, also after a
  failed one, `docker start pseudolife-mcp-daemon`. `--force` overrides for
  connections you know are inert;
- an export whose format version or embedding dimension it cannot honor.

Operational telemetry (retrieval/read logs, the client-session record, the
dream-run journal), agent instance credentials, coordination mail and the
board's audit log deliberately stay behind, and the manifest lists exactly
which tables were excluded. Ingested `document_ingest` documents live in
the bank's `reference_chunks` table (since schema v57), so the export
carries them.

After an import, new notes are numbered after every note that the imported
lessons, facts, dated events and retired records name as a source, including
notes that no longer exist, so a new note never takes a number that one of them
still names.

Both commands need `PSEUDOLIFE_MCP_DATABASE_URL` (for the Docker tier that
is `postgresql://pseudolife:<POSTGRES_PASSWORD from
ops/.env>@127.0.0.1:5433/pseudolife_memory`); without it they refuse and
print that DSN. They never initialize a bank: importing is how a fresh bank
gets *filled*, but creating one is the daemon's job. A retired lite bank is
refused with a pointer to
[Move a lite bank to Docker](#move-a-lite-bank-to-docker).

## Updating: `pseudolife-mcp update`

The installed shim carries the update: the native client's own updater,
or on a machine still on the Python client the frozen Python updater
that client shipped ([The native client](#the-native-client)). It needs no
checkout.

`ops/update.ps1` and `ops/update.sh` are thin wrappers for a checkout that
always run the installed native client's
`pseudolife-mcp update --checkout <repo>`:

- Without a native client that runs checkout deploys they refuse (exit 1),
  naming the installer, and change nothing.
- `--native` (`-Native`) and `PSEUDOLIFE_NATIVE_UPDATE` change nothing now.
- `--python-runtime`, which asked for the Python updater, is refused
  (exit 2) before anything runs.

Releases are published on GitHub only, where the native updater finds
them; PyPI and the MCP Registry stay at 0.27.0, the last wheel.

**An install from 0.15.0 or earlier** has no such command (that shim
answers "unknown mode", and that daemon never checks for a release, so
nothing announces it). What such a machine does instead depends on what it
runs: [An install from 0.15.0 or earlier](older-installs.md#an-install-from-0150-or-earlier).

The installers make
`pseudolife-mcp` typed in a terminal reach the shim launcher
([Where the shim lives](#where-the-shim-lives-side-by-side-runtimes-behind-one-launcher));
in a terminal opened before that, or when `~/.local/bin` is not on `PATH`,
run the launcher by the full path the installer and the session notices
print.

**On a client machine** the update installs the release that the bank's
daemon runs, so update the daemon first. It asks that daemon on `/health`,
without a credential, and needs its address:

```bash
pseudolife-mcp update --daemon-url https://bank.example.com
```

- `PSEUDOLIFE_MCP_DAEMON_URL` in the environment does the same as the option,
  which wins over it.
- With neither, `pseudolife-mcp update --clients-only` can read the address
  that is saved for Codex, in the private `pseudolife/connection.json` in the
  selected Codex home. A plain `pseudolife-mcp update` does not read it: it
  asks `http://127.0.0.1:8765`, and stops when no daemon answers there.
- A local daemon container, even a stopped one, keeps the Docker update path.
  Docker with only other containers does not. If Docker is installed but
  unavailable, only a remote connection can take the client path.
- A server that answers at a loopback address such as `127.0.0.1` while the
  Docker in use has no container of it is in another Docker, or on another
  computer behind a tunnel. The update then updates the apps and says in one
  line that it did not update that server, and how to do so. If your apps reach
  your own server by this computer's network address instead, the update does
  not say it.

**An older client may need one of these once**, after the bank has the new
release:

- One such as 0.29.0 does not read the saved address: give it
  `--daemon-url`, also with `--clients-only`.
- 0.33.0 and earlier stop with `docker is installed but did not answer` where
  Docker runs but holds no Pseudolife daemon. The command above, with an
  address that is not loopback, goes on. If the bank is reached through a
  tunnel at `127.0.0.1` or `localhost`, set `PSEUDOLIFE_DOCKER` to `none` for
  that run, and add `--daemon-url` when the tunnel is not at
  `http://127.0.0.1:8765`.

If Codex refresh is deferred, run the printed command in a terminal to answer
the hook approval question.

| command | what it does |
|---|---|
| `pseudolife-mcp update` | On a Docker host, the native updater discovers the latest ready GitHub release and the Python updater discovers the latest release on PyPI. Update backs up the bank, tags the previous image `…-pre-update-<stamp>` for rollback, recreates the daemon, checks `/health`, and then updates clients. Before the daemon it brings the managed PostgreSQL container in line with the release's definition when it differs, as [Docker runtime account](#docker-runtime-account) describes. See [Daemon engine](install-and-move.md#daemon-engine) for engine selection and [The native client](#the-native-client) for the client it selects. A pip or pipx install finds nothing newer than 0.27.0, the last wheel: rerun the installer to move it to the native client, and move a lite bank to Docker ([Move a lite bank to Docker](#move-a-lite-bank-to-docker)). |
| `pseudolife-mcp update --tag <version>` | Use the specified published release and bypass latest-release discovery. |
| `pseudolife-mcp update --check` | Report only. Exit 0 when a newer release exists, 3 when there is no newer eligible release, or 2 when the check fails. |
| `--clients-only` / `--daemon-only` | one half: the shim runtime + plugin cache + Codex step, or the daemon (with the one move of the local extractor's model, [how](dreaming.md)); the steps after a newly installed shim runtime run in that runtime ([below](#the-client-steps-after-a-new-shim-runtime)). On a client-only machine (run from a shim runtime, no daemon container here) plain `update` and `--clients-only` both move the clients to the daemon's release; a silent or unversioned endpoint is refused, and `--daemon-only` is refused naming the daemon's host |
| `--engine rust` / `--engine python` | Docker tier: select the daemon engine on the same bank, `/data` volume, port and bearer settings. In release mode only `--engine rust` is taken: the Python daemon is retired, so a release update keeps or moves a host to Rust and refuses `--engine python`. `--engine rust` needs a release that publishes the Rust image and refuses, before the backup, a configuration the Rust daemon does not support. A checkout deploy (`--checkout <repo>`) records the choice, but `--engine python` needs a checkout that can still build the Python daemon (one from before 30 November 2026, when `ops/Dockerfile.daemon` was deleted); a current checkout refuses it before the backup, naming `--engine rust --checkout <repo>` ([below](#checkout-deploys-on-a-python-daemon-host)). An explicit engine change moves only the daemon, never the clients: run `pseudolife-mcp update --clients-only` afterwards if the clients are behind. Details: [Daemon engine](install-and-move.md) |
| `--reinstall` | recreate the daemon at the version it already runs, and install the shim runtime again when the current one is already that release (without it the shim step reports `current`); with `--clients-only`, install the release even over a checkout-built shim runtime of the same version |
| `--allow-downgrade` | with `--tag`, allow a release older than the one the daemon runs (refused otherwise: the bank's schema may be newer than that release knows) |
| `--env-file <path>` | the compose env file, when the one the container was created with is gone (without it the recreate would reset the Postgres password, the volume names and the bearer, so it stops instead) |
| `--allow-auth-change` | explicit attended bearer handover only, with the required options [below](#changing-daemon-bearer-settings); ordinary and scheduled updates preserve the guard |
| `--no-backup`, `--rollback-tag`, `--keep-rollbacks`, `--force-rollback-tag`, `--health-retries`, `--health-delay-ms`, `--no-cache-prune`, `--json` | the checkout deploy's knobs, same meaning; the Python updater keeps every rollback tag (it cannot prove which project an older tag belongs to) and says it skipped retention, even with `--keep-rollbacks 0` |

Until maintainer passkeys are set up on a daemon that requires a bearer, a
Docker-tier update (release or checkout, not `--clients-only`) ends with
one line naming `pseudolife-mcp maintainer setup`; at a terminal it offers
to run it, default no (see
[Maintainer messages and roles from the Console](#maintainer-messages-and-roles-from-the-console)).
A checkout deploy also creates the test suite's own Postgres login when it
is missing (see
[The test suite's Postgres login](#the-test-suites-postgres-login-pseudolife-mcp-test-login));
a release update never does.

The updater refuses:

- when it cannot read its release source (GitHub for native, PyPI for
  Python) and you supplied no `--tag`;
- a downgrade without `--allow-downgrade`;
- Docker installed but not answering (Docker Desktop stopped is not "no
  daemon container", so the run is never taken for a client-only update);
- on a pip install (the frozen Python updater), an editable checkout;
- with `--clients-only`, a release whose version equals a current shim
  runtime built from a checkout. A checkout-built daemon still reports the
  last release's version, and the launcher starts the newest runtime, so
  the release build would replace the checkout's code; the refusal names
  the checkout command.

On Windows the frozen Python updater prints a pip install's own upgrade
command rather than running it, since pip cannot replace the running
console script, and pipx's `install --force` likewise, since it deletes
the environment the command runs from.

A silent endpoint or one without a release version on `/health` needs the
running daemon's address:

```bash
pseudolife-mcp update --daemon-url https://memory.example.com
```

On the Docker host, a health-check failure also prints the loopback URL
discovered from the daemon's published port when available; retry with
that `--daemon-url` instead of a stale client or proxy URL.

Checkout mode refuses a running daemon from a different Compose project;
use `pseudolife-mcp update` in release mode for that running project. If
`ops/.env` is missing, restore it from the original install's environment,
then retry `pseudolife-mcp update --checkout <repo>`. Copying `.env.example`
would replace the original password, bearer and volume settings with
defaults and is deliberately refused.

**The Compose files.** Every release update downloads the release's
Compose bundle, checks it against the release's `SHA256SUMS` and writes it
under `%LOCALAPPDATA%\pseudolife-mcp\compose\<version>\` on Windows or
`~/.local/share/pseudolife-mcp/compose/<version>/` elsewhere. Its files
replace the packaged copies among the files the running daemon container
was created with (its `com.docker.compose.project.*` labels); any other
labelled file, such as a stack manager's own `docker-compose.yml` or an
override, is kept in label order. When the compose files are gone AND no
env file was found beside them, the update stops unless `--env-file` names
one: the bundled compose files without the env would reset the Postgres
password, the volume names and the bearer.

**The backup.** The backup is the checkout's `ops/backup.*` when the
compose project's working directory is still a checkout (that one keeps
the row-count gate and the mirror), else the built-in one:

- a `pg_dump -Z9` inside the Postgres container, copied out and checked
  for the dump's closing marker (a killed dump is a valid gzip of a
  truncated file, so a missing marker stops the update with the `.part`
  artifact kept);
- plus a tar of the daemon's `/data`;
- both under `~/.pseudolife-mcp/backups` in the checkout scripts' file
  names. Restore them with
  `pseudolife-mcp restore --backup-file <dump> --state-archive <state.tgz>`
  or the checkout's `ops/restore.*`.

The built-in backup keeps no manifest, row-count gate or mirror, and
rotates only its own files older than seven days, always keeping the
newest three of each kind. The built-in dump runs for at most 3500 seconds
inside the Postgres container, and the `docker exec` that runs it for at
most 3600 seconds on the host; a dump that runs past its limit stops the
update with a message naming that limit, and nothing is deployed. The
checkout's `ops/backup.*` gets 3600 seconds, and a timeout there reports
only that the backup failed.

**The rollback.** The rollback is the running image, tagged by id under
its own repository (`pseudolife-daemon-rust` on a Rust host,
`pseudolife-daemon` on one still on the Python daemon) with a
`<version>-pre-update-…` tag, and the update prints the
`docker compose … up -d --no-deps pseudolife-daemon` command that
redeploys it. A daemon that comes back healthy at a version other than the
one pulled fails the update with that rollback and moves no client.
PostgreSQL's image gets such a tag when the update recreates its container.
Of both, the newest `--keep-rollbacks` (default 2) stay
([what is removed](../runbooks/docker-disk-retention.md)).

When the release also raised the bank's schema, the older server refuses the
bank. Going back then takes two steps, in this order:

1. Run the commands that the update printed under `Rolled-back deploy if ever
   needed:`. The update prints them once, so keep that text. The older server
   starts and waits, because the bank is still at the newer schema.
2. Run `pseudolife-mcp restore --backup-file <dump> --state-archive
   <state.tgz>` with the two files of the update's own backup.

The restore alone is not enough: it starts the newer server again, and that
server raises the restored bank's schema once more.
`pseudolife-mcp update --tag <version> --allow-downgrade` refuses such a bank
and changes nothing. What was stored after the update is then only in the
safety backup that the restore makes.

**An interrupted update.** If a release update is cut short (Ctrl+C, a
closed window, a power cut), or its new server fails the health check, run
`pseudolife-mcp update` again. Before it replaces a container, the update
writes a note to `~/.pseudolife-mcp/update-engine/`, and the next run reads
that note first:

- the previous server was not replaced yet: it runs again, and the update
  starts over with a fresh backup;
- the new server is in place: the run starts it if it is down, checks it as
  the interrupted run would have, and finishes the update;
- only this computer's apps were left, or their step failed: it updates them;
- the new server stays unhealthy: the run stops and prints the commands that
  bring the previous one back. The note stays, so a later run checks again.

Once the update is finished, that run also sets up [the daily
backup](#the-daily-backup).

An update that 0.35.0 or an older release started has no such note. When the
next `pseudolife-mcp update` refuses after such an update was cut short, move
your checkout to the new release (`git fetch --tags`, then
`git checkout v<version>`) and run its installer.

This never touches the bank's volumes or the backup, and it leaves a server
alone that you rolled back by hand or that the installer replaced meanwhile.
It asks the server inside its own container, so it works with a server behind
a proxy and with a Docker on another computer. A scheduled run does this repair
only as far as no running server has to be stopped for it: it starts one that
is down and goes on from there, and otherwise it leaves the repair to
`pseudolife-mcp update` and says so on the board and in its log.
`pseudolife-mcp update --check` and
`pseudolife-mcp doctor` say when an unfinished update waits. If you switched
Docker to another context since, switch it back first: the note belongs to the
Docker engine the update ran on. A Docker that does not say which engine it is
(a proxy that refuses `docker info`) gets no note, and the update says so.

**Other details:**

- Release mode builds nothing, so it prunes no build cache.
- `PSEUDOLIFE_DOCKER` names the docker command (the tests use it);
  `PSEUDOLIFE_MCP_DAEMON_URL` or `--daemon-url` names the daemon.
- Release mode moves no manual Codex hook copy (a checkout's client step
  refreshes those). It pins Codex's PseudoLife marketplace to the release
  its shim step installed (`ref = "vX.Y.Z"`), which moves Codex's plugin
  copy to that release, and leaves a branch, fork or local marketplace you
  set alone ([the pin](providers.md#plugin-hooks-what-an-update-refreshes)).
  Checkout mode never moves the ref. It prints approval steps only when
  Codex would ask again, and the check compares Codex's installed copy with
  the daemon just deployed, never with a checkout at some other commit.

### What a release update does

On a Docker host, an attended `pseudolife-mcp update`:

1. pulls the release's daemon image and, once per release, its PostgreSQL
   image (each release names its own `pseudolife-pg:18-<version>`). If that
   image's OS release, C or ICU library or PostgreSQL major version differs
   from the running server's, PostgreSQL keeps its container, with one line
   that says why, and the daemon update goes on;
2. checks that the new daemon supports this bank's configuration, and
   downloads its models;
3. backs the bank up: with the checkout's backup script into
   `<checkout>/data/backups` when the Compose project still has a checkout,
   else with its own `pg_dump` and a tar of the state volume into
   `~/.pseudolife-mcp/backups`;
4. tags the running images for rollback;
5. recreates PostgreSQL on the release's image, when step 1 pulled one, and
   waits until it is healthy on the same cluster (a failure restores the
   previous container and stops), then recreates the daemon container,
   each with `--no-deps`, from the Compose files they were created with (or
   the release's Compose bundle when the checkout is gone);
6. waits for `/health` at the new version;
7. installs the release as a new client runtime beside the running one, and
   restarts a registered extractor shim onto it;
8. refreshes the plugin cache and handles the Codex hook step. The hooks
   that the installer wrote into the Codex home keep their approval
   ([the launcher, and its three exceptions](providers.md#manual-copy-the-launcher)).
   Where Codex runs the hooks from its PseudoLife plugin instead: if you
   said yes to Codex hook trust, the update approves again each hook that
   you had approved and that the release did not change; for a new or
   changed hook, and without your yes, it prints the step: approve them
   in Codex's `/hooks`
   ([the conditions](providers.md#plugin-hooks-what-an-update-refreshes));
9. starts [the container that keeps the bank's volumes](#the-bank-survives-a-clean-up-of-docker),
   if it is not there;
10. sets up [the daily backup](#the-daily-backup) when this bank has none, in
    one line that names the command to switch it off. Where it is in place, or
    something else already does it, or you switched it off, the update changes
    nothing and says so. If it cannot be set up, the update still succeeds and
    names the command to try again.

Update and restore each need at least 8 GiB free on the filesystems
their preflight checks (a backup alone needs
[less](#docker-banks-without-a-checkout)); a refusal for low space leaves the bank unchanged.

A host whose daemon was last deployed from a checkout keeps updating from
that checkout: plain `pseudolife-mcp update` redeploys the checkout, and
`--tag`, `--reinstall`, `--allow-downgrade` and `--env-file` are refused
there.

### Update from a checkout

After a `git pull` on a branch, or a local code change, redeploy the
**daemon only**, without touching PostgreSQL. The local extractor is left alone
too, except once: an update moves the model out of an image that a release up
to 0.35.0 built ([how](dreaming.md)). (A checkout of a release tag updates with
`pseudolife-mcp update`.)

```powershell
.\ops\update.ps1        # Windows
```
```bash
./ops/update.sh         # Linux / macOS
```

The deploy:

1. tags the running image for rollback;
2. builds the new daemon while the old one keeps serving, and downloads
   its models if they are missing;
3. backs the bank up (`pg_dump` and a tar of the state volume, into
   `<checkout>/data/backups`);
4. recreates **only** the daemon;
5. waits for `/health`.

It never runs `down -v`. The build cache is pruned after every healthy
deploy; [Docker disk retention](../runbooks/docker-disk-retention.md) has
the weekly scheduled task and the manual `.vhdx` compact.

> [!CAUTION]
> Never run `docker system prune --volumes` or `docker volume prune -a`,
> which delete volumes that no container uses.

**A committed tree.** The image records the commit it was built from, and
`/health` reports it as `build` (`git_sha`, `dirty`, `built_at`, and
`source`: `checkout` or `release`). So the script refuses a tree with
uncommitted or untracked files, and lists them. It also refuses a tree that
git cannot describe (no git, not a clone, or git's `safe.directory`
refusal, which it quotes). Commit or clean up first, or pass `-AllowDirty`
/ `--allow-dirty` to deploy the tree as it is: stamped `dirty: true`, or
`unknown` when git cannot describe it. Each deploy builds a new image, so
the daemon container is recreated even when the commit has not changed.

**Everything at once.** The daemon is one of three installs. The client
that your agents start and the Claude Code plugin are separate and do not
move with it. `-All` / `--all` moves them in the same run, after the daemon
is healthy:

```powershell
.\ops\update.ps1 -All   # Windows
```
```bash
./ops/update.sh --all   # Linux / macOS
```

No session has to be closed for the client step
([runtimes and the launcher](#where-the-shim-lives-side-by-side-runtimes-behind-one-launcher)).
The step:

1. builds the checkout's client with `cargo` and installs it as a new
   runtime beside the old one;
2. moves any registration that still names a runtime, pipx or virtualenv
   path to the launcher in place (Claude Code, Codex, Claude Desktop and
   Gemini CLI). The previous file is kept beside it, in
   `.client-native-backup-<id>/previous`;
3. removes older runtimes once no process runs from them and no
   registration names them;
4. refreshes the plugin cache when its bytes differ from the marketplace
   clone (`claude plugin update` installs the new copy beside the one that
   running sessions use; nothing is uninstalled);
5. refreshes Codex's manual hook copy from the checkout and says when an
   approval is due (changed handlers need your approval in Codex's
   `/hooks`);
6. ends with a list of what moved and which agents need a restart. A
   client-side step that fails is reported and the run exits 5; the
   deployed daemon stays.

Sessions already running keep the runtime they started with; the next
session start uses the new one. Custom registrations are preserved and
named.

`pseudolife-mcp update --clients-only` moves the clients alone to the
newest release (on a client-only machine, to the daemon's release). An
unreleased change to the plugin or the client takes `-All` / `--all`.

### Checkout deploys on a Python daemon host

The checkout no longer builds the Python daemon image (`ops/Dockerfile.daemon`
was deleted on 30 November 2026). On a host still running the Python daemon,
`pseudolife-mcp update --checkout <repo>` and `--engine python --checkout
<repo>` therefore refuse when the checkout cannot build it, before any
backup, rollback tag or build, and name the Rust daemon instead:
`pseudolife-mcp update --engine rust --checkout <repo>`. A bank below schema
v57, or with pending legacy imports, cannot move to Rust from a checkout: run
release-mode `pseudolife-mcp update` first, which imports it through the
archived 0.23.1 image. An older checkout that still has the Python build
deploys as before.

### A newer release runs its own update

From 0.26.0, a release-mode `pseudolife-mcp update` on a Docker host first
checks whether the target release is newer than the updater running the
command. If it is, the newer release's own updater runs the whole update,
daemon step included. So one run applies that release's update rules,
including changes to how the daemon itself is updated. This covers plain,
`--daemon-only` and `--unattended` runs. Before any backup or daemon step,
the update:

1. downloads the target's client for this platform;
2. checks it against the release's `SHA256SUMS`;
3. writes it to a private folder beside the shim runtimes (`.staged/`
   under the runtimes folder), which is not a runtime;
4. runs it with the same arguments and `--tag <target>`, under the update
   lock the first updater holds.

The output says so:

```text
release <target> is newer than this updater (<version>): its own updater, fetched and checked against the release's SHA256SUMS, runs this update
```

The newer updater prints its own steps, asks any question an attended run
asks, and installs itself as the shim runtime in its own client step. Its
result is the run's: its exit code, its `--json` report (with the first
updater's line first) and the `--result-file` the first updater writes from
it. The first updater changes nothing after it, and its folder under
`.staged/` is removed when the run ends. The newer updater keeps the
update lock even if the first one is killed, so no second update starts
while it runs; on Windows the newer updater ends with the first one.

When the target's client cannot be downloaded, checked or started, or
predates this hand-off, the run says why in one line and continues on its
own code, as before:

```text
could not fetch release <target>'s client to run this update with its own code (<why>); this update continues with <version>'s code
```

There is no hand-off:

- to the release already running, or on a downgrade;
- for `--clients-only`, `--check`, `--schedule` or `--unschedule`;
- for a checkout deploy or a host that selected a checkout engine;
- while a legacy import waits to be resumed;
- on a client-only machine, whose update the client steps' own hand-off
  (next section) already gives to the new release;
- for an `--unattended` run whose daemon already runs the target or newer,
  or whose daemon has `updates.unattended_daemon` off. That run has no
  daemon step to hand over, and a daemon-only host would otherwise fetch
  the client every night just to report nothing to do.

A signal sent to the first updater's process alone (`kill <pid>`) is passed
on to the newer one. Ctrl-C at the terminal already reaches both, so it is
not passed on twice.

### The client steps after a new shim runtime

A release-mode client update (`--clients-only`, or the client half of a
plain `update`) installs (or finds) the target shim runtime first. When
that runtime is a different release from the updater running the command,
the updater hands the remaining client steps (plugin cache, Codex hooks)
to the new runtime, so one run applies the new release's own client-step
changes. The output names the hand-off:

```text
the client steps after the shim continue in runtime <runtime> (<version>), the release just installed
```

The new runtime then prints its own ladder and Codex steps, under the
update lock the first updater holds, and its result is the run's: a
`--clients-only` run, or one on a client-only machine, exits with its code,
and after a daemon deploy a failed hand-off exits 5. A new runtime that
cannot start fails the client step (exit 5) with the cause and a
`--reinstall` retry command; the older code never runs those steps in its
place.

There is no hand-off for a checkout deploy, which already runs the
checkout's code, when the shim step manages no registration, or when the
installed runtime is the release already running (as with `--reinstall` of
the current release). Nor is there one
when the target release predates the hand-off, which today includes every
downgrade and a client machine following an older daemon; this run's own
code then finishes, as before, and says so:

```text
runtime <runtime> (<version>) predates the client hand-off, so this run's own code (<version>) finishes the client steps
```

The hand-off runs in the release being *replaced*. An update from 0.22.0
or earlier therefore still runs the client steps with the old code: run
`pseudolife-mcp update --clients-only` a second time to apply the new
release's client-step changes. The native updater hands off the same way
as the Python one, so a single native update run applies the new
release's client steps.

The same holds for the whole update. An updater older than 0.26.0 has no
full hand-off, so it runs its own daemon step. On such a host,
`pseudolife-mcp update --clients-only && pseudolife-mcp update` reaches
the release's own daemon rules: the first command moves the client to the
release, and the second runs that release's updater, which does the whole
update in one run.

### Extractor shims after a new runtime

A running extractor shim keeps the code it started with. After the client
steps install a new shim runtime, `update` (release or checkout mode, a
plain run or `--clients-only`) restarts each extractor autostart that
`pseudolife-mcp extractor-shim install-autostart` registered on the stable
launcher (the systemd user units `pseudolife-sonnet-shim.service` and
`pseudolife-codex-shim.service`, the scheduled tasks "Pseudolife Claude
Shim" and "Pseudolife Codex Shim"), through that unit or task, and checks
that the restarted shim answers. A host whose only registration is such an
autostart gets the new runtime too, whenever this release's client step
runs. On a host with the Docker tier, a release-mode update from 0.28.0
hands the whole run to the release it installs, so its first update
restarts the shim. A client-only host whose `pseudolife-mcp` is 0.28.0 or
older runs that old client step, which installs a runtime only for an MCP
registration and has no restart, so a host whose only registration is an
extractor autostart keeps its running shim until its `pseudolife-mcp`
runs this release's client step. One line per shim says what happened:

```text
codex: restarted extractor shim 'pseudolife-codex-shim.service' on runtime 0.28.1; it answers on 127.0.0.1:8798 (pid 4242)
codex: extractor shim 'pseudolife-codex-shim.service' already runs runtime 0.28.1
codex: extractor shim 'pseudolife-codex-shim.service' is not running, so it was left alone; its next start runs runtime 0.28.1
```

Only a shim the registration itself runs is stopped (on Linux, a process in
the unit's own cgroup; on Windows, a process Task Scheduler records as the
task's running instance, and the processes it started), and only when it
runs an older runtime than the launcher now starts; a call it was serving
fails, and the extractor's next pull retries it. These are left alone, each
with a line that says why and what to run, and `update` still succeeds:

- a shim with the same settings that the registration did not start (run
  by hand, or left running when its task was stopped): it is never stopped,
  and the line names its pid (the process listening on the shim's port
  when there is one), because the registration cannot start while that
  shim holds the port;
- a disabled task or a masked unit whose shim runs an older runtime: it
  cannot start again, so its shim keeps running and the line says it is
  disabled;
- a registration that runs a numbered runtime directly whose task only an
  elevated PowerShell may change: the line names the
  `install-autostart ... --native-exe <launcher>` command to run from one.
  Until then the task keeps launching that numbered runtime, which `update`
  keeps (do not remove it) and which keeps its logon trigger, so the shim
  stays on that version. To follow releases, run the printed command once as
  the same user in a PowerShell opened with Run as administrator, with the
  original provider, settings path, repo and receipt arguments and
  `--task-logon-type S4U` if the task uses it; both executable paths must be
  the launcher. If the line says the runtime is no longer installed, the task
  cannot start until that command runs; a disabled task does not fire, and a
  custom-named task is outside this move.

A registration that runs a numbered runtime directly (a hand
`install-autostart` without `--native-exe` by an earlier release, which
registered the runtime it ran from) is moved onto the launcher first. Only the program it starts changes
(the unit's `ExecStart` program, or the program the task's wrapper starts),
with the same name, arguments, settings file, trigger, principal and enabled
state; nothing is enabled or started. A running shim is then restarted as
above. Until then the update's runtime prune keeps the runtime such a
registration runs, so it still starts at the next logon:

```text
claude: extractor autostart 'pseudolife-sonnet-shim.service' ran the numbered runtime /home/<user>/.local/share/pseudolife-mcp/runtimes/000004/pseudolife-mcp directly; it now runs the launcher /home/<user>/.local/share/pseudolife-mcp/bin/pseudolife-mcp, so it follows updates
```

On Windows the settings file's first line holds the `install-autostart`
command that applies an edit, and it named that runtime too. The move
rewrites just that line to run the launcher, and only when it is exactly
as `install-autostart` wrote it for that task and runtime. The file keeps every
other byte, is replaced atomically as an owner-only file, and is left
alone if it changed while the update read it. A line it leaves gets a
note naming the command to run instead. A systemd unit's settings file
names no program, so there is nothing to rewrite on Linux.

A shim registered under another name, and a registration that runs some
other program, are not touched. A Python-runner registration keeps its own
note.

A restart that fails fails the client step, so `update` exits 5 with the
cause. When nothing was stopped yet (the task belongs to another account,
its unit file changed since systemd loaded it, systemd refused the
restart, Task Scheduler could not say which process runs the task or did
not stop it, the task restarted while the restart looked at it), the line
names the fix and then the command that retries the restart:

```bash
pseudolife-mcp extractor-shim restart-autostart codex   # or claude; --name for another registration
```

When the shim was already stopped (the port stayed in use, the unit or
task did not start, the new shim did not answer in time, or on Windows the
task stopped but its old shim process could not be, which the line names),
the line says the registration is not serving and names the command that
starts it once the cause is fixed (`systemctl --user start <unit>`, or
`Start-ScheduledTask -TaskPath '\' -TaskName '<task>'`).

`restart-autostart` does the same restart alone. It exits 0 when it
restarted the shim or found it current, stopped or left alone (the line
says why), 1 when the restart failed before anything was stopped, 2 on a
usage error, 3 when no native registration it can restart exists, and 4
when the shim was stopped but is not serving. `--daemon-only` and `--check`
run no client step, so they restart nothing.

### Changing daemon bearer settings

Ordinary updates compare the resolved Compose bearer settings with the
running daemon before recreating it. A mismatch refuses with
`the Compose configuration would change the running daemon's bearer settings.`
Restore the original settings in the project's env file and retry
(release mode: `pseudolife-mcp update --env-file <original-file>`).

For an **intentional** bearer change, put the intended
`PSEUDOLIFE_MCP_TOKEN` and/or `PSEUDOLIFE_MCP_TOKENS` declarations in an
explicit env file, keeping the bank's other original settings, then run
on the Docker host:

```bash
pseudolife-mcp update --env-file <bearer-file> --tag <version> --reinstall --daemon-only --allow-auth-change
```

On a Rust daemon, `<version>` is a release that publishes the Rust daemon
image. On a host still running the Python daemon the handover stays on
Python, so `<version>` must be a release that publishes the Python daemon
image: `--tag 0.25.1`, the last one. No later release publishes it, and a
newer tag fails at the pull with nothing changed. A Python daemon newer than
0.25.1 was built from a checkout: run the checkout form below from a
checkout at that daemon's own version tag.

The env file is authoritative over bearer variables inherited by Compose.
This option requires an attended daemon-only recreation; it cannot be
used with scheduled or unattended updates, client updates, checks or
engine-selection flags. Scheduled updates keep the bearer-change guard.
Checkout updates also keep it by default. Their explicit handover form is
`pseudolife-mcp update --checkout <repo> --daemon-only --env-file <repo>/ops/.env --allow-auth-change`,
with bearer declarations in that exact file. Checkout handover
requires the restored target's daemon to be stopped;
its refusal names `docker stop <daemon-container>` before retrying.
An invalid bearer map is still refused.

### Version mismatch notices

The daemon, the client and the Claude Code plugin are three installs, and
each says when another is behind:

- `/health` reports the daemon's `version` and a digest of the hook scripts
  it shipped with.
- The session briefing opens with a one-line notice when the plugin's
  version differs from the daemon's, or when the versions match but the
  hooks do not. The notice names the command to run: `pseudolife-mcp
  update`, or its `--clients-only` half
  ([which command each notice names](#being-told-and-the-unattended-client-half-updates)).
- The client reports the mismatch on stderr and ahead of its instructions.
- `pseudolife-mcp doctor` reports `version_mismatch`.

### Being told, and the unattended client half (`updates`)

```yaml
updates:
  check_releases: true          # check GitHub releases in the background
  check_interval_seconds: 21600 # every six hours; 60 is the floor
  unattended_clients: false     # the shim may take the client half of an update by itself
```

**The release check.** With `check_releases` on (the default) the Rust
daemon reads GitHub's latest stable release from `api.github.com` once per
interval in the background, never on a request. Once its native assets and
readiness marker are present, it keeps that answer and serves it on
`/health` as `updates.latest_release` (with `checked_at`). When that
release is newer than the daemon, the session-start briefing opens with
one line naming the command: `release X is available (daemon Y[, plugin
Z]) — run pseudolife-mcp update`, and no second line about the plugin,
since that command moves both.

- The GitHub release must carry all five native archives, the compose
  bundle, `SHA256SUMS` and `RELEASE-READY.json` before the Rust daemon or
  native updater offers it. GitHub attaches that marker after the approved
  package and image jobs succeed.
- The check sends no credentials or memory content.
- A daemon with no route to GitHub and no cached answer offers nothing;
  failures retain an earlier successful answer.
- The first check runs at startup, without delaying startup; subsequent
  checks use the configured interval. An incomplete release waits for that
  interval; other failures before the first success retry after at most 15
  minutes. GitHub rate-limit responses can extend a short interval by up
  to an hour.
- `check_releases: false` makes no request at all.
  `PSEUDOLIFE_RELEASE_CHECK=0` in the daemon's environment makes no
  release request whatever the file says; the test daemons run with it.

The plugin-behind, daemon-behind and hooks-differ notices,
`pseudolife-mcp doctor` and the shim's own version line all name
`pseudolife-mcp update` (or its `--clients-only` half) first, with the
checkout scripts as the alternative; the hooks-differ notice of a daemon
built from a checkout (`build.source: checkout` on `/health`) names the
checkout scripts first. When `PATH` does not find the shim launcher, the
SessionStart hook reports its path and the notices name the launcher by
that path.

**The unattended client half.** `unattended_clients` (default off) lets
the safe half run by itself. When a session's shim finds the daemon
running a newer release than the shim is (the state right after
`pseudolife-mcp update --daemon-only`, or after a release update that
moved the daemon but not this client), it starts `pseudolife-mcp update
--clients-only --tag <the daemon's version>` in the background and says so
in its served instructions.

- That installs the daemon's release as a new shim runtime beside the
  running one and refreshes the plugin cache. The running session keeps
  its runtime, the next session starts on the new one, and the Codex step
  is still printed for the operator (the log is
  `~/.pseudolife-mcp/update-clients.log`).
- One attempt per release per hour: the run writes its exit code to a
  result file beside the log (5 when a client step failed, so a runtime
  that was never installed is never reported as finished), and the next
  session's shim says when the last attempt failed, and which command to
  run, instead of trying again.
- Only a Docker-tier registration on this host takes it (the daemon URL is
  loopback and the registration carries `PSEUDOLIFE_MCP_NO_SPAWN`, as the
  Docker-tier installers set it): on a daemon outside Docker or against a
  remote one the command could not succeed, so nothing is started.
- A plugin cache that is stale while the daemon and the shim are at the
  same version is not refreshed unattended; the briefing's hooks-differ
  line names the command for that.
- The daemon recreate, with its backup and rollback tag, is never taken by
  this knob: that stays `pseudolife-mcp update`, run on purpose.

The knob lives in the daemon's `config.yaml` and reaches the shim through
`/health`, so one setting governs every client of that daemon.

### Unattended daemon updates on headless hosts (`updates.unattended_daemon`)

```bash
pseudolife-mcp update --schedule 03:30   # once: a daily task (Windows) or systemd --user timer (Linux)
pseudolife-mcp update --unattended       # what that run does; exit 0 updated, 3 current, 4 held off
pseudolife-mcp update --unschedule
```

```yaml
updates:
  unattended_daemon: true   # default false: the scheduled run then only reports
```

The scheduled run applies a new release only when BOTH hold:

- the daemon's `config.yaml` has `updates.unattended_daemon: true` (the
  run reads it from `/health`, so installing the timer alone changes
  nothing);
- the agent board lists no active session.

It then takes the same path as an attended `pseudolife-mcp update`:

1. the image pulls;
2. the backup (the checkout's script or the built-in `pg_dump` + state
   tar);
3. the rollback tag;
4. PostgreSQL brought in line with the release's definition when it
   differs ([Docker runtime account](#docker-runtime-account));
5. the daemon recreate;
6. the wait for `/health` at the new version;
7. the client side.

The board is read once more after the backup, right before PostgreSQL or
the daemon is recreated, since the backup can take minutes. A session that
started meanwhile holds the recreate off before the rollback tag is moved
(the backup already taken is harmless).

When PostgreSQL was recreated the board is read again before the daemon
is, since PostgreSQL's health wait can take minutes too; a session that
started then holds the daemon off (exit 4). The daemon is checked on the
new PostgreSQL first: when it reports healthy the notice says PostgreSQL is
already on the release's definition, with the command that restores its
previous container; when it does not, the previous container is put back,
the daemon is checked again, and the notice says which happened. A run
whose daemon already runs the newest release reports nothing to do (exit
3) and leaves PostgreSQL to the next release or an attended update.

**Board notices.** When a release is out the run posts a board notice from
the daemon's reserved principal, stamped with the posting principal, to
the sessions the board lists as active. That needs the run's bearer
principal listed in
[`coordination.daemon_notice_principals`](#experimental-agent-coordination).
The list is empty by default, so out of the box the notice is refused, the
run says so in one line, and the log is the only record. The notice says
one of:

- updated, with the rollback tag, the client states and, when Codex would
  ask to approve its hooks again, the approval steps;
- held off and why (which sessions are active; the board unreadable).

With the knob off it only logs, so a daily run never nags. The durable
record is `~/.pseudolife-mcp/unattended-update.log`, which every step line
reaches; the notice is best effort. An update succeeds only when no
session is active, so its notice usually reaches nobody, and a session
that starts later meets the new daemon through the version handshake and
the log. A failed update posts the failure with the rollback line when the
daemon can still take it, and always logs it.

Idle sessions do not hold it off: a session with no activity in the
board's active window keeps its shim runtime and reconnects to the
recreated daemon on its next call. The held-off notice says how many were
idle (a count of stale addresses, so an upper bound).

**Exit codes:** 0 updated, 3 current, 4 held off, 2 the run could not
check, 1 the update failed.

`--unattended` refuses `--no-backup`, `--clients-only`, `--daemon-only`,
`--force-rollback-tag`, `--allow-downgrade`, `--reinstall` and `--check`:
it always backs up and moves the daemon and the clients together.

One update runs at a time on a host. Every daemon-recreating run
(`pseudolife-mcp update` in release or checkout mode, so also
`ops/update.ps1` and `ops/update.sh`), every `--clients-only` run and the
unattended run hold an exclusive OS lock on `~/.pseudolife-mcp/update.lock`
(under `PSEUDOLIFE_MCP_DATA_DIR` when that is set) until they exit. After a
kill, a Docker command that was cut off, or a passkey setup that failed or was
refused while a newer updater ran the update, the lock stays held on Linux and
macOS until the programs that the update left running have ended. The holder's pid sits
beside it in `update.lock.pid`. An attended run that finds it held exits 2 with
"another pseudolife-mcp update, restore, backup or move is running (pid N)"
and changes nothing (all of these, the daily backup too, hold that lock); the
unattended run treats it as a hold-off (exit 4, with a notice), never a
failure. The unattended run reads the daemon's version again after taking
the lock and before the backup and the rollback tag, so a release an
attended update applied in the meantime is "nothing to do" (exit 3), never
tagged as the rollback of the version it replaced. `--check` takes no
lock.

The "no session is active" check sees only sessions on the agent board:
clients started through the shim with its board adapter, whose bearer
principal is in `coordination.allowed_principals`. It does not see a client
connected over HTTP without the shim, a client that opted out of the board
(`PSEUDOLIFE_AGENT_COORDINATION=0`), or a client whose token-map principal
is not in `allowed_principals`; the daemon can be recreated under any of
them. A board
session counts as active while its own last board action (registering, a
status update, a lease, sending or receiving mail; a heartbeat alone does
not count) is within the last hour (`ACTIVE_WINDOW`, 3600 seconds), or
within the last three hours (`ATTACHED_IDLE_WINDOW`, `STATUS_STALE_AFTER`
of two hours plus `ACTIVE_WINDOW`) while it holds a live attachment lease;
both are in `rust/daemon/src/board/store.rs`. Anything quieter
is counted as idle and does not hold the update off.

What the run needs: a Docker-tier daemon on this host and the bearer
(`PSEUDOLIFE_MCP_TOKEN_FILE` or `PSEUDOLIFE_MCP_TOKEN` in the run's
environment) whose principal is admitted to the board, since the idle
check registers a throwaway board address; for its notice, that principal
must also be in `coordination.daemon_notice_principals` (`--schedule`
prints one line saying so). The unit or task carries its own token file, so
running `--schedule` with `PSEUDOLIFE_MCP_TOKEN_FILE` naming the dedicated
principal's token (in that shell only) gives the run its own bearer. For a
daemon at another address than `http://127.0.0.1:8765`, set
`PSEUDOLIFE_MCP_DAEMON_URL` in that shell too: a token without an address
beside it counts as one for the default address. On
Windows the User-scope environment's `PSEUDOLIFE_MCP_TOKEN_FILE` (or
`PSEUDOLIFE_MCP_TOKEN`) is taken when the shell sets neither, and a task that
an earlier release registered keeps using it until you run `--schedule` again.

`--schedule` resolves the bearer the scheduled run will see and refuses with
exit 2 when none resolves, naming the setting to give it. Without a bearer
the run cannot read the board, so it would hold off every day with exit 4,
which the scheduler counts as success. In PowerShell:

```powershell
$env:PSEUDOLIFE_MCP_TOKEN_FILE = "<path to the token file>"
pseudolife-mcp update --schedule 04:30
```

`--allow-no-bearer` installs the schedule anyway, with a warning. Its
output names the bearer the run will use. `--schedule` also refuses on a
machine with no daemon container when the command does not run from a shim
runtime (it has nothing to update; a client-only machine gets
[its own job](#unattended-client-updates-on-client-only-machines)).

**On Linux** `--schedule` writes
`~/.config/systemd/user/pseudolife-update.{service,timer}` with the daemon
URL and the token file as `Environment=` lines, and enables the timer.

- A token given only as `PSEUDOLIFE_MCP_TOKEN` is written to a private
  file in the [folder of its bank](#token-files-stored-for-an-address) first;
  the token itself never lands in the unit. The same holds on Windows.
- `SuccessExitStatus=3 4` keeps "current" and "held off" from counting as
  unit failures.
- A `--user` timer runs only while that user has a session unless
  lingering is on: `loginctl enable-linger <user>` once, which is the
  headless case this is for.

**On Windows** it registers the task `Pseudolife Unattended Update`
through Task Scheduler's PowerShell cmdlets as a daily task for you only,
with a limited token, which needs no elevation.

- A task of that name registered earlier from an elevated PowerShell is
  owned by Administrators and cannot be replaced or removed from a normal
  window: `--schedule` and `--unschedule` then change nothing and print
  the one command to run once in a PowerShell opened with Run as
  administrator.
- The task runs while the user is signed in, with the user's User-scope
  environment variables. The daemon URL and the token file's path are in the
  task itself, the path in an encoded command that sets it for the run.

**On both:**

- A `--daemon-url` given with `--schedule` rides along in the task or
  unit.
- The task or timer runs the shim launcher (`pseudolife-mcp update
  --unattended`), so it follows the side-by-side runtimes.
- `--unschedule` removes the task or the unit, the timer and the token file
  that an earlier release wrote for it, and the client job below when that is
  the one installed. A login in the
  [folder of its bank](#token-files-stored-for-an-address) stays.
- A tokenless install cannot read the board and therefore never updates
  unattended. Nor does macOS get a scheduler here (run `--unattended` from
  your own).
- The bank backup is taken every time and is never skipped by this path.
- The board read registers a throwaway address labelled "unattended
  update", pruned by the board after its hour; a run never counts that
  label as a session.

### Unattended client updates on client-only machines

```bash
pseudolife-mcp update --schedule 04:30 --daemon-url http://<daemon-host>:8765   # once, on the client machine
pseudolife-mcp update --unattended --daemon-url http://<daemon-host>:8765       # what that run does
pseudolife-mcp update --unschedule
```

A client-only machine (its `pseudolife-mcp` is the shim launcher of a
[client-only install](remote-bank.md#with-the-installer-client-only-path),
and no daemon container runs here) has no daemon to recreate, so
`--schedule` there installs its own job: the task `Pseudolife Client
Update` on Windows, `~/.config/systemd/user/pseudolife-client-update.{service,timer}`
(`Persistent=true`, `SuccessExitStatus=3 4`) on Linux. A machine that
hosts the daemon keeps the daemon job above under its own names. The job
runs `pseudolife-mcp update --unattended` with the daemon URL on its
command line, since a task or unit inherits no shell; with no `--daemon-url`,
`PSEUDOLIFE_MCP_DAEMON_URL` in the shell running `--schedule` is the URL it
carries.

On a client-only machine the run reads the daemon's `/health` and, when the
daemon runs a newer release than the current shim runtime here, installs
exactly that release as a new shim runtime, refreshes the plugin cache and
runs the Codex step, as `pseudolife-mcp update --clients-only` does. It
never moves past the daemon's release and never downgrades; when the daemon
does not answer, nothing changes, as in an attended run, and only a plain
release number (`N.N.N`) is installed, never a pre-release or anything else
an unauthenticated `/health` might carry. It reads no knob and no
board, and needs no bearer: running sessions keep their runtime and new
sessions start on the new one, so nothing is recreated under anyone.
Exit codes: 0 updated, 3 current, 4 another update, restore, backup or move
holds the update lock, 2 the daemon did not answer (or reported no version),
5 a client step failed. `--tag` is refused with `--unattended` here, since the run follows
the daemon. Every run appends to `~/.pseudolife-mcp/unattended-update.log`.

`--schedule` refuses on a client machine whose daemon does not answer
`/health` at the time, naming `--daemon-url`, since the job would change
nothing every day. A client that does not run from a shim runtime is refused
as above.

A client-only install offers this job near the end of the run, on Linux
and Windows: one question, default no, since it is a persistent job you
did not ask for by running the installer.

- `--client-update-schedule ask|yes|no|HH:MM` (`ops/install.sh`) or
  `-ClientUpdateSchedule` (`ops/install.ps1`) answers it in advance. `yes`
  sets it up at 04:30, an hour after the 03:30 used for a daemon host's
  job above, so a daemon updated overnight reaches the clients the same
  morning.
- The installer runs the installed shim's own `update --schedule HH:MM
  --daemon-url <the url it connected to>`.
- A run with no terminal skips it with one line naming that command.
- A rerun leaves a job already in place alone and says so in one line,
  naming the `--schedule` command that moves it when it follows another
  daemon.
- A refusal from `--schedule` is printed as a warning and the install
  still completes.
- A job whose timer or task is disabled is reported and offered again.

It is not offered everywhere:

- A daemon-host install is never offered it and refuses the flag's `yes`
  or a time.
- macOS has no scheduler here.
- Where `--schedule` would not install the client job: a
  machine that still has a local `pseudolife-mcp-daemon` container (even a
  stopped one sends `--schedule` down the daemon host's path), or a shim
  that is not installed as a shim runtime. The run says why in one line.

### Codex hook re-approval, on every update path

`pseudolife-mcp doctor` checks Codex's runtime hook trust, including when
run in T3 Code: matching script files alone do not prove the hooks run.
When Codex skips a modified or untrusted handler, doctor reports
`needs-approval`. Native doctor directs you to `/hooks` in the Codex CLI or
**Settings > Hooks** in the Codex app. Review and trust the Pseudolife
handlers there, then start a new session.
[Codex hook review guidance](https://learn.chatgpt.com/docs/hooks#plugin-bundled-hooks)

On a host still running the frozen Python client, approve the handlers the
same way in `/hooks`, or rerun the installer with `--codex-hook-trust yes`
(`-CodexHookTrust yes` on Windows), then start a new session.

A `disabled` result means enable the Pseudolife handlers in Codex `/hooks`
if wanted. `not-loaded` means check the plugin is installed and enabled in
Codex's plugin manager, then start a new session. Doctor diagnoses these
states; it never approves hooks.

Codex runs only hook handlers it has approved, and it approves a handler by
its definition in `hooks.json` (the command, timeout, `async` and
`statusMessage`), not by the script the command runs: measured on Codex
0.158.0 on 2026-09-30, editing a script left the approval in place and
editing the command asked again. Codex bounds SessionEnd and Interrupt
timeouts to 1..3 seconds before hashing the definition; on builds with that
normalization, the 10-to-3-second SessionEnd change retains approval. Approve
only if Codex asks ([verified source and updater behavior](providers.md)).

That holds for manual copies. For the plugin, Codex 0.164.0 and later also
bind each approval to a hash of the whole installed plugin copy (Codex's
`hooks/list` shows `currentHash` as `<definition>/<plugin copy>`), and refuse
a plugin handler approved for an earlier copy before it runs: a session then
gets no briefing or episode handle, and Codex prints only `hook: SessionStart
Failed`. Any change to the plugin's files, such as a marketplace refresh,
needs one approval in `/hooks` again. Doctor and update report that state as
`needs-approval` with the steps (doctor asks Codex itself where it can), and
a Codex session started while it holds sees one line saying so in the
memory server's instructions (judged from the plugin's files; `pseudolife-mcp
doctor` asks Codex itself and confirms). The installer's `--codex-hook-trust yes`
approves both hashes, only when the plugin copy on disk hashes to exactly
what Codex reported.

So an update whose normalized definitions remain equivalent needs no
definition approval (on Codex 0.164.0 and later, a refreshed plugin copy
still needs the plugin approval above):

- A release update pins Codex's PseudoLife marketplace to its release and
  moves the plugin copy there, even when the release changed a hook
  definition; Codex then asks for the approvals below, and the update says
  so ([the pin](providers.md#plugin-hooks-what-an-update-refreshes)), unless
  you said yes to Codex hook trust: then the update approves the handlers
  you had approved again for the release it installed, after checking the
  copy against its own clone of the release
  ([approvals after a move](providers.md#plugin-hooks-what-an-update-refreshes)). A
  failed pin puts the previous ref back, says so in one line and never
  fails the update.
- A marketplace you set to a branch or fork is left alone. Its plugin copy
  with older scripts is refreshed through Codex's own `codex plugin
  marketplace upgrade pseudolife-mcp` (state `refreshed` when Codex's
  existing approvals still match the refreshed copy, as on Codex before
  0.164.0; otherwise `needs-approval` with the steps). It first checks that
  the branch's normalized definitions match the installed ones. The same
  comparison governs initial eligibility and read-back; raw clamp-only file
  changes still trigger a refresh. Every other field, JSON type and event's
  timeout stays compared, and malformed or unsupported definitions are not
  refreshed automatically.

  When that cannot run (no Codex CLI or git found, a failed fetch, a
  branch that changes an approved definition, nothing newer on the branch)
  the copy is reported as `behind` with the reason
  ([the plugin copy](providers.md#plugin-hooks-what-an-update-refreshes)).

  A changed approved definition is not knowingly upgraded automatically;
  if the branch moves between inspection and Codex's fetch and a changed
  definition lands, the read-back reports `stale` with approval steps.
- Manual copies (the installer's `--codex-hooks manual`) run through a
  launcher whose commands never change, and the update refreshes them
  itself ([the launcher](providers.md)).

An approval is due only when:

- a normalized hook definition changed;
- a new handler position appears;
- on Codex 0.164.0 and later, the installed plugin copy is not the one its
  handlers were approved for; or
- a manual copy from before 2026-09-30 still names a script bundle in its
  commands (one last approval moves it to the launcher).

When the scripts cannot be compared at all (release mode with no Claude
plugin cache holding the daemon's scripts), a plugin copy whose scripts
differ is treated as needing approval too, to be safe.

Then, and only then, every update path (`pseudolife-mcp update`,
`ops/update.ps1` / `update.sh`, the unattended run's board notice) prints
the complete steps:

1. which files changed (read from Codex's installed plugin copy, or its
   marketplace clone when there is none, against the checkout, or against
   the Claude plugin cache when that holds the daemon's scripts);
2. the refresh, by what the update did with Codex's marketplace: none
   after it pinned the copy to the release (or found it there); after a
   pin that failed, rerun the clients' update (`pseudolife-mcp update --clients-only`; a plain
   update stops at "nothing to do" once the daemon runs the release), which
   pins it and refreshes the copy
   (Codex's own marketplace refresh would follow the previous ref, the
   default branch included); for a marketplace you set to a branch or fork,
   or one the update does not pin (checkout mode), Codex's plugin manager or
   `codex plugin marketplace upgrade pseudolife-mcp`;
3. the approval (`/hooks` in a Codex session, or a rerun of the installer
   with `--codex-hook-trust yes` for an unattended install);
4. what is off until then (the handlers Codex has not approved);
5. the check: `pseudolife-mcp doctor` reports `codex_hooks = current`, or
   `bundle-present` for a manual copy.

`tests/test_codex_hook_launcher.py` pins the plugin's raw definitions so
edits remain deliberate; a clamp-only timeout edit need not change Codex's
trust identity.

An update that needs no approval says nothing about it, and neither does
one that finds no marketplace clone at all. A daemon-only update
(`ops/update.ps1` without `-All`, `update --daemon-only`) whose hook
scripts changed says in one line that the client side and these steps are
still to do. The shim's unattended client half leaves the steps beside its
result file (`~/.pseudolife-mcp/update-clients.<version>.codex`) and its
next session's note points at them.

## Schema version history

The current Postgres meta version is **v63**. The daemon applies additive
migrations at startup.

- **The one exception is v25 itself.** A vector *dimension* change on an
  existing column is not additive, so `ensure_schema` refuses to start
  against a bank still dimensioned at v24 or earlier instead of attempting
  an in-place ALTER. Re-embed it first with the v0.23.1 release's
  human-gated `ops/migrate_embeddings.py`, as
  [the v25 migration runbook](../runbooks/embedding-v25-migration.md) says.
- **A newer bank is refused.** A daemon also refuses to start against a
  bank stamped by a newer build (or with a stamp that is not a positive
  integer) and leaves the stamp as it is. So rolling back to an older
  release after an upgrade that moved the schema means restoring the
  backup taken before that upgrade
  (`pseudolife-mcp restore --backup-file <dump> --state-archive <state.tgz>`,
  or from a checkout
  `ops/restore.ps1 -Apply -BackupFile <dump> -StateArchive <state.tgz>` or
  `ops/restore.sh --apply --backup-file <dump> --state-archive <state.tgz>`).
  `pseudolife-mcp update` says so beside its printed rollback when the
  deploy moved the schema.
- **PostgreSQL 16 → 18.** Separately from the schema meta version,
  Docker-tier installs created before 2026-08-14 also need the PostgreSQL
  16 → 18 volume cutover:
  [the PostgreSQL 18 migration runbook](../runbooks/postgres-18-migration.md).

The milestones:

> `POST /api/lessons/restore` and `POST /api/world/restore` in the v37
> history below are retired: the daemon answers them with `501`, as it does
> the other routes retired under [D9 / Proposal A / B2r](../../rust/CUTOVER.md)
> (2026-10-23: `GET /api/curation/retired`, `GET /api/graph/communities` and
> `GET /api/graph/proposal-evidence`). Use
> `memory_graph_review(action="restore_slot")` with `store="lesson"` or
> `store="world"` instead.

| Version | What it added |
|---|---|
| v11 | Temporal/provenance stamp (tx/valid time, HLC ordering, writer/session) |
| v12 | Graph-insight communities |
| v13 | Provenance-trace engram + reinforcements |
| v14 | Episode `session_key` |
| v15 | Episode `parent_id` (nesting) |
| v16 | `entity_sources` (per-entity project attribution) |
| v17 | `edge_proposals` (deep-dream link candidates) |
| v18 | `entity_proposals` (deep-dream merge/junk candidates) |
| v19 | Partial unique indexes enforcing one current row per slot on facts/world_facts/lessons (+ startup heal of pre-existing duplicates; per-slot write-through persistence replaces the full-table snapshot rewrite) |
| v20 | `dismissed_pairs` (reviewed-distinct pairs stop resurfacing as duplicate findings) |
| v21 | `merge_decisions` audit + write-time near-duplicate merge proposals |
| v22 | `edges(dst_id)` index (dst-side graph lookups no longer sequential-scan) |
| v23 | `facts.freshness_class` — read-time currency on personal cortex facts (evergreen default, so existing facts are unchanged; mark transient ones `volatile` and they decay and flag `stale`) |
| v24 | `entity_kinds` (one `artifact`/`system`/`concept` kind per entity) — `freshness_class` now defaults to inferring from the entity's kind instead of a fixed default; only `system` entities can resolve `volatile`, and an empty table resolves everything to `evergreen`, so behaviour is unchanged until it is populated |
| v25 | `entries`/`facts`/`world_facts`/`lessons.embedding` move from `vector(384)` to `vector(1024)` — default embedding backbone swaps to Qwen/Qwen3-Embedding-0.6B (measured R@10 0.809 vs shipped MiniLM's 0.572). Qwen3-Embedding is instruction-asymmetric — see [asymmetric query/document encoding](retrieval.md#asymmetric-query-and-document-encoding) — so similarity-threshold semantics shift too. `ensure_schema` refuses to start against an existing v24-dimensioned bank rather than attempting an in-place ALTER; migrate first with the v0.23.1 release's `ops/migrate_embeddings.py` (dry-run by default; `--apply --backup-verified` to commit; [runbook](../runbooks/embedding-v25-migration.md)) |
| v26 | `facts.kind` (`scalar` \| `member`) and `facts.value_norm` — set-valued cortex slots (many concurrently-current members per `(entity, attribute)`, not one NOW value). The per-slot current-uniqueness constraint splits by kind (`facts_slot_current_scalar_uq` keeps one live scalar row per slot; `facts_member_current_uq` allows several current members on the same slot); the daemon-start duplicate-healing pass is scoped to `kind = 'scalar'` so it never demotes member rows. Additive/idempotent; every existing fact defaults to `kind='scalar'` and dedupes exactly as before. See [Set-valued slots](memory-model.md#set-valued-slots-schema-v26) |
| v27 | `dream_runs` + `dream_run_slots` — every dream pass that pulls entries records a run row (cursor movement, tallies, lifecycle status) and a per-claim pre-image journal (what each slot held before the write, `NULL` = slot absent). The journal is what `memory_dream(action="rollback")` replays, and it survives superseded-row compaction by construction (own tables, own newest-N retention via `memory.dream.runs_keep`). `dream_run_slots.src_entry_id` deliberately carries no FK — entries are evictable. Additive/idempotent |
| v28 | `chronicle_events` — dated occurrences as first-class records beside facts (`occurred_at` = event time, nullable and never fabricated; `occurred_phrase` = the source's verbatim wording; `recorded_at` = transaction time). Additive-only: contradiction handling sets `invalidated_at`, never deletes; event writes journal into `dream_run_slots` (new nullable `chronicle_event_id` column) so rollback can delete them by exact id. No FKs — `src_entry_id` references evictable entries. Extraction into the table (`memory.dream.chronicle`) shipped off by default and flipped on 2026-08-12 after its preregistered gates and a production soak both passed. Additive/idempotent |
| v29 | `facts.stance` — epistemic stance as a labelled field: the source's own hedge words ("probably", "per the runbook"), kept verbatim and separate from `value` so consolidation cannot silently turn a hedged claim into a confident canonical fact (the labelled-field-vs-inline retention result is arXiv:2608.06953). `NULL` = asserted plainly, exactly the pre-v29 behaviour, so the migration is a no-op on existing banks. Stance follows the latest asserting write (a plain restatement clears the hedge), surfaces in `memory_fact_get`/recall/history only when set, and is never an input to confidence, ranking, or supersession. Written by the dream path since the v10 update-anchored stance prompt shipped its gates (2026-08-14); not exposed on the `memory_fact_set` tool surface. Additive/idempotent |
| v30 | `entity_proposals.judge_verdict` / `judge_confidence` / `judge_note` / `judge_model` / `judged_at` — the autonomous Step-C judge's shadow verdict on a pending merge proposal, recorded by the sweep (`memory.deep_dream.judge_mode`: `off` \| `shadow` \| `auto-reject`) and surfaced beside the evidence in review payloads. The verdict is an opinion on the pending row; the durable decision record stays `merge_decisions`, written only when a decision path (human, agent, or the confidence-gated auto-reject) ratifies it. `NULL` = not yet judged, exactly the pre-v30 behaviour, so the migration is a no-op on existing banks. Judge-model floor measured by `evals/judge_ladder.py` (`evals/results/judge-ladder-20260816.json`). Additive/idempotent |
| v31 | `retrieval_events` + `retrieval_uses` — the retrieval event log (learned-reranker Phase 0). Every `memory_search` appends one event row (query text, the ranked served list as JSONB with entry ids/scores/ranks, writer session/episode); a later `memory_get`/`memory_reinforce` on a served entry in the same session writes an implicit relevance label (most-recent serving event wins, bounded by `memory.retrieval_log.use_window_seconds`; the asserted `memory_outcome(used_ids=)` label credits every serving event in that window — it names ids, not queries). Together they are the (query, served, used) training tuples for a future learned fusion/reranker stage — purely observational, no retrieval behaviour changes. Served ids carry no FK (entries are evictable; training joins tolerate dangling ids); labels CASCADE from their event; events are pruned on the dream-sweep tick after `memory.retrieval_log.retention_days` (default 365). Kill-switch: `memory.retrieval_log.enabled`. Additive/idempotent |
| v32 | `retrieval_events.params` — the ranking knobs in force for the query (effective `top_k` / keep-threshold, the recency ramp, BM25 weight and scorer params, the reranker's fusion weight + margin gate and whether it actually fired, timeline/contiguity settings, and the call's filters), logged beside a widened `served` list whose per-entry `components` blob carries the fusion INPUTS: bi-encoder score, cross-encoder score (`null` when the margin gate skipped the pass — a distinction a learned head needs), BM25 boost, surprise, recency and the source/supersession multipliers. Phase 0 logged only the fused score, which is the output a Phase-1 learned head is supposed to predict; the inputs are not recoverable afterwards, because config is mutable at runtime and band recency, supersession flags and access counts all mutate on every serve. Nothing new is computed at serve time — these values were already in hand and were being discarded. `NULL` params = a v31-era row. Additive/idempotent |
| v33 | `slot_reads` + `entries.explicit_reinforcements` — read telemetry. `slot_reads` counts how many times each cortex slot was *served as an answer* (`memory_fact_get` and `memory_search`'s cortex-first block), keyed on the stable `(entity_norm, attribute_norm)` slot like `memory_traces` so counters survive cortex snapshot saves; deliberately uncounted are internal verification lookups (e.g. the dream rollback's post-revert check) and the facts attached to `memory_recall`/`memory_graph` neighborhoods (context, not a direct answer), so never-read is a lower bound. `explicit_reinforcements` moves only on `memory_reinforce`, splitting the deliberate "this was useful" signal out of the shared `reinforcements` counter, which also counts dream-trace links (and still feeds the retention formula unchanged). Both feed the new `read_audit` section of `memory_stats` (never-read fractions by age and source, read/write balance, slot coverage) — motivated by the 2026-08-26 bank audit, where entry reads were measurable but the 4.6k fact slots had no read signal at all. Kill-switch: `memory.cortex.read_tracking`. Additive/idempotent |
| v34 | `retrieval_events.served_facts` — the fact half of the reranker training tuple. The v31 event log recorded only served *entries*; the cortex-first block's facts, served above those entries in every `memory_search` response, were invisible to a future learned reranker. The search handler now attaches them (`[{entity_norm, attribute_norm, rank, score, kind, contested}]`) to the exact event row that search wrote, keyed by the event id `search(return_event_id=True)` hands back — no session-window guessing. `NULL` = a pre-v34 row or a search that served no facts. Also (no DDL): `memory_stats` `read_audit` gains `graduation_candidates` — entries served in ≥60% of the last 30 days' distinct sessions (once ≥8 sessions are on record), i.e. static-context ("promote to CLAUDE.md") candidates that retrieval keeps re-paying for per query. Additive/idempotent |
| v35 | `entries.authority` / `entries.distortion_tolerance` and `facts.authority` / `facts.distortion_tolerance` — the write-time label pair (authority collapse, arXiv 2608.01679; the compaction cliff, arXiv 2608.22752). `authority` is the SPEECH ACT of the text (`directive` \| `observation` \| `quoted`), deliberately a separate axis from the `origin` tier (who wrote — which drives supersession arithmetic and which entries never persisted anyway); `distortion_tolerance` is the fidelity class (`constraint` \| `procedural` \| `belief` \| `preference` \| `episodic`). Set at write time — explicit `memory_store` / `memory_fact_set` parameters, or a deterministic heuristic under the `auto` default that asserts only `constraint` (rule-sized deontic/imperative text) and `quoted`/`directive` — and inherited through `memory_supersede` / `memory_consolidate` / fact supersession unless the new write restates one. Consumers: the dream carries a `constraint` source's text verbatim onto a derived fact and a post-dream guard reports any constraint entry left without a verbatim carrier (`constraint_verbatim` / `constraint_misses`); a `quoted` source is low-trust for the two-man rule; `constraint` facts are pinned ahead of cosine in `memory_search`'s cortex block and `memory_recall` (`memory.cortex.pin_constraints`). `NULL` = observation / unlabelled, exactly the pre-v35 reading, so the migration is a no-op on an existing bank — no backfill, by design. Additive/idempotent |
| v36 | Review-queue autonomy (2026-09-02). `edge_proposals.judge_verdict` / `judge_confidence` / `judge_note` / `judge_model` / `judged_at` / `judge_relation` / `decided_by` / `decided_at` — the link judge's opinion on a pending link proposal (the retype verdict's corrected relation in `judge_relation`) and who settled the row; `entity_proposals.judge2_verdict` / `judge2_confidence` / `judge2_model` / `judged2_at` — the merge judge's SECOND opinion beside the v30 first one (two-vote agreement is the apply gate for rows the single-vote 0.8 reject gate leaves pending); and `curation_judgments` (`store`, sorted slot keys, verdict, keep, fold, confidence, note, model, judged_at) — the store-curation judge's memo, because the lesson/world duplicate listings are recomputed per pass and would otherwise be re-sent every sweep. `NULL` judge columns = not yet judged, exactly the pre-v36 behaviour, so the migration is a no-op on existing banks. Gates measured by `evals/queue_judge_ladder.py` against `evals/results/queue-judge-panel-20260902.json`. Additive/idempotent |
| v37 | Retire-not-delete (2026-09-03). `store_decisions` (`id`, `store`, `entity_norm`, `attribute_norm`, `action`, `decided_by`, `reason`, `record` JSONB, `decided_at`) — the FK-free audit of lesson/world forgets and restores. A `memory_forget(scope="lesson"\|"world")` now retires the slot's rows (`status='retired'`, rows kept; `memory.compaction` treats them like any non-live record) instead of deleting them, and the audit row carries the verbatim record so `lesson_restore` / `world_restore` (`memory_graph_review(action="restore_slot")`; the `POST /api/lessons/restore` and `POST /api/world/restore` routes are retired, see above) still work after compaction has purged the retired row. Also (no DDL): merge and junk rejects write text-keyed tombstones to `dismissed_pairs` (canonical pair / `junk:<canonical>` self-pair) so a verdict outlives the CASCADE-deleted proposal row. No column changes; the table starts empty on an existing bank, so the migration is a no-op there. Since 2026-10-01 (no DDL) the table also holds lesson lineage rows (`action='lineage'`, `decided_by='lesson_synthesis'`: the entries a synthesised lesson was derived from) and the `retire` rows of lessons retired because a forget removed their last lineage entry (`decided_by='source_cascade'`, `reason='source_forgotten'`). Additive/idempotent |
| v38 | Durable dream acknowledgement. `entries.dream_state` records `pending`, `acknowledged`, or `legacy-covered`; pre-existing rows retain `NULL` for one-time classification against the legacy cursor and configured source eligibility. New writes default to `pending`, regardless of their timestamps. Exact-entry commit tokens use a bank-local secret in `meta`; logical export excludes that secret. The numeric cursor remains display metadata. This preserves the previous migration boundary; it does not repair historical skipped entries. Additive/idempotent |
| v39 | `memory_trace_invalidations` preserves source-supersession events by normalized slot and source entry ID, without entry or fact foreign keys. Explicit correction records entry retirement and existing trace invalidations together. Events survive source deletion, cortex snapshots and compaction; confirmation still clears the served warning. Table creation and older logical imports reconstruct only surviving superseded source/trace pairs. **Upgrade effect:** the first v39 start materialises one event per surviving superseded-source trace pair — 2077 pairs on the reference bank on 2026-09-11, measured with `ops/measure_reverify_population.py`. That reproduces the warnings the bank already served, but from then on they no longer drain when the source is evicted or deleted; each clears only when its slot is confirmed again (`memory_fact_set` at the slot with the same or a new value, or accepting a contender). To clear a population deliberately, re-assert those slots. `re_verify` stays a passive flag and is still excluded from `correct_with`. Additive/idempotent |
| v40 | Agent coordination (2026-09-11). Adds `coordination_agents` for bearer-owned instances, hashed credentials, explicit scope, activity and adapter attachment generations, and `coordination_messages` for one-recipient mail, per-recipient ordering, sender request-key deduplication, expiry and acknowledgment. Agent rows have no episode FK; episode cleanup cannot remove mail. No embeddings or changes to memory tables. Both tables are operational data excluded from portable knowledge exports. Additive/idempotent; existing banks start with empty coordination tables and the feature was then off until configured (it is on by default today). |
| v41 | Audited continuum entry reinstatement (2026-09-22). Adds `entry_reinstatement_decisions`, an operation-keyed, FK-free append-only audit that survives later entry deletion. A single Postgres transaction binds the reviewed retirement preimage to the decision and clears only the entry's retirement fields; retries use the operation UUID. The first version refuses entries with trace invalidations and leaves all cortex state unchanged. Additive/idempotent; existing banks start with an empty decision table. |
| v42 | Board audit log (2026-09-24). Adds `coordination_events`, an append-only, FK-free, sha256-hash-chained record of every agent-board mutation (register, update with the replaced values, attach, detach, send with its body, first read, ack, attempt, expire, prune, bank identity, restore recover/rebind), written in the mutation's own transaction and pruned only by its own `coordination.audit_retention_days` window (default 90, `0` keeps it forever), which logs its cuts. Adds `coordination_messages.first_read_at`. Operational data, excluded from portable exports like the other coordination tables; read and verified with `pseudolife-mcp board-audit`. The log is cut at most once a day, on UTC day boundaries, and only while the board is in use. Additive/idempotent; existing banks start with an empty log, and history before the upgrade is not reconstructed: a message still unacknowledged at the upgrade has no `send` event, and its first read afterwards is logged as its first read. |
| v43 | Durable client-session record (2026-09-25). Adds `client_sessions`, one FK-free row per session key the daemon registered (the SessionStart hook, or `POST /api/episode/start` from the CLI episode hooks or a direct call; the stdio shim registers none, so shim-only sessions get no row): `registered_via` (`hook` \| `api`, the first registration's), the bearer's `principal`, `started_at` (first registration, never moves) and `start_times` (every registration, so a resumed client's new shim still pairs with it), `ended_at` + `end_reason` (the most recent close: `end` for SessionEnd or an episode-end call, `idle` for the reaper; cleared when the session registers again or a store or handle reopens it), the startup memory-policy `policy_variant` the hook assigned, and `episode_ids`, every root episode the session was given. A root that ends holding no entry is still pruned; the row is not, so the searches and outcomes of a session that stored nothing keep a session to count against, and an online `memory_policy.ab_arms` test keeps each session's arm. Written best-effort (a failed write never fails a session start); Postgres only; operational data, excluded from portable exports. Additive/idempotent; existing banks start with an empty table, and sessions before the upgrade are not reconstructed. [Episodes — session record](episodes.md#session-record) |
| v44 | Memory-loop observability (2026-09-25). Adds `lesson_search_events`: one row per `memory_lesson_search` call (query, caller session and episode, the lessons served by `(entity_norm, attribute_norm)` slot key with rank and score; an empty list for a search that found nothing). It is a separate table from `retrieval_events`, whose rows the retrieval replay and telemetry harnesses re-run as `memory_search` calls. FK-free; it shares the retrieval log's switch (`memory.retrieval_log.enabled`) and retention (`retention_days`). Adds `outcome_signals.used_ids` (JSONB): what an outcome's `used_ids` became, as `{"credited", "unmatched", "served_elsewhere"}` id lists, or `{"unchecked", "reason"}` when the label write failed; `NULL` when the outcome named no ids, the log is off, or this best-effort write failed (counted in `retrieval_log.write_errors`). The column is serving telemetry and stays out of portable exports, like the retrieval log. Additive/idempotent; existing rows read `NULL` and the new table starts empty. |
| v45 | Resource leases (2026-09-26). Adds `coordination_leases`, one FK-free row per lease name (holder agent and principal, purpose, the current grant's fence from the `coordination_lease_fence` sequence, so a name's fence never repeats, the acquired, expiry and expected-end times, the estimate the hold was given, and when the lease was last freed, after which a week free and unqueued forgets the row), `coordination_lease_waiters`, each lease's FIFO queue, and `coordination_agents.status_expires_at`, when a status says it stops being true. A process-held lease's truth is an OS file lock that `pseudolife-mcp lease run` takes on the host, and the row mirrors it; a session-held lease (`coordinator:<project>`, `claim:<path>`) lives only here. A freed lease goes to the head of its queue, which must renew within five minutes or lose it to the next. Grants, releases, expiries and operator breaks are audit events; renewals are not. Operational data, excluded from portable exports like the other coordination tables. Additive/idempotent. |
| v46 | Redactable board message bodies (2026-09-26). Adds `coordination_events.body` and `body_salt`. From v46 a `send` event keeps the message body in that column, outside the row hash, and its hashed payload carries sha256(salt || body) (`text_commitment`) instead of the text, and not its length, so `pseudolife-mcp board-audit redact` can remove one body behind a chained operator `redact` event and the chain still verifies. `verify` checks every present body against its salted commitment (`body_mismatch`) and accepts an absent one only behind such an event (`body_missing`). Send events written before v46 keep the body inside the hashed payload, which redaction cannot touch (it still takes their live mailbox copy); they leave the log only through audit retention. The columns are added only when missing, so an open `board-audit export` never blocks the schema pass. The board also refuses credential-shaped message bodies, request ids, statuses, scope fields, capability names, lease names and purposes, and redaction reasons with `secret_like_body` (no DDL). Additive/idempotent; existing rows read `NULL`. [Audit log — redacting a body](#redacting-a-body) |
| v47 | Subagents on the board (2026-09-27). Adds `coordination_agents.children`, a JSON list of `{label, since}` (default `[]`): the subagents a session runs under its own board address. `memory_agents(action="update", children=[...])` sets it (at most 8 labels of at most 40 characters, no duplicates; `[]` clears it, omitting it leaves it), the daemon stamps each label's `since` and keeps it for a label the next update carries over, and `memory_agents(action="list")` returns it on every peer row. The column is added only when missing, like v46's. Additive/idempotent; existing rows read `[]`. [Delivery and recovery](#delivery-and-recovery) |
| v48 | Fan-out mail and id prefixes (2026-09-28). One `memory_message` send may reach every attached, non-idle agent in a project (`to: "project:<name>"`) or on the board (`to: "all"`) under one request id, with one `coordination_messages` row and one `send` audit event per recipient, so the sender's request key becomes the unique index `coordination_messages_request_idx` over `(sender_agent_id, request_id, recipient_agent_id)`. The index is created before the pre-v48 `UNIQUE (sender_agent_id, request_id)` constraint is dropped, and the drop runs only where that constraint exists, so an open `board-audit export` never blocks the schema pass. Agent and message ids may be given by a unique prefix of 8 or more hex characters (no DDL). Additive/idempotent; existing rows are unchanged. [Experimental agent coordination](#experimental-agent-coordination) |
| v49 | Park records and the wake decision (2026-09-28). Adds `coordination_agents.park_reason`, `park_needs`, `park_clear_by`, `park_resume`, `park_expires` and `park_set_at`: a session's standing statement of why it stopped and what clears it, set through `memory_agents(action="update", park_reason=..., ...)`, cleared by a null reason or a plain status update (since #2393 a plain status keeps a live park, and a new task clears it); `coordination_messages.wake`: the wake decision a send returned, repeated on a retry (`NULL` on earlier messages); and `coordination_wakes`: every `rung` or `nudged` ring and capped Codex `attention` decision the daemon decided (no `nudged` ring is decided since 2026-10-02), with its reason, `ring_at` and `served_at`, read by the caps (`coordination.wake`), the fan-out stagger and the recipient's next attach or heartbeat, and cut after seven days by the prune pass. The columns are added only when missing, like v46's and v47's. Additive/idempotent; existing rows read no park. [Park records and the wake decision](#park-records-and-the-wake-decision) |
| v50 | Subagents as their parent's children (2026-09-30). Adds `coordination_agents.parent_thread`, the parent Codex thread a native subagent registered with (set once at register, `NULL` on every other row), and `parent_agent_id`, the parent's row under the same principal, filled at register or when the parent registers later and cleared when prune removes the parent. A row with a parent thread is refused `memory_message` sends (`child_send_refused`). `children` entries may now carry an `agent_id`: those are the ones the plugin's SubagentStart hook lists, which a parent's update keeps (no DDL). The columns are added only when missing, like v47's and v49's. Additive/idempotent; existing rows read `NULL`, not subagents. [Delivery and recovery](#delivery-and-recovery) |
| v51 | Forget cascade (2026-09-29). Adds `edge_evidence` for newly extracted dream edges. Forgetting an entry retires facts with no remaining current source, retires affected session digests and queues regeneration from surviving entries, and retires dream edges with no remaining current evidence. Older edges without entry provenance are unchanged. Additive/idempotent. |
| v52 | Indexed retained coordination history (2026-10-01). Adds partial send indexes for sender, recipient, exact participant pairs and principal, plus principal timeline, expiry and per-message lifecycle indexes. History seeks each direction independently before merging bounded pages and obtains its cursor high-water mark from two indexed heads. Console reads use principal and message lookups; both read paths cap each SQL statement at five seconds while holding the board lock. Large visible histories or expiry payloads can fail with a sanitized error and be retried. Additive/idempotent; existing audit rows and retention semantics are unchanged. |
| v53 | Principals stored in the bank (2026-10-02). A new `principals` table holds each machine invited with `pseudolife-mcp invite`: its name, the SHA-256 of its bearer token once paired (`NULL` until then), its default tier (`NULL` = the daemon's default), whether the agent board admits it, the SHA-256 of a pending pairing code with its expiry, the redeemed code's hash for ten minutes of idempotent retries, and its created/paired/revoked times. Neither a token nor a code is stored in plaintext. The daemon resolves stored principals from an in-memory snapshot refreshed every 10 s, after the environment's `PSEUDOLIFE_MCP_TOKENS` / `PSEUDOLIFE_MCP_TOKEN`, which always win. Excluded from logical exports (credentials); a physical backup carries it. Additive/idempotent: `CREATE TABLE IF NOT EXISTS`. |
| v54 | Maintainer messages and Board roles from the Console, proven by a passkey (2026-10-04). Three new tables: `maintainer_passkeys` (each WebAuthn credential the maintainer enrolled: its id, COSE public key, algorithm, sign count, label, who enrolled it, `pending`/`active`/`revoked` state, the end of its quarantine, its times, and `flagged_at` when its sign count went backwards), `maintainer_bootstrap` (the SHA-256 of each one-time host code that admits the first passkey, its expiry, which credential redeemed it, and `failed_attempts`, the wrong-code guesses that burn it at five) and `maintainer_nonces` (spent challenge nonces, kept 7 days past their payload's expiry so a clock step back cannot reopen one). `coordination_messages` gains `origin` (`agent`, or `maintainer` for a message the daemon verified from a passkey signature), `maintainer_proof` (the signed payload, authenticatorData, clientDataJSON, signature and passkey label, so a stored message can be re-verified) and `repudiated_at`. The challenge MAC key is the meta row `maintainer_secret_v1`. All three tables and the meta key stay out of logical exports (credentials of this deployment); a physical backup carries them. Additive/idempotent: `CREATE TABLE IF NOT EXISTS`, and the message columns are added only when missing. |
| v55 | Board session names (2026-10-05). `coordination_agents` gains `name` (what the board shows for the row), `name_source` (who set it: `agent` — `memory_agents(action="update", name=...)` — over `harness` — the shim, from the title Claude Code or Codex already shows for the session — over `title` — a `memory_session_title` rename of the row's session; `''` means unnamed), `name_set_at` and `harness_name` (the newest harness title, kept while an agent name outranks it), plus a partial index on `episode` for the retitle path. An unnamed row reads as its label and the first 8 characters of its id. Additive/idempotent: the columns are added only when missing. |
| v56 | Review-queue judge votes (2026-10-17). `edge_proposals` gains `judge2_verdict`, `judge2_confidence`, `judge2_model`, `judged2_at`, `judge2_relation`, `judge2_served_model` and `judge2_policy`: the link judge's second opinion beside its first (`link_judge_two_vote`, shadow by default). `entity_proposals` gains `judge2_served_model`, `judge2_policy`, `judge3_verdict`, `judge3_confidence`, `judge3_model`, `judged3_at`, `judge3_served_model` and `judge3_policy`: the merge judge's third opinion on a row whose first two disagree (`judge_tiebreak_mode`, shadow by default), and for each later vote the model its endpoint reported serving and that endpoint's judging-policy fingerprint. Both proposal tables gain `judge_served_model`: the model the first opinion's endpoint reported serving (`judge_model` is the configured name; the served name lived only in the judging memo, which every refresh prunes to pending rows). `merge_decisions` gains `votes` (JSONB): room for the judge votes a merge or junk proposal carried when it was decided, kept on the FK-free audit row because an accepted merge CASCADE-deletes the proposal with its votes; nothing writes it yet. All nullable; NULL = not asked (or, for a served model, not reported; for `votes`, no snapshot), the pre-v56 behaviour. Additive/idempotent (`ADD COLUMN IF NOT EXISTS`). |
| v57 | Documents and CMS counters in the bank (2026-10-23). Ingested documents (`document_ingest` / `document_search`) move from the chromadb store under `<data_dir>/chromadb` into the `reference_chunks` table: chunk id (unchanged md5 of source, chunk index and text head), `source`, `chunk_index`, `text`, `embedding vector(1024)`, `metadata` (the chromadb metadata dict verbatim), `ingested_at` and `created_at`. Search is exact (`ORDER BY embedding <=> q, id COLLATE "C"`, no approximate index), so equal inputs serve equal results in one order. A v57-era Python daemon starting on a bank without the `reference_chroma_import` meta marker copies an existing chromadb store in once, committing page by page and writing the marker last, idempotently (`ON CONFLICT DO NOTHING`), reading a temporary copy so the store on disk stays byte-identical; vectors of another dimension are embedded again. Backups and transfers carry the documents inside the bank; for an old Docker backup whose documents are only in its state archive, [import them on a separate machine](#recover-documents-from-an-old-backup). File mode has no document store (a deprecation: file mode retires with the Rust cutover, decision D1). The same bump adds `cms_counters`, one row (`id = 1`) for the CMS counters that `memory_state/weights.pt` holds: `interaction_count`, `logical_turn_count`, `tier_queries`, `tier_hits` and `surprise_history` (per band, JSONB), `consolidation_events` (JSONB), `preset_name` and `updated_at`; storage mode writes it on every save instead of the file, and a start on a bank without the row imports an existing `weights.pt` (or its `.bak`) and renames it `*.imported`; a file newer than an existing row is imported only when it counts at least as many interactions. It is bank-local (not exported), like the file was. Additive/idempotent. |
| v58 | When each principal last connected, and the tokens the daemon refused (2026-10-30). Two new tables: `principal_activity` (one row per principal name, stored or environment — `PSEUDOLIFE_MCP_TOKENS` entries and `default` for `PSEUDOLIFE_MCP_TOKEN` — with `last_seen_at`, its last accepted request) and `rejected_bearers` (a refused bearer's first 8 hex SHA-256 characters as `hash_prefix`, never the token, with its `rejections` count and `first_seen_at` / `last_seen_at`; at most 1000 rows, none older than 90 days). The daemon keeps both in memory and writes them at most once a minute. `pseudolife-mcp invite --list` shows them (a last-seen column for every principal and a refused-tokens section; JSON `last_seen_at` and `rejected`), and `pseudolife-mcp doctor` prints the client's own `token_sha256_prefix` to match against. Serving telemetry of this daemon: both tables stay out of logical exports. Additive/idempotent: `CREATE TABLE IF NOT EXISTS`. |
| v59 | Whose principals are the bank owner's, and the tables for Console sign-in (2026-11-02). `principals.owned` (`BOOLEAN NOT NULL DEFAULT TRUE`): every stored principal is the owner's unless `pseudolife-mcp invite --someone-else` made it someone else's; the migration marks every existing row the owner's, so an existing install needs no step. With the new config key `coordination.not_owner_principals` for environment principals, it decides whose mail the Console's Board shows: a token of the owner's sees the board metadata (never bodies) of all the owner's sessions, and any other token its own. `invite --list` gains an owner column. Two new tables, `console_sessions` (a signed-in browser: the SHA-256 of its token, the principal it acts as, what issued it and how, created, last used, expiry and revocation times) and `console_signin_codes` (a one-time sign-in code's SHA-256, the principal, issuer and origin it was issued for, its expiry and use), which `pseudolife-mcp console` and the Console's sign-in use (see [Signing in to the Console](#signing-in-to-the-console)); both are credentials and stay out of logical exports. `maintainer_passkeys.signs_in_as`: the principal a passkey will sign in to the Console as, filled once from the key's own `enrol` or `add` event in the board's audit log, and empty where retention pruned that event; a Console enrolment records it, and the passkey sign-in signs in as it (see [Signing in to the Console](#signing-in-to-the-console)). Additive/idempotent: guarded `ADD COLUMN` and `CREATE TABLE IF NOT EXISTS`. |
| v60 | The host a board session runs in (2026-12-10). `coordination_agents` gains `host_kind` (`t3` for a session T3 Code runs, otherwise NULL), `host_thread_id` and `host_env` (the T3 thread and environment ids of the route the row was admitted to, never shown to another principal), `host_generation` (`BIGINT NOT NULL DEFAULT 0`: raised each time the row is admitted to a different route, never lowered) and `host_refused` (why a T3 row holds no route, shown only to the row's own principal), filled when the shim attaches a session and cleared when it attaches without a host. Existing rows read as no host, so nothing changes for them until their shim is updated. Additive/idempotent: guarded `ADD COLUMN`. |
| v61 | T3 rings (2026-12-10). `coordination_agents` gains `ring_mode` (`TEXT NOT NULL DEFAULT 'listener'`; `t3` once a T3 Code session confirms the board may ring it through T3, back to `listener` on a withdrawal), `executor_env` and `executor_suspended` (the T3 environment a session may run `t3 thread send` in, and whether its claims are suspended after a fault), and the turn-order columns `t3_stand_down`, `t3_reported`, `t3_failed_attachment`, `t3_attachment`, `t3_attach_gen`, `t3_opened_at`, `t3_turn`, `t3_end_turn`, `t3_end_gen` and `t3_end_at`. `coordination_wakes` gains the T3 ring columns: `route` (`t3` for a ring carried by `t3 thread send`, otherwise NULL or `listener`), `host_state`, `origin_agent_id`, the claim (`claimed_by`, `claim_token`, `claimed_at`, `claim_until`, `claim_generation`), the retry clock (`host_attempts`, `retry_at`, `server_backoff`), the fence (`spawned_at`, `fence_attachment`, `fence_generation`, `fence_attached`, `fence_turn`, `fence_running`), the hourly send cap (`cap_env`, `cap_thread`, `cap_reserved`, `cap_charged`) and the outcome (`sent_at`, `host_run_id`, `host_error`, `unattended_at`), with the partial index `coordination_wakes_t3_idx` on T3 rings. Existing rows read as listener rows and listener rings, so nothing changes for them until their shim is updated. Additive/idempotent: guarded `ADD COLUMN` and `CREATE INDEX IF NOT EXISTS`. |
| v62 | The project a session belongs to (2026-12-11). `client_sessions` gains `project`: the project name the session-start hook sent, case-folded and never a path, kept from the session's first registration that sent one, with the partial index `client_sessions_project_idx` on rows that have one. The briefing shows a lesson in that project's later sessions when the lesson's `episode:` provenance reaches one of the session's episodes, whatever its score against the project name. Existing rows read as no project until their session registers again, so their lessons keep the score rule. A lesson a dream learned from a batch of outcomes counts as a project's only when every outcome in the batch named its episode and the whole batch was the project's, so batch lessons learned before v62 never do. Additive/idempotent: guarded `ADD COLUMN` and `CREATE INDEX IF NOT EXISTS`. |
| v63 | Independent link support (2026-12-31). `edges.has_unrecorded_support` records whether a link also came from an assertion without a recorded note. Adding the column leaves older rows NULL. A repeat or merge checks the existing sources before adding new ones. A link with no recorded notes keeps its independent support. An older link with recorded notes keeps the previous forgetting rule because the bank cannot tell whether it once had other support. |

Later additions that write into these tables without new DDL are listed
with the feature that added them rather than as schema milestones:
`memory_outcome(used_ids=[...])` (2026-09-05; every in-window serving event
credited since 2026-09-08) labels served entries under
`used_via="outcome"`; see the memory-model guide.

The entity-kind backfill (`evals/apply_entity_kinds.py --apply`) was a
frozen Python tool, deleted on 29 November 2026 with the other frozen
Python evals. After it ran, the daemon had to be restarted for inference
to take effect: it caches the entity-kind map for the life of its process.

A kind set by hand was locked against later classifier runs:
`evals/apply_entity_kinds.py --apply` overlaid the model's labels onto the
existing table rather than replacing it, so a re-apply never reverted a
deliberate marking. The R@10 figures behind the v25 swap, and the rest of
the shootout, are in
[Benchmarks — embedding backbone](benchmarks.md#embedding-backbone--chosen-on-our-own-corpus).

### Extension schemas

A fork or downstream customization that adds its own tables should not
consume the next integer `schema_version` — that number belongs to this
repository's migration ladder, and claiming it guarantees a collision with
the next upstream release. The sanctioned pattern instead:

- **A namespaced marker key**: store the extension's lineage under its own
  `meta` key ending in `_schema_version` (for example
  `myext_schema_version = "v34-myext"`), leaving the integer
  `schema_version` untouched. Keys with this suffix are build-owned:
  the logical export/import skips them exactly like `schema_version`
  itself, so a marker never travels into a bank whose build does not
  provide the extension.
- **Additive, idempotent DDL** (`CREATE TABLE IF NOT EXISTS`, `CREATE OR
  REPLACE FUNCTION`, `DROP TRIGGER IF EXISTS` + `CREATE TRIGGER`) applied
  after upstream's `ensure_schema` tail, so daemon startup converges on
  the same shape regardless of what version it last ran.
- **Explicit enumeration**: add the extension's tables to the
  transfer CLI's `EXCLUDED_TABLES` (so ordinary bank transfer neither
  moves nor blocks on them; an export refuses a public table it has no
  policy for); give them their own portable format if their
  data needs to travel.

Upstream migrations stay unaware of extensions by construction — an
extension that follows this pattern rebases cleanly across upstream
schema bumps, and an upstream bank that has never seen the extension
simply carries no marker.
