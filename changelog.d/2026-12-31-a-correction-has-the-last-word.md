### Fixed (2026-12-31 — a correction has the last word)

- **A fact you repeated often can be corrected again.** After four or more
  confirmations a plain `memory_fact_set` with a new value was only parked as
  an open question, also when you had stated both. Now it replaces the old
  value, however often that one was confirmed. An agent still cannot replace
  what you stated yourself, and a writer who states a low `confidence` still
  parks. The old value stays in the history.
- **A dream that reads an older note no longer undoes a later correction.**
  When you or your agent corrected a fact and a dream then read a note saved
  before that, the note's old value became current again. Now the note's time
  decides: an older note changes nothing. The same holds for lists, where an
  older note could put back an entry somebody had taken out, or take out one
  somebody had added. A newer note still updates what an agent wrote.
- `memory_dream(action="runs")` counts such claims as `older_note`. "Last
  confirmed" of a value somebody wrote now shows the time of the note a dream
  confirmed it from, not the time of the dream.
