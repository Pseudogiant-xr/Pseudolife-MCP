| Item | Phase | Status | Rust | Evidence |
|---|---|---|---|---|
| receive | 1/4 | ported | served | Board harness scenarios: mail, console, mixed; includes `wait_seconds` (W2-F). The `ack` flag (#754) was compared over MCP by #777's `mcp-tools` run and over REST in the scheduled run of 13 November 2026 (run 43414735492), without a difference. W2F-MAIL-PACING applies |
