### Changed (2026-12-31 — A bank holds 10,000 notes before it drops old ones) [#2661]
- The default note limit goes from 5,250 to 10,000. A bank with the default setting gets the new limit with the update and needs no other step. A limit you set yourself stays as it is, higher or lower.
- A bank that grows to 10,000 notes needs more room. With as many facts, one test on made-up data used about 110 MiB more memory and 60 MiB more database than at 5,000, and the server started 0.75 seconds later.
- At the limit each new note still permanently deletes an older one. The warning from 80% on now starts at 8,000 notes for a default bank.
- If you go back to 0.34 with more than 5,250 notes, the limit is 5,250 again: the bank keeps its size, and each new note deletes one older note.
- `pseudolife-mcp migrate-flat` prints `capacity>=` instead of `capacity=`, because the number it records is the least the config must hold, not the limit.
