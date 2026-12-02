### Removed (2026-12-02 — the ChatGPT tunnel command is retired and now tells you how to remove an old setup)
- `pseudolife-mcp tunnel` no longer sets up, runs, checks or updates a Secure
  MCP Tunnel for a ChatGPT developer app. Every form, `--help` and the
  vendor client's `tunnel shim` included, changes nothing, exits 2 and prints
  this machine's manual cleanup: revoke the runtime key, the tunnel and the
  ChatGPT app on their OpenAI and ChatGPT pages, remove the autostart with the
  service manager's own commands, and delete `~/.pseudolife-mcp/tunnel`.
  [Tunnels](docs/guide/tunnels.md) now holds only that cleanup.
- An autostart an earlier release registered now fails each time it starts,
  and systemd and launchd keep restarting it (systemd every 5 seconds) until
  you remove it. A move to the native client still refuses while one is
  registered and names how to remove it; on the native client, `update` warns
  about it.
- `doctor` and `update` no longer read saved tunnel profiles or refresh a
  running tunnel. While `~/.pseudolife-mcp/tunnel` still holds anything, each
  reports one `tunnels` / `tunnel` entry with state `retired` pointing at
  `pseudolife-mcp tunnel` for the cleanup; it reads only the directory
  listing and does not fail the update.
- An updater that refreshes saved tunnels itself (the native client 0.22 to
  0.24, or the Python client) runs this release's `tunnel update`, which now
  refuses. While a tunnel process record is saved (native client) or a tunnel
  runs (Python client), that one update therefore reports its tunnel step
  failed and exits 5, after the new client is already installed; the next
  update runs this release's steps and passes.
- The installers' `--tunnel` / `-Tunnel` refusal now says the tunnel was
  retired and nothing was changed, and the install summary no longer offers
  ChatGPT access.
