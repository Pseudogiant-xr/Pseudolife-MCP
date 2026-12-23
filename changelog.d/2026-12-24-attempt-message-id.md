### Fixed (2026-12-24 — A bad message id on the agent board is refused by name, not as a daemon failure)

- Marking a board message as delivered (`POST /api/coordination/attempt`) with a `message_id` that is not text answered with an internal error (HTTP 500, `coordination_unavailable`), as if the daemon had failed. It now answers `invalid_message_id` (HTTP 400), as `ack` does for the same mistake.
- Both calls, and `memory_message(action="ack")`, now also say what `message_id` must be. Before, they gave only the code.
