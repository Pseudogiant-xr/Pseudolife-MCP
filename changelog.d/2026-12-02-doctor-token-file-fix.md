### Fixed (2026-12-02 — `pseudolife-mcp doctor` names the fix for a refused token file)
- When `pseudolife-mcp doctor` cannot use the token file that the shell or a
  client registration names in `PSEUDOLIFE_MCP_TOKEN_FILE`, its recovery now
  gives the fix for the reason the credential check gave, the same fixes as
  the shim's startup refusal: restore a missing file, `chmod 600 '<file>'` on
  Linux and macOS or the PowerShell `icacls` commands on Windows for a file
  others can read, write only the token for a malformed one, or point the
  setting at another owner-only file. It no longer gives an installer rerun
  as the general fix, since the installer rewrites only a file that is
  already owner-only. A path that holds the configured inline token is never
  printed. What doctor checks is unchanged.
