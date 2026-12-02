# Secure MCP Tunnel access from ChatGPT (retired)

Pseudolife no longer sets up, runs, checks or updates a Secure MCP Tunnel for
a ChatGPT developer app. `pseudolife-mcp tunnel`, in every form, changes
nothing, exits 2 and prints this machine's cleanup; the installers refuse
`--tunnel` / `-Tunnel`. To reach the bank from another machine, see
[Sharing one bank across machines](remote-bank.md).

If an earlier release set up a tunnel on a machine, remove it by hand, in
this order. `<profile>` is the profile name, `dot` unless you chose another.

## Revoke its access

Deleting local files does not revoke anything, so do this first:

1. Delete the restricted runtime key the tunnel used, on the
   [OpenAI API keys page](https://platform.openai.com/settings/organization/api-keys).
2. Delete the tunnel on the
   [OpenAI tunnels page](https://platform.openai.com/settings/organization/tunnels).
3. Remove the ChatGPT developer app that uses it
   ([ChatGPT apps](https://chatgpt.com/plugins)).

Keep any of these another machine still uses, such as a tunnel you moved to
another host.

## Autostart and private storage

Remove the autostart, if `tunnel service install` registered one; this also
stops the tunnel it runs. Use the service manager's own commands:

- **Linux, user service:**
  `systemctl --user disable --now pseudolife-tunnel-<profile>.service`, then
  delete `~/.config/systemd/user/pseudolife-tunnel-<profile>.service` and run
  `systemctl --user daemon-reload`.
- **Linux, root service** (`--system-service`):
  `systemctl disable --now pseudolife-tunnel-<profile>.service`, then delete
  `/etc/systemd/system/pseudolife-tunnel-<profile>.service` and run
  `systemctl daemon-reload`.
- **Linux lingering:** if you enabled it only for the tunnel (`--linger`),
  `loginctl disable-linger`.
- **macOS:** `launchctl bootout gui/$(id -u)/pseudolife-tunnel-<profile>`,
  then delete `~/Library/LaunchAgents/pseudolife-tunnel-<profile>.plist`.
- **Windows:** `schtasks /End /TN pseudolife-tunnel-<profile>`, then, even if
  it says the task is not running,
  `schtasks /Delete /TN pseudolife-tunnel-<profile> /F`.

A machine still on the retired Python client can instead run that client's
`pseudolife-mcp tunnel service remove --profile <profile>` (with the
`--profile-dir` and `--system-service` the service was installed with). While
such an autostart is registered, a move to the native client refuses and
names the service and these commands; once it is gone, move the client with
`PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update --clients-only`. On a
machine already on the native client, `update` warns about the leftover
service and prints the same commands.

A tunnel still running without an autostart, in a terminal or in the
background from `tunnel start`, stops when you end its `tunnel run` process
and the tunnel-client process it started.

Then delete the profile directory: `~/.pseudolife-mcp/tunnel` (on Windows
`%USERPROFILE%\.pseudolife-mcp\tunnel`, or `$env:USERPROFILE\.pseudolife-mcp\tunnel`
in PowerShell). It holds the saved profiles, the runtime keys, logs, the
downloaded tunnel-client and the Python client's service records
(`pseudolife-tunnel-<profile>.service-owner`). A `--profile-dir` you chose
may hold other files, so there delete only the tunnel's: `<profile>.profile.json`,
`<profile>.key`, the other `<profile>.*` records and logs, `tunnel-client-v*`
and `.bridges`.

While the default directory still holds anything, `pseudolife-mcp doctor`
and `update` name it as left from the retired command, from its listing
alone. Until it is deleted, `update` also reads the process records in it,
so it keeps the client runtime a still-running tunnel uses.
