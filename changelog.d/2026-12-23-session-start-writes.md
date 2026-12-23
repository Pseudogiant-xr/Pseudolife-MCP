### Performance (2026-12-23 — Starting a session no longer gets slower as the bank ages) [#2506]

- Starting, naming or closing a session saves only the sessions that changed. It used to save every session the bank had ever stored, one at a time, while searches and saves waited.
- A session whose save failed is still tried again with the next change to any session, as before.
