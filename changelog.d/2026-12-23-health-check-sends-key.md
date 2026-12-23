### Fixed (2026-12-23 — A model server that needs a key is no longer taken for down) [#2180]

- The dream's health check now sends the main model server its own key (`PSEUDOLIFE_DREAM_API_KEY`), as the dream itself does. A hosted server that asks for a key even for `/health` or `/models` used to read as down, so every dream went to the fallback.
- For dreams and their health checks, the key goes to that server once a model is set for it, and not to the fallback. In the extractor mode `fallback`, where no dream goes to that server, the check carries no key. If the server redirects the check, the daemon makes it again without the key.
- When the server refuses the key, the status says so and names the setting. When no key is set and the server wants one, it says to set it. When the server redirects the check, it says to set the final address.
- A main server configured without a model name no longer takes dreams from a working fallback. Those dreams marked memories as done without reading them.
