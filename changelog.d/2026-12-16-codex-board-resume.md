### Fixed (2026-12-16 — Codex board access after resume)
- Resumed Codex board calls briefly retry a busy saved address while the previous shim releases it. The call keeps the same address and can complete without asking again. A still-busy board is reported explicitly, and ordinary memory calls remain available.
