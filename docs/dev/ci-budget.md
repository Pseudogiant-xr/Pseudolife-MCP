# The hosted CI budget

Every hosted job this repository starts takes one of the account's 20
concurrent job slots, shared with every other workflow and repository on
the account. When a full integration-batch run starts more jobs than there
are free slots, the rest queue. A run is then bound by its total runner
minutes, not by its longest job: on 2026-10-24 the longest Windows parity
shard started 10 minutes late because 27 shards competed for 19 slots
(batch run 40047950017).

`rust/ci/ci_budget.json` records, for `rust.yml` and `ci.yml`, the measured
minutes of every job a pull request can start, and four limits: the job
count, their summed runner minutes, the longest single job, and the
critical path (the slowest chain of measured jobs through `needs`, as if
every job had a free slot).
`rust/ci/test_ci_budget.py` runs in the eval parity shard and in every
batch's Rust harness run. It fails when:

- a pull request can start a job the budget has not measured, or the
  budget lists one the workflow no longer has;
- the job count, runner minutes, longest job or critical path exceeds its
  limit (master's workflow before #922, measured on batch run 40047950017,
  fails two: its 25.9-minute Windows cli-daemon shard, and the 44-minute
  chain from scope through the Rust job to the parity shards);
- a job `needs` another whose outputs and artifacts it never reads, unless
  `needs_without_data` gives the reason (the Parity gate reads results);
- two job runs save under one rust-cache key on one runner OS (the key as
  Swatinem/rust-cache builds it: prefix, shared-key or key and job id, OS;
  one save per matrix combination whose conditions can hold);
- a `rust.yml` install of the checkout or torch byte-compiles at install
  time (`pip install --no-compile` installs the same packages);
- a workflow a pull request starts has no budget entry.

Which jobs a pull request can start is worked out, not declared:
`ci_budget.py` evaluates each job's condition in GitHub's expression
language for a pull request, a merge group and a push, with every value it
cannot know (another job's outputs, labels, refs, variables) left unknown.
A job counts unless its condition is false for all three, so only a
condition that really excludes those events (`github.event_name ==
'schedule'`, `inputs.mode == 'ci'`, the success of a job that never runs)
keeps a job out of the budget.

## Changing the shape of CI

The CLI source-mutant job was retired on 17 November 2026. Its last measured
weekly reference used 106 hosted jobs and about 842 runner-minutes; these
were outside the pull-request budget. Removing it saves that scheduled
work without lowering the remaining test coverage budgets. The deletion
has a null-fingerprint acceptance, and the changed Parity gate and Rust
inventory step have their own acceptances. The integration census updates
the shared fingerprint baseline; an author branch does not regenerate it.

1. Make the change and push it. Since 2026-10-29 an ordinary pull request
   runs only the fast lanes, even when it edits a workflow, so its own
   runs measure only those. A changed heavy job carries an `accept` entry
   (its cost holds) or an `estimate` (below) in the same pull request, and
   is measured from its batch's or master's runs afterwards.
2. `python rust/ci/ci_budget.py measure --workflow rust.yml <run> <run> [...]`
   rewrites that workflow's measured minutes: each job's median over two or
   more completed runs, successful jobs of the latest attempt only, and only
   from runs whose head commit had the job's current definition (it reads
   the workflow at each run's head). It records approvals for changed job
   definitions and never changes a limit. A job edited since its minutes were taken fails
   the check until it is re-measured, or until `ci_budget.py accept
   --workflow <file> --job <id> --reason "..."` records why its cost holds
   (a reworded step, say). Each reason is a separate JSON fragment in
   `rust/ci/ci_budget_accept/`, binding the generated baseline to the
   changed definition; review and commit that fragment with the change.
   `accept` leaves measured minutes, limits and the shared baseline alone.
   A job removed from a workflow needs one too (`accept` records it with
   `"fingerprint": null`), saying what it ran and what removing it saves.
   The gate is `ops/integrate.py`'s member check, which wants a record for
   every job whose definition differs from its merge base's, in the
   workflows of both the head's and the merge base's budget. `check` names
   the same jobs: the baseline it reads is always the merge base's (the
   gate refuses a branch that edits it), and every commit on master is a
   batch's census point, where that baseline matches the workflows. A
   record holds only while master leaves that job alone: once a batch
   moves the job's baseline, the gate drops the pull request until it
   merges master and records the job again with `accept`, whose `before`
   is then master's baseline.

   Ordinary PRs can execute additional steps in an existing job that a
   full batch does not execute, such as early golden replay. Record those
   costs separately with `measure --workflow rust.yml --profile ordinary-pr
   --reason "<the selected work>" <run> <run>`. Both runs must be successful
   ordinary pull requests of that workflow; each recorded job needs two
   successful samples of its current definition. The command writes
   `profiles.ordinary_pr` with the observed job medians, run IDs and reason.
   These observations describe the selected PR work, not every possible PR.
   They do not replace full-batch prices or relax the four full-run limits
   or the structural critical-path guard. Review both costs when deciding
   whether earlier PR feedback is worth its runner use.

   A change that adds a parity shard without editing a workflow (a new
   suite in `rust/ci/parity_scope.py`) starts no parity job on its own pull
   request. Enter each new job with `ci_budget.py estimate --workflow rust.yml
   --job "Parity checks / <os> / <suite>" --minutes <n> --reason "<the same
   steps' times on a named run>"`. The suite also changed the existing
   `parity-checks` job, so `accept` it with a reason a reviewer can check
   ("adds suite X; no other shard's steps changed"): an estimate never
   vouches for the other shards. `ci_budget.py check` lists every estimate,
   and measuring the batch run replaces it.
