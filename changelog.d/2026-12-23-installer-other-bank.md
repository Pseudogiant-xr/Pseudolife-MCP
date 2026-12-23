### Changed (2026-12-23 — The installer leaves an app that is connected to another bank as it is)

- When Claude Code, Claude Desktop, Codex or Gemini CLI is connected to another bank, installing a bank on this machine leaves that app as it is, token file included, and says so in one line with the command that moves it. The other apps are set up as before.
- An app whose settings file cannot be read is skipped, and the installer names the file and the reason. The other apps are set up, unless that file may use their token file too.
- Hook settings that an earlier setup left without a registration are cleared first, with a backup, so reinstalling needs no manual step. They stay when a Claude Code project still uses them.
- A local install refuses `--daemon-url` or `PSEUDOLIFE_MCP_DAEMON_URL` with an address on this machine where the new bank does not answer, before it changes anything, and names `--client-only` for the bank that does.
- A client-only install creates its token file only at a path that no app on this machine uses for another bank. Otherwise it asks for another path before anything changes.
- `pseudolife-mcp connect <url> --read-code --client claude-desktop` also moves a Claude Desktop entry that still has its old name, `pseudolife-memory`. The next installer run for Claude Desktop gives it the new one. For a bank without tokens the command goes without `--read-code`. Every other run leaves that entry as it is and prints the command that fits the bank.
- When the installer puts a new token into the token file of Claude Code or Gemini CLI, it says to close the app and start it again if it is still open.
- When Claude Desktop has an entry under both names and each logs in with a token of its own, the installer leaves Claude Desktop as it is and names the command that gives both one token. The other apps are set up as before.
