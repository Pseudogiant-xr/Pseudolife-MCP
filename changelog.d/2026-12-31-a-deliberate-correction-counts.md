### Fixed (2026-12-31 — a correction you make on purpose is stored)

- **Other capitals and shorter values are no longer dropped.** When you or
  your agent corrected a fact from `docs/manual.md` to `docs/MANUAL.md`, or
  from "Dana and Robin may deploy" to "Dana may deploy", the answer was
  `confirmed` and the old text stayed. `memory_fact_set` and the Console's
  form now store the new text and keep the old one in the history. Only the
  same text, apart from spaces around it, confirms a fact.
- **A list entry takes a new spelling.** `memory_set_add` with other capitals
  changes the entry and answers `member_respelled`, with the old spelling as
  `replaced`. The list does not grow, and `memory_history` keeps every
  spelling with its dates.
- **The answer says what happened.** When a value replaced a longer one that
  shares most of its words, a `note` says how to put the longer one back. An
  agent's near-repeat of something you said yourself still does not replace
  it: it waits as an open question for you, where it was silently dropped
  before. A fact holds one open question, so the new one takes the place of
  an older one, and the answer names that.
- What a dream reads out of a note by itself follows the old rule: another
  spelling or a shorter form of a fact changes nothing.
