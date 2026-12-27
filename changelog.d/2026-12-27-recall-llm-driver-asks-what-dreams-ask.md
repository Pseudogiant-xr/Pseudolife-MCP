### Fixed (2026-12-27 — `memory_recall`'s `llm` driver asks the provider that dreams ask)

- **`memory.recall.driver: llm`, which is off by default, now uses the address,
  model and key that dreams use.** Before, it took each from a
  `PSEUDOLIFE_DREAM_*` variable first, also when the Console's settings source
  was `config`, and it did not follow the model picked on the Dreamer card. In
  extractor mode `fallback`, where dreams leave the primary alone, it asks no
  model and recall answers as it does when none is set.
