### Fixed (2026-12-16 — Codex board access after resume)
- Resumed Codex board calls briefly retry a busy saved address while the previous shim releases it. The call keeps the same address and can complete without asking again. When a retry is still pending, a short-deadline listing leaves time to return a reduced roster with a warning. Ordinary memory calls remain available.
