# Reviews

How a pull request is reviewed here. Read it before you arrange a review or
act as a reviewer. `CLAUDE.md` ("Review discipline") holds the short form.
Outside contributors arrange none of this; the maintainer's session does.

## Before the review

- The owner searches memory (`memory_search`, `memory_lesson_search`) for the
  area first. A reviewer reports a wrong memory, the owner corrects it.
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
- Run Codex in the background with a fresh output path outside the tree,
  named for the reviewed head. Pass the context listed above with `-c
  developer_instructions=...`, and raise the effort where the risk needs it:

  ```bash
  codex exec review --base <base> -m gpt-6.2-sol -c model_reasoning_effort='"high"' -o "$OUT.md" > "$OUT.log" 2>&1
  ```

  `--uncommitted` reviews a tree before its commit and counts for the same
  content. Check that the log header names the model and effort, and report a
  missing or failed review.

## What Codex reports

Report P0–P2 only, once per cause. A review with no findings is valid.
For a code finding, trace the failure to the diff and check that the base
works on the same trigger. Show what breaks in ordinary supported use,
including concurrent sessions, cancellation, a kill or restart, a full
disk, a service error, an upgrade, existing data and platform differences.
An input the format merely allows or a contrived host arrangement counts
only if someone can use it to cross a security boundary.

Also report false claims, misleading guidance and missing required evidence.
A missing required changelog fragment, test for new behaviour or installation
setup is P2. Leave findings declined in the PR or a commit message closed
unless they involve P0, P1, security or data loss.

## What blocks

- A finding blocks when it shows a breached requirement, a supported
  regression, a material safety or security risk, misleading user guidance,
  false evidence, or required evidence that is missing. The rest are notes
  and stay out of the fix.
- A finding names the class of problem, not only its instances. The owner
  closes the class with something simpler, or narrows the claim, before adding
  a rule for each form.
- The owner verifies each finding before acting on it, corrects false claims
  before handover, and reopens a decision whose factual basis changed.
- A broken guarantee is fixed, or accepted by the person authorised to accept
  that risk.
- From round three on, "Rounds" below says which faults block; the owner still
  corrects wording and evidence.

## Rounds

One round is one candidate with every assigned reviewer's report on it. A
review of a new candidate is a new round, whoever wrote or reviewed it.
Collect all the reports of a round before changing the candidate, then fix
the confirmed blockers together and run the tests.

"Behaviour" below means what the product, installers, hooks and ops tools do,
what a security, merge or release gate accepts (also when the gate is a test
that CI runs over the whole tree), and any command or instruction that somebody
will follow.

- **Another round needs a behaviour change.** When a round's fixes change
  behaviour, one fresh reviewer checks the code and test changes since the
  reviewed head and the behaviour they can affect.
- **When the fixes change no behaviour, the reviews end.** That is the usual case
  for tests, comments, wording and evidence. The owner checks each claim against
  its source, watches a changed test fail and runs the affected tests.
- **What fails review twice comes out.** When a second round faults the same
  part again, remove it or replace it with something simpler. Patching it
  again needs a reason, written in the PR, why the change cannot do without
  it. Removing product behaviour is a behaviour change, so it is reviewed.
- **Round three reads the whole change** against master, not only the last fix,
  because a review of the last fix cannot see what the earlier rounds missed.
- **From round three on, a fault stops a change only if it can lose data,
  weakens security, or is one that ordinary users will meet.** Every other
  fault goes on a list, and the pull request names it. After a repair from
  round three on, one fresh reviewer reads the repair and what it can affect,
  not the whole change. If the fault could lose data or weakened security, the
  maintainer decides how much is read again.
- **A behaviour blocker at round three or later stops the work.** Give the
  maintainer the failing case, the evidence and the options before another
  fix. The owner corrects a wording or evidence fault and goes on.
  The conductor may allow one repair and its review without asking,
  when the fault cannot lose data or bring erased data back, touches no login
  or other security boundary, and the repair makes the change smaller or
  simpler. The pull request records it. A blocker in that extra round goes to
  the maintainer.
- For the higher risks above, every follow-up traces the guarantee end to end,
  and up to round three it keeps the first round's reviewer mix.
- A CI wait, an unchanged candidate, or a merge of master without a
  hand-resolved code conflict needs no new review.

Why the round rules have this shape: in the 60 pull requests merged up to
26 December 2026, 27 of 53 first rounds and 20 of 48 second rounds found a
behaviour fault. Of 51 later rounds, one or two found a new fault in the
original change, 17 or 18 found one in an earlier round's fix, and the others
found only tests, wording or evidence, or nothing. In the ten pull requests
whose first round led only to test, wording or evidence fixes, the second found
no product fault.

## Decisions and record

- The owner decides within the scope, and asks before changing scope,
  requirements, policy, schema, user-visible behaviour outside the brief or
  accepted risk, and before risking data.
- The PR holds one short table row per round, under the header `| Round |
  Reviewed range | Finding and disposition |`: the reviewers, the confirmed
  findings and the reason for each declined one.
