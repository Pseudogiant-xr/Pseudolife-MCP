### Fixed (2026-12-02 — the shim's token-file refusal names the fix for its reason)
- When the daemon requires a bearer and the configured
  `PSEUDOLIFE_MCP_TOKEN_FILE` cannot be used, the native shim no longer tells
  you to rerun the installer so it rewrites the file: the installer's writer
  replaces only a file that is already owner-only, and a client-only install
  never writes it, so the rerun could not fix a file whose permissions or
  owner were the problem. The refusal now names the fix for the reason it
  gives, the same fixes as the configuration guide's "When the shim refuses
  its token file":
  - a missing file: restore it or point `PSEUDOLIFE_MCP_TOKEN_FILE` at the
    file that holds the token; on the daemon's own host, rerunning the
    installer for the client with `PSEUDOLIFE_MCP_TOKEN` set writes it;
  - a file other accounts can read or another account owns:
    `chmod 600 "<file>"` on Linux and macOS, and on Windows the `icacls`
    command from a normal shell (a file an elevated prompt wrote is deleted
    and written again first);
  - a file holding anything but the token, a link or non-file, an unreadable
    file or folder: the one fix for each, and a redirect in a folder above
    it names that folder and its fix.
- Which token files the shim accepts is unchanged.
