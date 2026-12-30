### Fixed (2026-12-30 — a forget, resolve or restore that could not be saved can be repeated) [#2486]

- When the database refused to save `memory_forget` (a fact, a world fact or a lesson), `memory_fact_resolve`, or a `memory_graph_review` restore of a compacted slot, the call answered with an error, but the change stayed in the running daemon. The same call again then found nothing left to do and said so, nothing had been saved, and the old state could come back at the next restart. Such a call now changes nothing until the database has taken it, so repeating it does the work and gives the answer the first one would have given.
- The record of who forgot or restored a world fact or a lesson, and when, is now saved together with the change.
- When the database does not confirm a change, the daemon now saves no other fact, world fact or lesson until it has read the bank again. A call that was already waiting could otherwise bring back what had just been forgotten. That call is refused with the new code `save_unconfirmed`, and making it again does the work.
- The guide says what happens when a `memory_store` whose answer was lost is made again: the note is stored a second time.
