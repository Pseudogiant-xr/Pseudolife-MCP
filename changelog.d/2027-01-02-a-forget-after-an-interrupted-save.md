### Fixed (2027-01-02 — a forget made during an interrupted save no longer misses what that save wrote) [#2778]

- When a save was interrupted at the moment the database confirmed it, a `memory_forget` that was already waiting behind it could answer that everything was gone although the saved fact, world fact, lesson or note was still there, and it showed again from the next call on. Such a forget now reads the database again first and forgets that too. If the database cannot be read at that moment, the forget changes nothing, says so, and asks for the same call again.
