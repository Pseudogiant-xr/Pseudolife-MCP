# Troubleshooting

What to check when an install does not work, by symptom. Part of the
[user guide](../../README.md#documentation).

## Start here

Two commands say most of what is wrong:

```bash
pseudolife-mcp doctor
curl http://127.0.0.1:8765/health
```

`doctor` checks the client, the daemon it reaches and each agent's
registration, and prints a report that contains `"ok": true` when all is
well. `ok` is `false`, and `recovery` says what to do, also when:

- no dream can reach an extractor (`dreams`): notes are kept, but no facts
  are drawn from them;
- Codex has neither the plugin nor the folder of the installed hooks
  (`pseudolife/hooks` in the Codex home), although you allowed them or its
  configuration still names files in that folder (`codex_hooks`);
- the folder of Claude Code's plugin is gone (`claude_code_hooks`).

Without its hooks, an agent's sessions start without a memory briefing.

A machine that you set up without an extractor or without hooks stays
`"ok": true`, and the line says so. If an agent has no hooks and `doctor`
cannot tell whether you wanted them, `ok` also stays `true`, and the line
gives both ways on. For Codex you can record the choice: run the installer
with `--codex-hooks skip` (`-CodexHooks skip` on Windows).

`/health` needs no login. It reports the daemon's `version`, the
schema version, the storage backend, whether a token is required, and
`persist_errors`: the number of saves that failed to reach PostgreSQL. If
that is not zero, read `docker logs pseudolife-mcp-daemon`.

An installer that stops names what it found and the fix:
[Installer refusals](install-and-move.md#installer-refusals).

## The daemon

- **A port is already in use.** The stack uses `127.0.0.1:8765` (the
  daemon) and `127.0.0.1:5433` (PostgreSQL). The installer has no
  setting for either number and checks both before it changes anything.
  Where a Compose override publishes the daemon on another port, the
  installer waits for it at the address that Docker reports. If the
  installer says that a port belongs to another service, stop or
  reconfigure that service and rerun. If a port is taken but no service
  answers on it, the installer waits up to 70 seconds for it to become
  free. If it then says that no service answered on the port, a service
  that stopped a moment ago most likely held it: rerun in about a minute.
- **The first install is slow or large.** The daemon downloads about
  2.5 GB of models once, before its first start, into a Docker volume of
  their own. The `sidecar` extractor adds a model of about 5.3 GB in another
  volume. The installer shows how far each download is. Later starts download
  nothing. If the sidecar downloads its model again, its volume was removed,
  for example by `docker volume prune -a`.
- **The daemon is unreachable after `wsl --shutdown`** (Windows). The
  forward of the host port is gone: `docker restart pseudolife-mcp-daemon`
  sets it up again.
- **Docker takes too much memory** (Windows). The WSL2 virtual machine
  (`Vmmem`) claims up to about half of the host's memory by default. Copy
  `ops/wslconfig.example` to `%USERPROFILE%\.wslconfig`, set `memory=`,
  then run `wsl --shutdown`
  ([Windows / WSL2 memory](configuration.md#windows--wsl2-memory-docker-tier)).
- **A session starts with "some facts, world facts, lists or lessons are
  still stored under names an older version gave them".** The Python daemon
  (0.27.0 and older) stored names with a few characters, such as the micro
  sign, differently. Each start corrects them; this one failed and changed nothing.
  Your memory works as it did before the update. Restart the daemon to try
  again. If the notice stays, report it with the line of the daemon's log that
  begins with `old names:`. That line names no fact.
- **Something you had removed shows once more after an update from an older
  release.** This can happen once under a name with such a character, when the
  correction succeeds. Forgetting it again removes it for good.
- **Your computer uses a proxy.** A daemon at `127.0.0.1` or `localhost`
  needs no `NO_PROXY`: the client, the installers, the session hooks and the
  checkout restore scripts ask it directly. Up to 0.34.0 they asked through
  the proxy, which cannot reach it. An app connected over HTTP instead of
  through the client makes its own requests, by its own proxy rules, and so
  does a `curl` that you run yourself. A daemon at any other address is asked
  by the proxy settings of your environment, `NO_PROXY` included, and `doctor`
  says whether the proxy is used.
  The daemon follows the same rule when it asks a model for a dream: a server
  at `127.0.0.1`, `localhost` or `host.docker.internal`, or the stack's own
  `pseudolife-extractor`, is asked directly, and any other by the proxy
  settings of the daemon's environment. Up to 0.35.0 the daemon asked all of
  them by those settings, so dreams failed until `NO_PROXY` named the server.
- **The installer or the client refuses a lite bank.** The lite tier is
  retired. Move the bank with
  [Move a lite bank to Docker](configuration.md#move-a-lite-bank-to-docker).

## No facts appear

Agents store notes, but no current facts appear on their own. `/health`
has an `extractor` field that says why:

- `"none"`: no extractor is configured, so new memories wait and
  `memory_fact_set` is the only way to write a fact. Rerun the installer
  with `--extractor sidecar` (Windows: `-Extractor sidecar`) or another
  mode ([Dreaming](dreaming.md#extractor-modes-and-dreamer-models)).
- `"disabled"`: dreaming is switched off in the configuration.
- `"stalled"`: an extractor is configured, but live dreams get no usable
  answer from it, or a setting it needs is missing. The `stall` object gives
  the reason, the times, the `cause`, and a `line` that says what failed and the one fix.
  `memory_dream(action="status")` adds the URL and the user names in its
  `stall_line`. For the reason `login_expired`, the extractor's CLI is
  signed out, or a hosted endpoint rejected its key: sign in again on the
  machine that runs the CLI shim with `claude auth login` (or `claude`,
  then `/login`), or `codex login` for Codex. More:
  [When dreaming stalls](dreaming.md#when-dreaming-stalls).

## The Console

- **The sidebar says "Daemon unreachable".** The browser got no answer
  from `/health`: see [The daemon](#the-daemon).
- **The Console asks you to sign in.** The daemon requires a token, as
  every install by the installer does. Run `pseudolife-mcp console` on the
  daemon's machine. It opens the Console with a one-time link and asks you
  to confirm the sign-in; where there is no browser, it prints a link and
  a short code. The command also works on any other machine that uses this
  bank, once `pseudolife-mcp maintainer setup` has given the Console an
  HTTPS address. Pasting the daemon's token under "Advanced" still works
  ([Signing in to the Console](configuration.md#signing-in-to-the-console)).

## An agent does not see the tools

- **Check the registration.** `claude mcp list` should show
  `pseudolife-memory` as connected. `codex mcp list` should list it as
  `enabled`; Codex does not test the connection there. In a folder that
  you have not trusted, Claude Code shows `Not checked` instead. If the
  server is missing or failing, run `pseudolife-mcp doctor`. Only a
  registration that speaks HTTP directly needs the full address
  (`http://127.0.0.1:8765/mcp`, with the `/mcp` path) and a bearer header
  of its own; the installer's registrations run the `pseudolife-mcp`
  client, which reads a token file.
- **The first call after a start is slow.** The daemon loads its search
  model in the background when it starts, so a very early first call can
  take longer.
- **A session starts with "the memory daemon refused this machine's
  token".** [Restore the affected app's login](remote-bank.md#troubleshooting).
  A paired name needs `--replace` for a new code. Redeeming it invalidates
  the old token for every app using that name.
- **The tools vanish after an upgrade, or the client's log says
  "Connection closed"**, with a registration that still runs the retired
  Python client: rerun the installer, which moves the registration to the
  native client.
- **A "removed tools" notice in a resumed session is not an outage.** The
  transcript of a resumed session can hold a longer list of tools than the
  current [toolset tier](configuration.md#toolset-tiers) serves. That is
  a filter on what is listed, not a lost connection. Make one
  `memory_search` call before you conclude that the server is down.

## Claude Desktop

Claude Desktop starts the client with almost none of your environment, so
its entry in `claude_desktop_config.json` has to carry everything the
client needs ([Claude Desktop](providers.md#claude-desktop)).

- **The server does not start.** The reason is at the bottom of
  `mcp-server-pseudolife-desktop.log` (`mcp-server-pseudolife-memory.log`
  for an entry that was not renamed yet) in the app's log folder:
  `%APPDATA%\Claude\logs` on Windows, `~/Library/Logs/Claude` on macOS.
- **The log says that the daemon "requires bearer authentication … and
  this shim has no credential configured".** The entry has no token file.
  Rerun the installer:
  - for a bank on this computer, name `claude-desktop` and every other app
    you use in its `--client` list;
  - for a bank on another computer, name `claude-desktop` alone,
    [with its own token file or pairing code](remote-bank.md#with-the-installer-client-only-path).

  Then quit the app fully and start it again.
- **The log says "unhandled errors in a TaskGroup".** That message comes
  from the retired Python client. Rerun the installer, which registers the
  native client.
- **The config file is not where you expect.** On the Windows Store build,
  `claude_desktop_config.json` is under
  `%LOCALAPPDATA%\Packages\Claude_*\LocalCache\Roaming\Claude\`.
