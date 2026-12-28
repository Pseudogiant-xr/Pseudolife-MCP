### Changed (2026-12-28 — The extractor shims answer programs, and keep their files to your account)

- **The Claude and Codex extractor shims answer the daemon and command-line
  tools, not browsers.** The daemon works as before under every address you
  configured, and nothing needs to be set. To look at a shim's `/health`
  yourself, use `curl`. A client of your own that sends browser-like headers
  reaches the shim by the computer's IP address or `localhost`; under another
  name the shim's answer says so. The retired
  Python daemon sends such headers too; the current daemon does not.
- **Each call's system prompt goes to the CLI in a temporary file only your
  account can read**, removed when the call ends. The shim's log is your
  account's only as well.
- **`pseudolife-mcp extractor-shim config` and the autostart installers write
  the settings file (`ops/.env`) for your account only.** The file is replaced
  instead of rewritten, so your account must be able to write to its folder; if
  it cannot, the command says so.
- The Python runners in a checkout serve the same clients and keep the prompt
  and the log the same way; on Linux and macOS, `ops/.env` too.
