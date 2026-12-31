### Fixed (2026-12-30 — Dreams retry notes after an extractor outage) [#2698]
- A lone memory now waits for the extractor to recover. Automatic retries back off for up to an hour, and you can run a dream immediately after a repair. A dream that sets aside unreadable notes reports their IDs.
