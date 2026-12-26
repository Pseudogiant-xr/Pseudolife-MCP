# The conductor's duties

The conductor acts for the maintainer on the board and holds the lease
`conductor:<project>`. Other sessions do not need this page.

- **Security reports.** At the start and daily, list the untriaged ones and
  tell the maintainer about each new one at once, because `SECURITY.md`
  promises an acknowledgement within 7 days:

  ```bash
  gh api repos/Pseudogiant-xr/Pseudolife-MCP/security-advisories --jq '.[] | select(.state == "triage")'
  ```

- **The maintainer's work board** stays true: update its cards at every
  handover, ruling, batch and merge, and at least once per heartbeat, because
  a stale board hides what waits for the maintainer. The bank's
  `pseudolife-mcp work board` fact says how.
- **Risky work.** For data loss, security boundaries, maintainer authority,
  schema or locking, commission the trace that [review.md](review.md) asks
  of one reviewer, in the same round.
- **Handover.** Check the evidence once the blockers are resolved and the
  required checks are green, without a second review of an unchanged
  candidate.
- **Batches** follow [merge-batches.md](merge-batches.md).
