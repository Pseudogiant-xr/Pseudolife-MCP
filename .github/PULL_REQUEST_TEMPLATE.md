<!--
Open the body with 1-3 plain-language sentences: the problem as a user or
maintainer would notice it, then what this change does about it. The dense
detail goes below. A body that opens with a plan inventory is unreadable to
a human six months later.

Title convention: type(scope): why it matters — not the mechanism.
  good: fix(dream): stop concurrent dreams double-extracting the same window
  bad:  fix(dream): add non-blocking guard to dream_run
-->

<!-- The problem first, in one breath. Then the change. This prose is the
first thing a reader sees; no heading goes above it. -->

## Detail

<!--
Design decisions, what was measured, what was deliberately not shipped,
and any evidence with its date. Link the issue this closes.
-->

## Verification

<!--
How you know it works. Paste the test invocation, the files it selected
and why, and its exit code:
  HF_HUB_OFFLINE=1 python -m pytest tests/test_<area>.py > /tmp/pytest-last.log 2>&1; echo $?
Never pipe a test run through a pager — the pipe replaces the suite's exit
code with the pager's.

Only when a local full suite was required (CLAUDE.md "Running tests"):
  Local full suite: required because <class>, passed at <head>
Then one short row per review round (docs/dev/review.md):
  | Round | Reviewed range | Finding and disposition |
Keep it short: every claim here has to be reviewed.

Contributing from a fork? Review passes (/code-review, reviewer subagents,
the Codex second review) are the maintainer's to run; see "Contributing
with a coding agent" in CONTRIBUTING.md.
-->

## Checklist

- [ ] A changelog fragment in `changelog.d/` (see its README), not a
      `CHANGELOG.md` edit (docs-only and test-only changes are exempt; any
      other change that needs none says why in a commit message line
      `Changelog: none - <reason>`)
- [ ] The touched and dependent tests green, with a Postgres up —
      PG-backed tests skip silently without it, which is not a pass; a full
      local suite only where `CONTRIBUTING.md` requires one (docs-only: the
      doc guards instead)
- [ ] New behaviour has a test that was **watched fail** before the fix
- [ ] Docs updated, and `python ops/gen_llms_txt.py` re-run if any README or
      `docs/guide/` page changed
- [ ] No PII: no emails, OS usernames, hostnames, LAN IPs, tokens or keys —
      this repo is public and merged-PR commits stay reachable forever
- [ ] Schema bump? Every pinned surface updated together (the `schema-bump`
      skill)
- [ ] Benchmark number added or changed? Commit its summary and raw rows’ SHA-256
      with its row in `tests/test_eval_evidence.py` and keep the raw rows out of Git.
