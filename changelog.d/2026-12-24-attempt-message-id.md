### Fixed (2026-12-24 — A bad message id on the agent board is refused by name, not as a daemon failure)

- Recording a delivery attempt for a board message (`POST /api/coordination/attempt`) with a `message_id` that is not a string answered with an internal error (HTTP 500, `coordination_unavailable`), as if the daemon had failed. It now answers `invalid_message_id` (HTTP 400), as `ack` does for the same mistake. Text that cannot be a message id gets the same answer. Before, most of it was refused as `message_not_pending`. A good id with spaces around it was refused so too. It is now accepted, as `ack` accepts it.
- Both calls, and `memory_message(action="ack")`, now also say what `message_id` takes. Before, `ack` gave only the code.
