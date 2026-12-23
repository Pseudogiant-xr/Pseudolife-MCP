### Fixed (2026-12-24 — The dream status says when review queues wait and judges fail) [#1517]

- `memory_dream(action="status")`, the Console's overview and the line at session start now ask for attention when merge, link or junk proposals wait too long, including those a judge has voted on and left for you. Before, only merges counted, and only those no judge had looked at, so queues could sit for months behind "nothing needs attention". The limits are the ones you already have (`review_queue_alert_pending`, `review_queue_alert_age_days`, `review_queue_alert_min_pending`), now applied to each queue.
- A judge that fails three sweeps in a row is named, with its last error. The status shows every failing judge under `judge_failures`.
- On a bank with old link or junk queues, expect one new line at session start until they are reviewed. Setting a limit to 0 turns that rule off.
