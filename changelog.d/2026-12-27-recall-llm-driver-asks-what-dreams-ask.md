### Fixed (2026-12-27 — `memory_recall`'s `llm` driver asks the provider that dreams ask)

- **`memory.recall.driver: llm`, which is off by default, now uses the address,
  model and key that dreams use.** Before, it took each from a
  `PSEUDOLIFE_DREAM_*` variable first, also when the Console's settings source
  was `config`, and it did not follow the model picked on the Dreamer card. It
  asks their primary extractor only: in extractor mode `fallback` it asks no
  model, and `memory_recall` returns only what its first search finds, with
  `low_confidence: true`. The default driver, `mechanical`, needs no model.
