### Added (2026-12-31 — Remove the bank's programs and keep the memory) [#2641]
- `pseudolife-mcp uninstall` now also works on the computer that runs the bank. It makes one last backup, then removes the containers, their images, the downloaded models and the Tailscale addresses. Your memory stays in its two Docker volumes, and the output says how to open it again.
