### Fixed (2026-12-07 — a dream extractor reply that is a bare JSON list, or an object followed by chatter, is read, not dropped)

- The dream's claims, events and relations passes now accept a model reply
  whose outermost JSON value is a list of items, such as
  `[{"description": ...}, {"description": ...}]` where the events prompt
  asked for `{"events": [...]}`. The daemon used to cut the reply from its
  first `{` to its last `}`, so a list of two or more items failed with
  `Extra data` (`events pass failed: Extra data: line 7 column 4 ...` for a
  pretty-printed list, skipping that cycle's events; on the claims pass the
  same reply could stall the dream on one batch), and a list of one item
  silently gave nothing.
- They also accept the asked-for object followed by more text that itself
  holds a `}`, such as a fenced object and then a sentence quoting
  `{"events": []}`. The same cut ended inside that sentence and failed
  with `Extra data: line 2 column 1 ...`. The complete JSON object at the
  reply's first `{` is now read when it begins its line (after only
  indentation, backticks or a list or quote marker), so an
  object quoted mid-sentence, which may be an echoed example, keeps the
  old error; nor is it read when the text after it may hold another
  answer: a list (other than cited note numbers such as `[1, 2]`), an
  object with anything in it but empty lists or objects, an item the pass
  would read, a truncated list or object, or even an empty object on a
  line of its own. Prose may still quote an empty example such as
  `{"events": []}` mid-sentence and use `[Note]`, `[[links]]` or `{x}`. A reply that echoes an example from the
  prompt and then answers is ambiguous, and still fails as before rather
  than writing the example, unless the example begins its own line and the
  answer after it is empty and not on a line of its own (quoted
  mid-sentence as in `Mine is {"events": []}.`), which reads the
  example. A bare list is likewise not read when the text after it may
  hold another answer.
- Every reply that gave claims, events or relations before gives the same
  ones: an object carrying the pass's key (`claims` or `events` for the
  claims pass) is still used first. A list is read only when it is the
  reply's outermost value and none of its items carries that key; a first
  object is read only when the whole cut failed, no `[` comes before it and
  it begins its line; and either is read only when the pass gets at least one claim, event or
  relation from it and none of its items fails to read. Any other reply
  keeps its old result or error message, so a reply the pass gets nothing
  from still fails the pass as before (the claims pass holding its batch
  for a retry) instead of succeeding with nothing.
