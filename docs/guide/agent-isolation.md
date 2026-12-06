# Running agent sessions under a separate account

Coding agents (Claude Code, Codex) that work on this repository run its test
suite, and until 2026-10-04 that meant holding the bank owner's Postgres
password. This page covers the two halves of keeping agents away from the
bank's keys: a **test login** that cannot open the bank, and a **separate,
standard Windows account** for the agent sessions, so they cannot read the
maintainer's files, Docker, or `ops/.env` at all.

- [Why](#why)
- [The test login: `pseudolife-mcp test-login`](#the-test-login-pseudolife-mcp-test-login)
- [What the agent account gets, and what stays with the maintainer](#what-the-agent-account-gets-and-what-stays-with-the-maintainer)
- [Setting up the agent account (Windows)](#setting-up-the-agent-account-windows)
- [WSL and Docker Desktop](#wsl-and-docker-desktop)
- [The second machine (remote suites)](#the-second-machine-remote-suites)
- [Verifying it, as the agent account](#verifying-it-as-the-agent-account)
- [What this does not cover](#what-this-does-not-cover)

## Why

The bundled Postgres (`pseudolife-mcp-postgres`, `127.0.0.1:5433`) serves
the production bank (`pseudolife_memory`) and the test suite's per-run
databases. Both used one role, `pseudolife`, the server's superuser, and
one password, `POSTGRES_PASSWORD` in `ops/.env`. The suite read that file
(and the full-run refusal told every session to copy it into its
worktree), so any agent that ran tests held the bank owner's password.
`ops/.env` also holds `PSEUDOLIFE_MCP_TOKENS`, the bearer tokens of the
operator principals.

With database-owner access an agent could rewrite any memory, and run the
operator commands that open the bank directly (`invite`, `lease break`,
`board-audit`, and the maintainer-passkey commands `pseudolife-mcp
maintainer setup`, `enrol-code`, `confirm`, `revoke`, `reset` and `list`).
Those need nothing but that access.

## The test login: `pseudolife-mcp test-login`

```bash
pseudolife-mcp test-login create          # once, on the daemon host, as the maintainer
```

Run it where the owner credentials already are. On a Docker install it runs
`psql` inside the `pseudolife-mcp-postgres` container over the container's
local socket, as the container's own superuser, so the host never handles the
owner's password. For a server elsewhere, pass `--admin-url <superuser URL>`
instead: leave the password out of the URL and libpq reads `PGPASSWORD` or
`~/.pgpass`; an error never prints it. It refuses before changing anything
when that connection is not a superuser. Idempotently, it:

| What | Why |
|---|---|
| Creates or resets the role `pseudolife_test`: `LOGIN CREATEDB`, not superuser, no `CREATEROLE`, `REPLICATION` or `BYPASSRLS`, every role membership revoked | It can create, reset and drop the databases it creates, which is everything the suite does on the server, and nothing else |
| `REVOKE CONNECT ON DATABASE pseudolife_memory FROM PUBLIC` (and from the role); also the container's `POSTGRES_DB` and any `--bank DB` | The login cannot connect to the bank. Its owner keeps `CONNECT` as owner, and on the Docker tier the daemon connects as that owner. When a role connected to the bank now, or the user `PSEUDOLIFE_MCP_DATABASE_URL` names (when that shell has it), reaches the bank only through `PUBLIC`, it refuses before any change and names the `GRANT CONNECT` to run first. Without that variable it says the daemon user was not checked: a daemon that is down and reaches the bank only through `PUBLIC` is not seen. `--role` naming that user is refused (so only when the shell has the URL). The role changes run as one transaction |
| Installs (and updates) `vector` in `template1` | pgvector does not mark its extension trusted, so `CREATE EXTENSION vector` needs a superuser. `CREATE DATABASE` copies `template1`, so the login's databases already have it and the schema's `CREATE EXTENSION IF NOT EXISTS` skips |
| Hands leftover run databases (`pseudolife_memory_test_<pid>`, `pseudolife_memory_bench_..._<pid>`: the names the suite's prune drops) to the role with `ALTER DATABASE ... OWNER TO`, printing each | A hard-killed run as the bank owner leaves one the login could not drop. Nothing else changes owner. Until then, a run whose name is such a leftover is refused with one line naming the `DROP DATABASE` to run as its owner |
| `REVOKE CONNECT ON DATABASE template1 FROM PUBLIC` | A session connected to `template1` makes every `CREATE DATABASE` that copies it fail, the owner's after a restore's `DROP` included. Copying a template needs no `CONNECT` on it, so the login still creates its databases; the superuser keeps access |
| Writes `~/.pseudolife-mcp/test-pg.env`, owner-only: `PSEUDOLIFE_TEST_PG_USER`, `PSEUDOLIFE_TEST_PG_PASSWORD` | The suite reads it before `ops/.env`, so no checkout needs `ops/.env` |

It prints each change. A second run re-applies the file's password (running
suites keep working); `--rotate` draws a new one. When the role already exists
and the file is missing (another account, or a lost file), it refuses unless
`--rotate`, since a new password stops every other copy of the file: copy the
current file instead. The server is sent only the password's SCRAM-SHA-256
verifier, never the password. It also lists other databases `PUBLIC` may still
connect to: the test login holds no table privileges in a database it does not
own, and `--bank DB` closes one. After upgrading the Postgres image, run it
again to update `vector` in `template1`.

A bank restore (`ops/restore.ps1 -Apply`, `ops/restore.sh --apply`)
recreates the database, and a plain dump carries no database-level grants,
so the restore scripts revoke `CONNECT` from `PUBLIC` again right after
`CREATE DATABASE`, before the replay; a rehearsal does the same to its
scratch copy, `pseudolife_restore_rehearsal`, and stops if it cannot. The
revoke runs on every restore, with or without a test login: a custom role
that reached the bank only through `PUBLIC` loses `CONNECT` and needs a
`GRANT CONNECT` after the restore. Re-running `test-login create` after
a restore is the check: it reports the bank as "already closed to PUBLIC".

Who runs it:

- **The installers, only when asked.** `ops/install.ps1 -TestLogin` or
  `ops/install.sh --test-login` runs it once the stack is healthy (a failure
  there only warns). Use that, or the command by hand, on a machine where
  someone runs the test suite against the bundled server, as a contributor
  or an agent account does. An install that only uses its bank has no need
  for a password login that can create databases.
- **A checkout deploy** (`ops/update.ps1` / `ops/update.sh`) runs it too,
  since only a contributor's host deploys from a checkout. It does so when
  this account has no login file, the bundled Postgres container runs on the
  host and this account's suite connects to it. A host whose suites use a
  separate test server, like one whose bundled Postgres holds the live bank,
  is skipped; a match on the suite's default port alone asks at a terminal,
  default no, and otherwise skips. It never runs with `--rotate`, and
  `-NoTestLogin` / `--no-test-login` skips it.
- **A release update** (`pseudolife-mcp update`) never runs it: an end
  user's server gets no password login that can create databases.

The suite logs in with the first of:

1. `PSEUDOLIFE_TEST_PG_PASSWORD` (as `PSEUDOLIFE_TEST_PG_USER`, else the
   bank owner `pseudolife`);
2. the test login file (`PSEUDOLIFE_TEST_PG_LOGIN_FILE`, else
   `~/.pseudolife-mcp/test-pg.env`);
3. `POSTGRES_PASSWORD` from the checkout's `ops/.env`, as the bank owner;
4. the compose default password.

Whichever of these logs it in as the bank owner (an exported
`PSEUDOLIFE_TEST_PG_PASSWORD` beats the login file), the run still works and
prints one line naming the source and `test-login create`.

`PSEUDOLIFE_TEST_DATABASE_URL` (CI's form) still overrides all of it.
`ops/wsl-suite.ps1` sends WSL runs the login file and, when there is one,
no longer copies `ops/.env` into WSL.

## What the agent account gets, and what stays with the maintainer

| The agent account gets | Stays with the maintainer's account |
|---|---|
| Its own checkout of the repository (a clone in a folder it owns or is granted), with no `ops/.env` | The deployment checkout with `ops/.env` (the owner's password, the operator tokens) |
| Its own Claude Code / Codex installs, logins and client configs | Docker Desktop (membership of `docker-users`), the compose stack, the daemon, backups, `pseudolife-mcp update` |
| Its own principal and bearer token: `pseudolife-mcp invite` by the maintainer, `pseudolife-mcp pair` by the agent account | `pseudolife-mcp invite`, `lease break`, `lease conductor`, `board-audit`, `test-login create`, and the maintainer passkey and its commands (`pseudolife-mcp maintainer setup`, `enrol-code`, `confirm`, `revoke`, `reset`, `list`) |
| A copy of `test-pg.env` | The owner's password, and anything else in the maintainer's profile |
| Network access to `127.0.0.1:8765` (the daemon, gated by its bearer) and `127.0.0.1:5433` (Postgres, where only the test login works for it) | |

## Setting up the agent account (Windows)

Run these as the maintainer, in an elevated PowerShell. `<agent>` is the new
account's name and `<maintainer>` yours; paths are examples.

1. **A standard local account.** Settings, Accounts, Other users, or
   `net user <agent> * /add` (asks for the password). Do not add it to
   `Administrators` or `docker-users`. Check with `net user <agent>`: its
   local group memberships should be `Users` only.

2. **Its profile is private by default.** A standard account cannot read
   another account's `C:\Users\<name>`: the default ACL grants SYSTEM,
   Administrators and the owner. Keep the deployment checkout (and so
   `ops/.env`) inside your own profile, or give `ops/.env` an explicit
   ACL: `icacls ops\.env /inheritance:r /grant:r "<maintainer>:F" "SYSTEM:F" "Administrators:F"`.

3. **A repository it can work in.** Either a clone it makes itself (from
   GitHub, into its own profile), or a shared folder outside both profiles:

   ```powershell
   New-Item -ItemType Directory C:\work\pseudolife-agent
   icacls C:\work\pseudolife-agent /grant "<agent>:(OI)(CI)M"
   ```

   Clone into it as the agent account. Git refuses a repository owned by
   another account ("dubious ownership"); a clone the agent account makes
   is its own. If you read it from your account, `git config --global
   --add safe.directory C:/work/pseudolife-agent` there. Never share the
   deployment checkout: its `ops/` holds `.env`.

4. **Its own principal.** As the maintainer, on the daemon host:

   ```powershell
   pseudolife-mcp invite agent-desktop      # prints a short-lived, single-use code
   ```

   As the agent account, from its checkout, a client-only install against the
   local daemon (the URL is loopback, so client-only must be explicit):

   ```powershell
   ops\install.ps1 -ClientOnly -DaemonUrl http://127.0.0.1:8765 -Client claude -PairingCode <code>
   ```

   or, with the shim already installed, `pseudolife-mcp pair
   http://127.0.0.1:8765 <code>`. The token is minted on the agent account and
   written owner-only in its profile; only its SHA-256 reaches the daemon. See
   [Sharing one bank across machines](remote-bank.md#adding-a-machine-invite-and-pair).

5. **The test login file.** As the maintainer, `pseudolife-mcp test-login
   create` (once), then give the agent account a copy of
   `~/.pseudolife-mcp/test-pg.env` at its own
   `C:\Users\<agent>\.pseudolife-mcp\test-pg.env`, readable only by it. From
   the elevated prompt:

   ```powershell
   New-Item -ItemType Directory -Force C:\Users\<agent>\.pseudolife-mcp | Out-Null
   Copy-Item $HOME\.pseudolife-mcp\test-pg.env C:\Users\<agent>\.pseudolife-mcp\test-pg.env
   icacls C:\Users\<agent>\.pseudolife-mcp\test-pg.env /setowner <agent>
   icacls C:\Users\<agent>\.pseudolife-mcp\test-pg.env /inheritance:r /grant:r "<agent>:F" "SYSTEM:F"
   ```

   It is the test login's password, not the owner's: it opens no bank. After
   `--rotate`, copy it again.

6. **No secrets in machine-wide environment variables.** User variables
   (`PSEUDOLIFE_MCP_TOKEN` set by the installer, for one) are per account;
   anything under System variables is visible to every account. Check with
   `[Environment]::GetEnvironmentVariables('Machine')`.

## WSL and Docker Desktop

- The Docker engine on Windows answers members of `docker-users` (and
  administrators). Anyone who can reach it can read the bank's volume, so the
  agent account stays out of that group.
- Docker Desktop's setting *Expose daemon on tcp://localhost:2375 without
  TLS* (Settings, General) must stay **off**. With it on, the engine answers
  any local account on that port, `docker-users` or not, and the group
  check above protects nothing.
- Docker Desktop's WSL integration puts a working `docker` command into the
  WSL distributions it is enabled for. WSL distributions are registered per
  Windows account: the agent account installs its own (`wsl --install` as
  that account), and that distribution must not get Docker integration.
  Docker Desktop runs under, and its integration settings belong to, the
  maintainer's account. *Not verified here:* whether Docker Desktop can
  integrate with another account's distribution at all; check with `docker
  ps` inside the agent's distribution (below).
- The agent account's full suites run in its own distribution through
  `pwsh ops/wsl-suite.ps1`, which forwards its `test-pg.env` and copies no
  `ops/.env`. That distribution needs its own `uv`, environment and
  Hugging Face cache (see `ops/wsl-suite.sh`). Reaching `127.0.0.1:5433`
  from WSL needs the networking mode the maintainer's suites already use.
- The suite lock (`~/.pseudolife-mcp/locks/`) is per home directory, so the
  agent account's suites and the maintainer's do not see each other's lock.
  The board lease `full-suite` still mirrors both when each run has a bearer;
  check `pseudolife-mcp lease check full-suite` before a full run, as on any
  shared machine.

## The second machine (remote suites)

`ops/remote-suite.ps1` dispatches a run over SSH with the dispatching
account's key, to the box user in `full-suite.remote`. For agent sessions:

- Give the agent account its own SSH key, for a box user that is **not** in
  the `docker` group (membership there is root-equivalent) and cannot read the
  live stack's checkout or its `ops/.env`.
- That user's suites log in as configured in `env=` or, failing that, as the
  test login in its own `~/.pseudolife-mcp/test-pg.env`. For the box's
  separate test server, as the box's maintainer, give `--admin-url` a
  superuser URL without its password and let libpq read it from
  `PGPASSWORD` or `~/.pgpass`, so it stays off the command line and out of
  the shell history:

  ```bash
  read -rs PGPASSWORD && export PGPASSWORD   # the test server's superuser password
  pseudolife-mcp test-login create --admin-url postgresql://<superuser>@127.0.0.1:<port>/postgres
  unset PGPASSWORD
  ```
- A dispatched run wraps pytest in `sudo systemd-run` for its memory limit,
  and password-free `sudo` for `systemd-run` is root-equivalent (it can run
  any command as root). Such a user is not isolated. Until the launcher can
  use an unprivileged scope (`systemd-run --user`, *not implemented*), keep
  agent-dispatched runs off the box, or run them there without that rule.

## Verifying it, as the agent account

Sign in as the agent account (or `runas /user:<agent> pwsh`) and check:

| Check | Expected |
|---|---|
| `docker ps` | fails: the engine refuses an account outside `docker-users` |
| `docker -H tcp://localhost:2375 ps` | fails: nothing listens there (Docker Desktop's "Expose daemon on tcp://localhost:2375 without TLS" is off) |
| `Get-Content C:\Users\<maintainer>\<deployment checkout>\ops\.env` | access denied |
| `net user <agent>` | local group memberships: `Users` only |
| `pseudolife-mcp board-audit stats` (or any operator command that opens the bank) | fails: no database URL, and no owner password to make one |
| `$env:PGPASSWORD = (Select-String '^PSEUDOLIFE_TEST_PG_PASSWORD=(.*)' ~\.pseudolife-mcp\test-pg.env).Matches[0].Groups[1].Value; python -c "import psycopg; psycopg.connect('host=127.0.0.1 port=5433 user=pseudolife_test dbname=pseudolife_memory')"; Remove-Item Env:PGPASSWORD` (the password goes from the file to libpq, never onto a command line) | `permission denied for database "pseudolife_memory"` |
| `python -m pytest tests/test_pg_conn_reset_files.py -q` in its checkout | passes, with no "as the bank owner" note |
| `pwsh ops/wsl-suite.ps1` (a full suite, in WSL) | passes |
| `pseudolife-mcp maintainer list` | fails: no database URL, and no owner password to make one |

*Not verified on the maintainer's machine:* the Windows account steps and
the exact refusal texts above were written from the platform's documented
behaviour, not run as a second account. The test login itself was verified
on a scratch server of the same image (`pseudolife-pg:18`, PostgreSQL 18.6,
pgvector 0.8.6): it creates its databases, installs the schema, passes a
781-test slice of the PG-backed suite, and is refused by the bank.

## What this does not cover

- The daemon and the Console listen on loopback, so every local account can
  reach them; the bearer token (`"auth": true`) is what limits an account to
  its own principal.
- A test login can still fill the server's disk or exhaust its connections.
- The test login's databases sit beside the bank on one server; a server
  of their own (`PSEUDOLIFE_TEST_PG_HOST_PORT`, as the box does) separates
  them fully.
