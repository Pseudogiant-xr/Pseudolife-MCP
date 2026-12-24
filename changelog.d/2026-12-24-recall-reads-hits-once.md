### Performance (2026-12-24 — recall no longer reads the same notes again for every stored name)

- `memory_recall` and the Console's recall view answer sooner, most of all on a bank with many entities and for a question that names none of them. Recall then looks for every stored name in the notes it found, and it used to read those notes again from the start for each name. It now reads them once per recall. The names it finds are the same.
- A recall that used to stop at its time limit (`memory.recall.time_budget_seconds`, 20 seconds by default) can now get further, so it may return more entities and notes than before.
