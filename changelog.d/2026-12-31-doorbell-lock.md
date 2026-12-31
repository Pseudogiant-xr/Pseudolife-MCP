### Fixed (2026-12-31 — A failed Codex launch can clear its pending bell) [#1194]
- On Linux, a process starting at the same time could keep the doorbell lock held after the client had finished reserving a bell. The client now releases that lock explicitly so it can undo the reservation when the Codex command fails to start. An uncertain launch still leaves the bell pending.
