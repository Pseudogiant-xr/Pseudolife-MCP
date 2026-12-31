### Changed (2026-12-31 — A bank holds 10,000 notes before it drops old ones) [#2661]
- The default note limit goes from 5,250 to 10,000. A bank with the default setting gets the new limit with the update and needs no other step. A limit you set yourself stays as it is, higher or lower.
- A bank that grows to 10,000 notes needs more memory and disk than one with 5,000, and its server starts a little later.
- At the limit each new note still permanently deletes an older one. The warning from 80% on now starts at 8,000 notes for a default bank.
- If you go back to 0.34 with more than 5,250 notes and the default setting, the limit is 5,250 again: the bank keeps its size, and each new note deletes one older note. One case does not start there: `migrate-flat` had given the bank a limit of its own above 5,250, and you have since replaced it by the default setting. Put that limit back in the config first.
- `pseudolife-mcp migrate-flat` prints `capacity>=` instead of `capacity=`, because the number is not the limit. After a migration it is the least the config must hold.
