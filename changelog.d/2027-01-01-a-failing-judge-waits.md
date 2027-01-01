### Fixed (2027-01-01 — a review judge that keeps failing is no longer asked at every sweep) [#2610]

- A review judge whose model is down or sends answers the daemon refuses was
  asked again at every sweep, for as long as it failed: a failed or paid call
  each time, and the same line in the daemon log. After three failures in a row
  the sweeps now leave it out, first for two sweep intervals (20 minutes by
  default) and then twice as long after each further failure, up to an hour.
- `memory_dream(action="status")` says until when (`retry_at` under
  `judge_failures`). One answer or a changed setting ends the wait.
- The other judges are asked in every sweep as before. Where only the model for
  a second or third opinion fails, the judge goes on with its first opinions.