3. If a limit no longer holds, raise it in the same change and say why in
   its `why` field and in the pull request: what the extra slots or minutes
   buy, and what was measured. A reviewer then decides with the cost in
   view.

`python rust/ci/ci_budget.py check` prints every disagreement without
running the tests.

A new workflow file a pull request starts gets its own entry in
`ci_budget.json` (limits with their `why`, an `estimate` for each job) and
an `accept` for each job: the generated fingerprint baseline does not name
it yet, so every job counts as new until its batch regenerates the
baseline (`python-freeze.yml`, 2026-11-14, was the first).

`rust/ci/ci_budget_fingerprints.json` is generated by `ops/integrate.py`
after it verifies every member's cost reasons and merges the members.
Do not regenerate it in an author branch. Job identities use raw workflow
definitions and, for matrices reading parity scope outputs, the digest
of `parity_scope.py`; member helper code is parsed as source data rather
than executed in the batch controller. Historical approvals in
`ci_budget_accept/legacy.json` remain an audit record and cannot approve
a new lane change. Numeric prices, estimates, limits and their reasons
remain reviewed edits in `ci_budget.json`.

## What keeps a run cheap

Startup parity keeps its two logical parts in one `cli-startup` job per OS.
Schema parity and both original part selectors remain; each part keeps its
26-minute step budget and its own receipt, and the second runs after a
comparison failure in the first. To verify the consolidation against its
reviewed parent, run `python rust/ci/parity_case_sets.py --before <parent>`.
The script checks both OSes and hosted/self-hosted execution, binds matrix
values into run scripts, compares selections and environments, and refuses
changed case generators or fixtures. CI-layout guard tests are separate
from the unchanged runtime case generators.

These came out of the 2026-10-24 pass (#922, #924), which took the batch
Parity gate from a median 58.8 minutes to 36.7:

- **Need only what you read.** A job that waits for another it takes nothing
  from starts late for no reason. The parity shards waited 18 minutes for
  the whole Rust job when one 2-minute fixture build was all they used.
- **Add jobs where slots sit idle, not where they are full.** The first
  minutes of a run use a handful of slots, so splitting a build there is
  nearly free. Splitting a 10-minute shard in the parity phase costs a slot
  and its setup (about 3 minutes on Windows) for every run.
- **Split a shard only when it is the long pole,** and measure the parts
  first. Each new job repeats checkout, Python and dependency installs.
- **Install only what the job uses.** The Rust toolchain only where cargo or
  rustc runs; `--no-compile` for large Python installs.
- **One saver per cache key.** A job that only needs another job's
  dependencies restores that job's key read-only (`shared-key` naming the
  same key, `save-if: false`). The repository cache stood at its 10 GB
  limit on 2026-10-24, and a second saver evicts someone else's cache.
  Check that the reading job builds the same dependency features, or it
  compiles cold anyway.
- **Measure medians over several runs.** Hosted Windows varies by tens of
  percent, and the account's other work changes how long jobs queue. Use
  each attempt's own start, and drop jobs kept from an earlier attempt.

## Time bounds

A time bound the `CI headroom` workflow checks (a job's `timeout-minutes`,
a pytest bound in `ops/ci_tests.sh`) sits about 40% over its slowest
measured hosted run and is raised, or the job made faster, when that
workflow's issue, "CI: a hosted job is close to its time limit", lists a
run at 80% or more of it, because the CPU a hosted runner draws can slow
the same run by a quarter.

