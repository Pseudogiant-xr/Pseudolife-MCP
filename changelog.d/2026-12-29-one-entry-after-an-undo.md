### Fixed (2026-12-29 — adding to a list after undoing a dream no longer stops every save) [#2783]

- On a bank the retired Python daemon once wrote (0.27.0 or earlier), a list whose name has a special character, such as the micro sign in "latency µs", could hold the same value twice: once as a single value and once as an entry. Undoing a dream could cause that in 0.34.0. The next addition to that list then failed with an internal error, and no fact was saved after it until the next restart.
- The two now become one entry, which keeps who said the value and when. The older rows of such a list still come back at a restart, and they can stop the saves in the same way (#2485).
