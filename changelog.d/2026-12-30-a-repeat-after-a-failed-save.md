### Fixed (2026-12-30 — a forget, resolve or restore that could not be saved can be repeated) [#2486]

- When the database refused to save `memory_forget` (a fact, a world fact or a lesson), `memory_fact_resolve`, or a `memory_graph_review` restore of a compacted slot, the call answered with an error, but the change stayed in the running daemon. The same call again then found nothing left to do and said so, nothing had been saved, and the old state could come back at the next restart. Such a call now changes nothing until the database has taken it, so repeating it does the work and gives the answer the first one would have given.
- The record of who forgot or restored a world fact or a lesson, and when, is now saved together with the change.