40% over the slowest run puts that run at about 71% of its bound, so a run
at 80% has used most of the margin. The same frozen-inclusive tests ran
1.26 to 1.27 times slower on an AMD EPYC 7763 runner than on an Intel Xeon
Platinum 8573C (run 45747873168, #2012). `rust/ci/ci_headroom.py` reads
every attempt of every job once a day; step-level `timeout-minutes` are
not checked.

## Pinned actions and packages

Every action a workflow uses is pinned to a full commit sha with its tag
in a trailing comment, and the packages CI installs from
`rust/ci/requirements-*.txt` carry a hash for every file, except the three
exact-pinned files `rust/ci/workflow_pins.py` lists as accepted gaps
(`requirements-tests.txt`, `-harness.txt`, `-evals.txt`), installed in a pip
command of their own. `tests/test_workflow_pins.py` runs that module's
guard, offline, in the `guards` job. To move a pin, `python
rust/ci/workflow_pins.py report` prints each pin beside what its tag and
PyPI resolve to now; `write --action owner/repo@<tag>`, `write
--refresh-actions`, `write --requirement <name>==<version>` and `write
--hash-file <file>` rewrite the files and print each change, and nothing is
committed or pushed. A moved requirement can need another dependency
version, which the hash-checked install refuses until it is pinned too, so
the jobs that install the file show whether the closure is complete.

Container images are pinned the same way, by tag and the digest of the tag's
multi-platform index (`<repository>:<tag>@sha256:<digest>`): each base a
tracked Dockerfile builds from (`DOCKERFILE_RECORDS` exempts one dated
evidence file that no job builds), each image a job's `services:` (each
written as an image or as a mapping) or `container:` starts, each image a
`docker run`, `compose` or `buildx` command starts, and the BuildKit image
`docker/setup-buildx-action` runs the release builds in (its `driver-opts`).
Where a word the guard cannot read (a variable, `"$@"`, an expression)
decides whether a command pulls an image or which file it reads, the guard
refuses the command or takes the case where the image is pulled or the
directory has moved; a shell function's commands are read where the function
is called, with the call's words, and those of a function no call reaches
are read where it is defined, crediting none of its builds; a function named
after a command the guard reads is refused. The guard also accepts an image
this repository publishes, one an earlier step of the same job built and
loaded, and in a Dockerfile `scratch`, an earlier stage, or a build argument
whose default is one of those or a local tag `LOCAL_IMAGES` lists. A build
is read from its Dockerfile in the checkout, whatever the file is called,
with the build arguments it passes, and one the guard cannot read is
refused, as is one that chooses its BuildKit frontend (`BUILDKIT_SYNTAX`) or
generates an SBOM, whose scanner is an image a tag chooses. A compose
service with both `build:` and `image:` pulls that image first unless
`pull_policy: build` or `never`, `--build`, `--pull never` or `--pull
build`, or the `build` subcommand says it is built instead, and `compose
pull --ignore-buildable` skips it. `tests/test_image_supply_chain_pins.py`
scans the tracked tree for the third-party repositories it lists, so an
image of one of those repositories named inside a test's code carries its
digest too, and for those repositories one `repository:tag` names one digest
everywhere. A pinned build no longer follows its base tags, so the pins move
only when someone moves them:

```bash
python rust/ci/workflow_pins.py report                     # every pin beside what upstream names now; exit 1 when one moved or could not be checked
python rust/ci/workflow_pins.py write --refresh-images     # every image pin to the digest its own tag names now
python rust/ci/workflow_pins.py write --image <repository>:<tag>   # every pin of one repository to that tag
python rust/ci/workflow_pins.py check                      # offline: the guard over the rewritten files
```

`report` asks each registry by an anonymous HEAD request, which is not a
pull and spends no credential. It prints a pin whose lookup fails (an
action, a package or an image) as UNRESOLVED and goes on, and it exits 1
when any pin moved, its hashes differ, its digest no longer names a
multi-platform index, or it could not be resolved. `write` resolves every
digest, refuses one that names a single platform's manifest rather than an
index, and refuses `--image` naming one repository twice or a repository
pinned under more than one tag, all before it writes any file (with
`--refresh-actions` too, before any action pin), then prints each change.
A moved PostgreSQL base
still meets the release workflow's collation check
(`rust/ci/pg_image_identity.py`), which refuses a PostgreSQL image whose
OS release, C library, ICU library or PostgreSQL major differs from the line
`ops/pg-image-identity.json` records. The OS packages a Dockerfile upgrades at
build time (`apt-get upgrade` in `ops/Dockerfile.pg` and the daemon image's
final stage) still come from the distribution on the day of the build.
