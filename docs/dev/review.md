# Reviews

How a pull request is reviewed here. Read it before you arrange a review or
act as a reviewer. `CLAUDE.md` ("Review discipline") holds the short form.
Outside contributors arrange none of this; the maintainer's session does.

## Before the review

- The owner searches memory (`memory_search`, `memory_lesson_search`) for the
  area first. A mismatch between memory and the files is a finding; the
  session that owns the work corrects memory, a reviewer only reports it.
- The touched and dependent tests pass on the candidate.
- The reviewer gets the current requirements, accepted exceptions, base,
  head, proposed PR text and test evidence.
- **A guard that acts for the maintainer or marks a security boundary** has a
  written threat model (what must never happen, which gaps are accepted)
  before its code, and its reviewers get the same text. It refuses whatever
  it does not positively recognise, because a list of known-bad forms is
  never complete.

## Who reviews

- The PR owner arranges the review. A reviewer starts no further reviews.
- Claude-owned or forwarded work gets the primary reviewer and Codex over the
  same diff, because the two model families catch different defects. Docs and
  ordinary tests alone need only the primary. Scripts, hooks, workflows,
  dependency and lock files, `conftest.py` and shared test helpers count as
  code.
- A PR that Codex wrote and owns needs one fresh independent Sol review at
  high effort or above.
- For data loss, security boundaries, maintainer authority, schema or
  locking, one reviewer of the round also traces the affected operation
  through concurrent changes, interruption, partial failure and recovery.
  Under a conductor, the conductor commissions that trace.
- Run Codex in the background with a fresh output path outside the tree,
  named for the reviewed head, and raise the effort where the risk needs it:

  ```bash
  codex exec review --base <base> -m gpt-6.2-sol -c model_reasoning_effort='"high"' -o "$OUT.md" > "$OUT.log" 2>&1
  ```

  `--uncommitted` reviews a tree before its commit and counts for the same
  content. Check that the log header names the model and effort, and report a
  missing or failed review.

## What blocks

- A finding blocks when it shows a breached requirement, a supported
  regression, a material safety or security risk, misleading user guidance,
  false evidence, or required evidence that is missing. The rest are notes
  and stay out of the fix.
- A finding names the class of problem, not only its instances. The fix
  closes the class and lists the forms it considered, and the next round
  checks the class.
- The owner verifies each finding before acting on it, corrects false claims
  before handover, and reopens a decision whose factual basis changed.
- A broken guarantee is fixed, or accepted by the person authorised to accept
  that risk.

## Rounds

One round is one candidate with every assigned reviewer's report on it. A
review of a new candidate is a new round, whoever wrote or reviewed it.
Collect all the reports of a round before changing the candidate, then fix
the confirmed blockers together and run the tests.

"Behaviour" below means what the product, installers, hooks and ops tools do,
what a security, merge or release gate accepts, and any command or
instruction that somebody will follow.

- **After round one**, one fresh reviewer checks the code and test changes
  since the reviewed head and the behaviour they can affect. A fix of wording
  alone needs no round: the owner checks each claim against its source and
  runs the affected tests.
- **After round two, a third round needs a behaviour change.** When the fixes
  touch only tests, comments, wording or evidence, the owner checks them,
  watches a changed test fail, and the reviews end.
- **What fails review twice comes out.** When a second round faults the same
  part again, remove it or replace it with something simpler. Patching it
  again needs a reason, written in the PR, why the change cannot do without
  it. A removal is a behaviour change.
- **Round three, and any later one, reads the whole change** against master,
  not only the last fix, because a review of the last fix cannot see what the
  earlier rounds missed.
- **A blocker at round three or later stops the work.** Give the maintainer
  the failing case, the evidence and the options before another fix.
- For the higher risks above, every follow-up keeps the first round's
  reviewer mix and traces the guarantee end to end.
- A CI wait or an unchanged candidate needs no new review.

Why the round rules have this shape: in the 60 pull requests merged up to
26 December 2026, 27 of 53 first rounds and 20 of 48 second rounds found a
behaviour fault. Of 51 later rounds, one or two found a new fault in the
original change, 17 or 18 found one in an earlier round's fix, and the others
found only tests, wording or evidence, or nothing.

## Decisions and record

- The owner decides within the scope, and asks before changing scope,
  requirements, policy, schema, user-visible behaviour outside the brief or
  accepted risk, and before risking data.
- The PR holds one table row per round: reviewers, reviewed range, findings
  and what was done, with the reason for each declined finding. A declined or
  deferred finding also goes in a commit message on the branch, because later
  Codex reviews read commits.
- A tuning constant set for a measured reason carries a comment that names
  the measurement (what, when, scale).
