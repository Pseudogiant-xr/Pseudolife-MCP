"""Build hand-rolled merge batches of reviewed pull requests.

Master takes one pull request at a time, and each one must pass CI on its
head merged with current master, so every merge sends the other open pull
requests back for a fresh CI run. A batch merges several reviewed pull
requests into one `integrate/<YYYY-MM-DD>-batch-N` branch that is validated
and merged once. The rule that governs batches is in CLAUDE.md ("Running
tests"); the walkthrough is `docs/dev/merge-batches.md`.

    python ops/integrate.py status            # labelled PRs, CI, mergeability
    python ops/integrate.py build --dry-run   # what a build would do
    python ops/integrate.py build             # merge the batch locally
    python ops/integrate.py build --expect <PR,PR...>
                                              # and stop unless exactly those merge
    python ops/integrate.py build --after-drop <closed batch PR>
                                              # again without its dropped culprit,
                                              # no suite ("After a drop")
    python ops/integrate.py suite             # its full suite on the remote machine
                                              # (only the real-client tests for a
                                              # Rust-only batch)
    python ops/integrate.py harness
    python ops/integrate.py open --suite <suite.json> --harness <harness.json>
                                              # push it, open its PR
    python ops/integrate.py merge             # merge the open batch PR, once green
    python ops/integrate.py merge-docs <pr>   # merge an independent docs-only PR

A pull request joins by carrying the `ready-to-batch` label. `build` runs
in a clean checkout whose HEAD is origin/master, merges each labelled head
with `git merge --no-ff` in the order the label was applied (pull request
number when unknown) onto a new local branch, and drops a member that
conflicts, aborting that merge. Before it merges a member it runs the pull
request checks of ci.yml's guards step (`rust/ci/pr_hygiene.py`: a changelog
fragment or a stated reason for none, and noreply commit addresses) on that
head, and leaves out a member that fails, keeping its label. It pushes
nothing, so the local full suite runs on the batch head before any CI, with the Python tests under rust/ the
suite does not collect (`RUST_HARNESS`). `open` then checks the suite passed
on that exact head with the real native client built from it (the launcher
builds it on an integrate/* branch; #1634), records both results, pushes the
branch, opens the batch pull request, and
comments on each dropped member naming what it collided with (removing its
label). `build` then regenerates the producer census
(`rust/producer-census.json`) on the batch head with the head's own
`rust/producer_census.py` and commits it as the batch's one generated
commit when it changed, so no member ever regenerates it; when the script
fails there, the members whose own diff changes the census inputs are
dropped like a conflict. When the batch changes anything under rust/,
`build` last runs CI's compile step there (`RUST_CHECK`), since neither the
suite nor the harness run compiles Rust; a failure drops nothing, keeps the
branch for bisecting and is recorded in the plan, and `open` refuses it.
Only derived metadata conflicts are resolved, no member code is edited
and nothing force-pushes. `merge` merges the batch pull request `open` published,
with a merge commit, only while its head is the built head, every check on
it finished without a failure and master has not moved past it; the batch
merge uses the admin bypass, so this is the check GitHub does not make.
`merge-docs` uses GitHub's regular merge path between batches. Needs git
2.38+ (`git merge-tree --write-tree`) and an authenticated `gh`.
"""

from __future__ import annotations

import argparse
import base64
import ast
import copy
import datetime as dt
import functools
import importlib.util
import json
import os
import shutil
import re
import secrets
import subprocess
import sys
import tempfile
import time
import urllib.parse
from collections.abc import Mapping
from dataclasses import asdict, dataclass, field, fields, replace
from pathlib import Path

LABEL = "ready-to-batch"
BASE = "master"
REMOTE = "origin"
PREFIX = "integrate/"
STACKED_PREFIX = "stacked/"
# A batch of one is allowed: a pull request's own CI runs only the fast lanes,
# so a lone ready one (an urgent fix, a revert, a release cut) gets its full
# CI as a batch of one instead of merging directly.
MIN_MEMBERS = 1
# A release cut (a member changing the release version: the native client
# crate's, rust/shim/Cargo.toml, or project.version in pyproject.toml while
# the wheel is published; _changes_release_version) is batched alone: the
# release is tagged at the batch's merge, so whatever shares the batch ships
# in that release, while its notes are the fragments
# the cut folded; a change merged beside the cut would ship with its
# fragment unfolded, described under the next release. For the same reason
# a cut must fold every fragment on master (_release_cut_alone).
CHANGELOG_FRAGMENTS = "changelog.d"
VERSION_LINE_RE = re.compile(r'version\s*=\s*"([^"]*)"\s*$')
BATCH_RE = re.compile(r"^integrate/(\d{4}-\d{2}-\d{2})-batch-(\d+)$")
STACKED_RE = re.compile(r"^stacked/(\d{4}-\d{2}-\d{2})-batch-(\d+)$")
MARKER_RE = r"^(<<<<<<<|>>>>>>>)( |$)"
CENSUS = "rust/producer_census.py"
CENSUS_JSON = "rust/producer-census.json"
CI_BUDGET = "rust/ci/ci_budget.json"
CI_BUDGET_CODE = "rust/ci/ci_budget.py"
CI_SCOPE_CODE = "rust/ci/parity_scope.py"
CI_FINGERPRINTS = "rust/ci/ci_budget_fingerprints.json"
CI_ACCEPT = "rust/ci/ci_budget_accept"
# The subject of the batch's one generated commit (see _regenerate_census).
CENSUS_SUBJECT = "Regenerate producer census and CI metadata for this batch"
# The Python tests under rust/ that the local full suite never collects
# (pytest's testpaths is tests/) and that need no built Rust binary: the
# pytest steps of rust.yml's `rust` job plus the eval parity shard's
# `pytest rust/ci`. #877 broke rust/daemon/harness/test_w2e_lifecycle.py and
# passed its batch's local suite this way (2026-10-21). Census currency is
# not among them: `build` regenerates the census and `open` runs CI's own
# verdict, `producer_census.py --ci-check`. 767 tests, about 140 s natively
# on Windows (2026-10-21).
# Every pytest path of the `rust` job is here (a test pins it): hosted CI has
# no disposable-bank login, so a harness database case skips there and runs
# routinely only in this run. `--require-databases` makes such a case fail,
# naming the cause and the fix, when it finds no bench login or no Docker
# engine (rust/conftest.py, rust/daemon/harness/database_gate.py), so a
# skipped database case cannot pass unseen.
# Harness unit tests that other jobs' pytest steps run (the background
# pruning, W2-D controls and recall-llm wiring tests) are here too, so a
# harness change cannot reach a batch without them running locally; every
# path here is still one a CI pytest step names (a test pins that too).
RUST_HARNESS = (
    "rust/test_contract_inventory.py", "rust/test_producer_census.py",
    "rust/daemon/harness/test_profile_bank.py",
    "rust/daemon/harness/test_w2e_lifecycle.py", "rust/daemon/harness/test_w2e_own_decisions.py",
    "rust/daemon/harness/board/test_norm.py", "rust/daemon/harness/board/test_run.py",
    "rust/daemon/harness/board/test_boundary.py",
    "rust/daemon/harness/board/test_lease_recovery.py",
    "rust/daemon/harness/board/test_maintainer_rollback.py", "rust/daemon/harness/board/test_base_delta.py",
    "rust/daemon/harness/test_pgdisposable_slices.py", "rust/daemon/harness/test_w2e_judge_settle.py",
    "rust/daemon/harness/test_real_bank_timer_env.py",
    "rust/daemon/harness/test_w2e_real_bank_expects.py",
    "rust/daemon/harness/mirror/test_seed.py", "rust/daemon/harness/mirror/test_forced.py",
    "rust/daemon/harness/mirror/test_base_delta.py",
    "rust/daemon/harness/test_dbstate_real_bank.py",
    "rust/daemon/harness/mirror/test_seed_keys.py",
    "rust/daemon/harness/mirror/test_real_base_routes.py",
    "rust/daemon/harness/test_w2e_recall_llm.py",
    "rust/daemon/harness/test_background_harness.py", "rust/daemon/harness/test_w2d_controls.py",
    "rust/daemon/harness/test_json_fidelity.py",
    "rust/daemon/harness/test_schema_clocks.py", "rust/daemon/harness/test_schema_generation.py",
    "rust/daemon/harness/test_schema_guards.py",
    "rust/daemon/harness/test_startup_ci.py", "rust/daemon/harness/test_startup_parts.py",
    "rust/daemon/harness/test_w2d_rerank_check.py",
    "rust/daemon/harness/test_w2d_trace_compare.py", "rust/cli_harness/test_update_row.py",
    "rust/cli_harness/test_cli_harness.py",
    "rust/cli_harness/test_console_browser.py",
    "rust/ci",
)
RUST_HARNESS_COMMAND = ("python -m pytest -q -p no:cacheprovider --require-databases "
                        + " ".join(RUST_HARNESS))
# Neither the full suite nor the harness run compiles Rust, so two members
# that each compile alone can still break the batch: #991 changed record()'s
# signature, #994 called it the old way, and batch #1017 failed hosted CI
# with E0061 (2026-10-28). `build` runs CI's own compile step (the `Rust`
# job's `cargo check --locked --all-targets`) from rust/, where rustup reads
# rust-toolchain.toml, whenever the batch changes anything under rust/,
# which holds every workspace Cargo file. 48 s cold, under 1 s warm, on the
# maintainer's Windows host (2026-10-28). Clippy and fmt stay CI's.
RUST_CHECK_DIR = "rust"
RUST_CHECK_COMMAND = "cargo check --workspace --all-targets --locked"
RUST_CHECK = tuple(RUST_CHECK_COMMAND.split())
# The check runs member build scripts and proc macros, so credential-shaped
# variables are withheld, as from the census script: by name, and any value
# carrying URL credentials (a database DSN with its password). The rest
# passes through (CARGO_TARGET_DIR, the toolchain's and the linker's
# variables), since an allowlist would break builds on hosts it was not
# written on; it still runs as the operator, as the full suite does.
# Where the check runs. The maintainer's host is not for heavy work (his
# rule, 16 November 2026), so a private config beside full-suite.remote
# sends it to a dev machine: `ssh=` (an ~/.ssh/config alias), `repo=` (a clone
# there) and `role=` (what the batch body calls the machine, never its
# name). `build` sends the batch as a git bundle over ssh, so nothing is
# pushed before the operator's publication check, and the far half
# (RUST_CHECK_REMOTE_SCRIPT) runs the check in one locked gate worktree
# there. Without the file the check runs here, as before; with it, only
# PSEUDOLIFE_RUST_CHECK_WHERE=local runs it here, and an unreachable machine
# is a check that did not run, never a fall back. The tool only reads the
# file (docs/dev/dev-machines.md).
RUST_CHECK_REMOTE = Path.home() / ".pseudolife-mcp" / "locks" / "rust-check.remote"
RUST_CHECK_WHERE_ENV = "PSEUDOLIFE_RUST_CHECK_WHERE"
RUST_CHECK_SSH = ("ssh",)
# Read once, when the tool starts on master's checkout: a member that edits
# the far half cannot change the check that judges its own batch.
# Missing only from a stripped copy of ops/: then only the remote check
# refuses, never `status`, `open` or `merge`.
try:
    RUST_CHECK_REMOTE_SCRIPT: str | None = (
        Path(__file__).resolve().with_name("rust-check-remote.ps1").read_text(encoding="utf-8"))
except OSError:
    RUST_CHECK_REMOTE_SCRIPT = None
try:
    RUST_HARNESS_REMOTE_SCRIPT: str | None = (
        Path(__file__).resolve().with_name("rust-harness-remote.ps1").read_text(encoding="utf-8"))
except OSError:
    RUST_HARNESS_REMOTE_SCRIPT = None
# A cold harness environment plus the run took about 18 minutes on the
# Windows dev VM (16 November 2026, 2876 tests); this only ends a hung one.
RUST_HARNESS_REMOTE_TIMEOUT = 5400
# Where `harness` writes its result, beside the suite's (ops/remote-suite.ps1).
SUITE_RESULTS = Path.home() / ".pseudolife-mcp" / "suite-results"
HARNESS_RESULT_KIND = "rust-harness"
HARNESS_ROLE = "Windows dev VM"
PYTEST_SUMMARY_RE = re.compile(r"^=*\s*(\d+ (passed|failed|errors?|skipped)\b.* in [\d.]+s.*?)\s*=*$")
try:
    DATABASE_LOCK_SCRIPT: str | None = (
        Path(__file__).with_name("dev-database-lock.ps1").read_text(encoding="utf-8"))
except OSError:
    DATABASE_LOCK_SCRIPT = None

# The command ssh runs there: read the script from stdin's first line and
# run it, leaving the rest of stdin (the bundle) to the script. Measured
# 16 November 2026: through Windows' ssh.exe an -EncodedCommand of 8 KB ran
# and one of 16 KB was refused as "not properly encoded", so the far half
# (17 KB encoded) cannot ride on the command line itself.
RUST_CHECK_BOOTSTRAP = base64.b64encode(
    ("$ProgressPreference = 'SilentlyContinue'; "
     "& ([scriptblock]::Create([Text.Encoding]::UTF8.GetString("
     "[Convert]::FromBase64String([Console]::In.ReadLine()))))").encode("utf-16-le")
).decode("ascii")
# A cold check on the Windows dev VM is minutes, a warm one seconds; this
# only ends a hung connection, as the keepalives end a dropped one.
RUST_CHECK_REMOTE_TIMEOUT = 3600
# The role reaches the public batch body, so it is one of these, never a
# machine's name (CLAUDE.md "Dev machines": cite a machine by role).
RUST_CHECK_ROLES = ("Windows dev VM", "Linux dev box", "remote dev machine")
RUST_CHECK_DEFAULT_ROLE = "remote dev machine"
# A path PowerShell reads as one single-quoted literal: no quote of any kind
# (it takes the typographic ones as quotes too), no `$` or backtick.
RUST_CHECK_REPO_RE = re.compile(r"[A-Za-z0-9 _.:\\/~-]+")
SECRET_ENV_RE = re.compile(r"TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL|AUTH|DSN|DATABASE_URL"
                           r"|(^|_)PAT$|(^|_)(API_)?KEY(_ID)?$", re.IGNORECASE)
URL_CREDENTIALS_RE = re.compile(r"://[^/@\s]+:[^/@\s]*@")


class Refusal(Exception):
    """A precondition failed; nothing was changed."""


def _run(argv: list[str], *, input: str | None = None, check: bool = True,
         **kwargs) -> subprocess.CompletedProcess:
    try:
        proc = subprocess.run(argv, capture_output=True, text=True,
                              encoding="utf-8", errors="replace", input=input,
                              **kwargs)
    except FileNotFoundError:
        raise Refusal(f"{argv[0]} is not on PATH") from None
    if check and proc.returncode != 0:
        raise Refusal(f"`{' '.join(argv)}` failed ({proc.returncode}): "
                      f"{proc.stderr.strip() or proc.stdout.strip()}")
    return proc


def git(*args: str, check: bool = True) -> subprocess.CompletedProcess:
    return _run(["git", *args], check=check)


def gh(*args: str, input: str | None = None) -> str:
    """Run gh and return its stdout (tests replace this function)."""
    return _run(["gh", *args], input=input).stdout


def _out(*args: str) -> str:
    return git(*args).stdout.strip()


@dataclass
class Member:
    number: int
    title: str
    sha: str
    url: str
    review: str
    checks: str
    labeled_at: str | None = None
    draft: bool = False
    checks_why: str = ""   # for `unverified`: the read that failed; for `failing`: the red checks
    report_only_red: tuple[str, ...] = ()   # red REPORT_ONLY_CHECK runs, shown, not counted
    snapshot_required: bool | None = None
    # Not required only because the head's own Rust run showed its scope
    # skipped the Rust lanes: `open` reads that run again before publishing.
    snapshot_ci_skip: bool = False
    snapshot: str = "not required"
    snapshot_why: str = ""
    rust_jobs: str = ""
    labels: tuple[str, ...] = ()   # label names, for the Python freeze exception


@dataclass
class Dropped:
    member: Member
    reason: str
    comment: bool = True
    commented: bool = False
    unlabelled: bool = False


@dataclass
class StackParent:
    number: int
    branch: str
    master: str  # Published bundle prerequisite; the parent head is Plan.base_sha.


@dataclass
class StackSource:
    branch: str
    head: str
    tree: str
    compile_carried: bool = False


@dataclass
class Plan:
    branch: str
    base_sha: str
    label: str = LABEL
    head: str = ""
    pr: int = 0      # the batch pull request, once `open` published it
    merged: list[Member] = field(default_factory=list)
    dropped: list[Dropped] = field(default_factory=list)
    markers: list[str] = field(default_factory=list)
    census_commit: str = ""   # the generated census commit, when there is one
    census_drift: list[str] = field(default_factory=list)   # manual shapes it withdrew
    census_conflicts: list[int] = field(default_factory=list)   # members regenerated after a conflict
    # Members whose head the batch already contained when `build` reached
    # them (a stacked child merged first, or a head already on master): no
    # merge commit of their own, so `open` and `merge` do not demand one.
    contained: list[int] = field(default_factory=list)
    # Pull requests whose own labelled change to the frozen package is in the
    # batch through another member's merge (a stacked child) although they
    # did not merge themselves: `open` and `merge` read their labels again.
    carried: list[int] = field(default_factory=list)
    # `passed` or `not needed`, which `open` accepts, or `failed: ...` or
    # `not run: ...`; empty for a plan built before the check existed.
    rust_check: str = ""
    # Where it ran: empty for this host with no remote configured (as before),
    # `local` when forced here, else the remote machine's role.
    rust_check_where: str = ""
    # Set by `build --after-drop` (docs/dev/merge-batches.md, "After a drop"):
    # the closed batch this one repeats without its culprit, and the file
    # lists that let it skip the suite and carry the closed batch's passes.
    after_drop: dict = field(default_factory=dict)
    stacked_parent: StackParent | None = None
    stacked_source: StackSource | None = None
    rust_check_recipe: str = ""
    # Each member head `build` judged by the pull request checks: (its pull
    # request number, why it fails them, or "" when it passed), so a merge
    # round after a census drop does not ask GitHub again. A build-time
    # record: never saved.
    hygiene: dict = field(default_factory=dict)

    @property
    def title(self) -> str:
        date, n = (BATCH_RE.fullmatch(self.branch) or STACKED_RE.fullmatch(self.branch)).groups()
        numbers = ", ".join(f"#{m.number}" for m in self.merged)
        return f"integrate: {date} batch {n} ({numbers})"

    @property
    def bundle_base(self) -> str:
        # Ship the open parent's objects too. A far clone might only have
        # origin/master, or the parent branch might disappear during transit.
        return self.stacked_parent.master if self.stacked_parent else self.base_sha

    @staticmethod
    def filename(branch: str) -> str:
        return branch.removeprefix(PREFIX) + ".json"

    @staticmethod
    def path(branch: str) -> Path:
        """Where `build` leaves the plan for `open`: inside this worktree's
        git directory, so it is never tracked or shared between worktrees."""
        return Path(_out("rev-parse", "--git-path", f"integrate-plans/{Plan.filename(branch)}"))

    def save(self) -> None:
        path = Plan.path(self.branch)
        path.parent.mkdir(parents=True, exist_ok=True)
        data = asdict(self)
        # Left out when empty, so the loader before `carried` existed
        # (Plan(**raw)) still reads the plan: a revert of the change that
        # added it, landed as a batch, runs that loader at `open`.
        if not data["carried"]:
            del data["carried"]
        if not data["rust_check_where"]:
            del data["rust_check_where"]
        if not data["after_drop"]:
            del data["after_drop"]
        if not data["census_conflicts"]:
            del data["census_conflicts"]
        del data["hygiene"]
        for key in ("stacked_parent", "stacked_source", "rust_check_recipe"):
            if not data[key]:
                del data[key]
        path.write_text(json.dumps(data, indent=2), encoding="utf-8")

    @staticmethod
    def load(branch: str, path: Path | None = None) -> Plan | None:
        path = path or Plan.path(branch)
        if not path.is_file():
            return None
        raw = json.loads(path.read_text(encoding="utf-8"))
        # A field this loader does not know (one a newer or reverted tool
        # wrote) is dropped, so a plan crosses tool versions; a missing one
        # takes its default.
        def known(cls, row):
            names = {f.name for f in fields(cls)}
            return {k: v for k, v in row.items() if k in names}

        raw = known(Plan, raw)
        for key, cls in (("stacked_parent", StackParent), ("stacked_source", StackSource)):
            if raw.get(key) is not None:
                raw[key] = cls(**known(cls, raw[key]))
        raw["merged"] = [Member(**known(Member, m)) for m in raw["merged"]]
        dropped = []
        for entry in raw["dropped"]:
            row = known(Dropped, entry)
            row["member"] = Member(**known(Member, row["member"]))
            dropped.append(Dropped(**row))
        raw["dropped"] = dropped
        return Plan(**raw)


# The ruleset's required checks (docs/specs/2026-10-19-merge-queue.md, read
# from ruleset 19138403): `merge` waits until each has reported, so a head
# where only the fast `scope` or `guards` finished never passes.
REQUIRED_CHECKS = ("test", "Parity / ubuntu-latest", "Parity / windows-latest")
# The only conclusions `merge` counts as passing; anything else is red or
# still running.
PASSING = {"SUCCESS", "SKIPPED", "NEUTRAL"}
# Members confirm on GitHub's own schedule after the merge: ask for up to
# MEMBER_WAIT_SECONDS before accepting a head that is on master unmarked.
MEMBER_WAIT_SECONDS = 120
MEMBER_POLL_SECONDS = 10
_sleep = time.sleep
_clock = time.monotonic

# Conclusions that are a known failure on a member's own head. CANCELLED is
# not one: a run cancelled by hand (maintainer, 2026-10-29: cancel CI that is
# not part of a batch) or by a re-trigger gave no verdict, and the batch's CI
# is its members' CI. `merge` still counts a cancelled batch check as red
# (PASSING, above).
FAILED = {"FAILURE", "TIMED_OUT", "ACTION_REQUIRED", "STARTUP_FAILURE", "ERROR"}
CANCELLED = "CANCELLED"
# (workflow name, check-name prefix) of the one report-only check on a
# member's head: rust.yml's frozen-probes job, "Frozen judge probes (report
# only) / <os>", which runs only on ordinary pull requests, gates nothing
# and is shown but never counted, because a lost probe runner (issue #1519)
# says nothing about the change. A test pins that only that job produces
# the prefix. `merge` does not use it: the probe never runs in a batch.
REPORT_ONLY_CHECK = ("Rust shim", "Frozen judge probes (report only) / ")
# GitHub reports a job that ran past its timeout-minutes as CANCELLED, not
# TIMED_OUT, and the runner annotates it with this message (jobs
# 116301727515 and 116323387861, 2026-10-15: "The job has exceeded the
# maximum execution time of 25m0s"; runners in 2023-24 wrote "The job
# running on runner <name> has exceeded ..."). Such a head likely hangs, so
# it stays a known failure.
TIMEOUT_ANNOTATION = re.compile(
    r"The job (running on runner .+ )?has exceeded the maximum execution time")
_ACTIONS_JOB = re.compile(r"/actions/runs/\d+/job/(\d+)(?:[?#].*)?$")
SNAPSHOT_WORKFLOW = ".github/workflows/rust.yml"
SNAPSHOT_JOBS = ("Rust / ubuntu-latest", "Rust / windows-latest")
SNAPSHOT_STEP = "Replay touched PR goldens"
SNAPSHOT_SELECTOR = "rust/ci/pr_precheck.py"

# Execute only the frozen base's selector code in an isolated interpreter;
# the checkout's Python files are inputs read as text, never imported. CI's
# scope verdict comes from the base's own rust/ci/docs_scope.py, copied with
# what it imports (DOCS_SCOPE_FILES) to a temporary directory; a base
# without its pull_request_skips_rust skips nothing. It prints whether any
# path reaches snapshot rows, whether scope skips the Rust lanes whatever
# its docs lane does, and whether it skips them once the docs lane is
# selected (which also needs that lane's test selection to succeed).
_SNAPSHOT_INPUTS = """import json, pathlib, sys, types
data = json.load(sys.stdin)
root = pathlib.Path(data['root'])
scope = types.ModuleType('parity_scope')
scope.__file__ = str(root / 'rust/ci/parity_scope.py')
sys.modules['parity_scope'] = scope
exec(compile(data['scope'], scope.__file__, 'exec'), scope.__dict__)
selector = types.ModuleType('snapshot_selector')
selector.__file__ = str(root / 'rust/ci/pr_precheck.py')
exec(compile(data['selector'], selector.__file__, 'exec'), selector.__dict__)
files = data['files']
always = with_docs_lane = False
if data['ci_scope']:
    sys.path.insert(0, data['ci_scope'])
    from rust.ci import docs_scope
    verdict = getattr(docs_scope, 'pull_request_skips_rust', None)
    if verdict is not None:
        always = verdict(files, data['regular'], docs_lane=False) is True
        with_docs_lane = verdict(files, data['regular']) is True
print(json.dumps([any(selector.rows_for(path, {}) for path in files), always, with_docs_lane]))
"""
SCOPE_JOB = "Scope"
# A matrix job its `if` skipped is reported unexpanded, under its template.
UNEXPANDED_RUST_JOB = "Rust / ${{ matrix.os }}"
REGULAR_MODES = frozenset({"000000", "100644", "100755"})


def _net_diff(base: str, tree: str) -> tuple[list[str], bool]:
    """The paths a merge tree changes against `base`, and whether every old
    and new mode is a regular file, as CI's `changed_paths` reads them."""
    raw = _out("diff", "--raw", "-z", "--no-renames", base, tree)
    if not raw:
        return [], True
    if not raw.endswith("\0"):
        raise ValueError("incomplete raw Git diff")
    records = raw[:-1].split("\0")
    if len(records) % 2:
        raise ValueError("malformed raw Git diff record")
    paths, regular = [], True
    for metadata, path in zip(records[::2], records[1::2]):
        if not metadata.startswith(":") or not path:
            raise ValueError("malformed raw Git diff record")
        old_mode, new_mode = metadata[1:].split()[:2]
        regular = regular and {old_mode, new_mode} <= REGULAR_MODES
        paths.append(path)
    return paths, regular


def _has_snapshot_selector(base: str) -> bool:
    # A pre-feature base has no checkpoint to require. A failed Git read
    # raises instead of being mistaken for an absent selector.
    return bool(_out("ls-tree", base, "--", SNAPSHOT_SELECTOR))


@functools.lru_cache(maxsize=None)
def _base_has_snapshot_admission(base: str) -> bool:
    """Read the frozen builder's Member schema without executing its code."""
    try:
        tree = ast.parse(_out("show", f"{base}:ops/integrate.py"))
    except (Refusal, SyntaxError) as exc:
        raise Refusal(_unread("the base builder's admission schema", exc)
                      + "; fix that read and retry open") from None
    return any(isinstance(node, ast.ClassDef) and node.name == "Member" and any(
        isinstance(field, ast.AnnAssign) and isinstance(field.target, ast.Name)
        and field.target.id == "snapshot_required" for field in node.body)
        for node in tree.body)


def _snapshot_requirement(member: Member, base: str,
                          rollup: list[dict] | None = None) -> tuple[bool | None, str]:
    try:
        if not _has_snapshot_selector(base):
            return False, ""
        if _fetch_head(member.number) != member.sha:
            return None, "the PR head moved while snapshot admission was read; retry build"
        merged = git("merge-tree", "--write-tree", "--name-only", "--no-messages",
                     base, member.sha, check=False)
        if merged.returncode == 1:
            # Keep conflicts on the existing merge/drop path, rather than
            # waiting for CI that GitHub cannot run on a conflicting PR.
            # Budget-only conflicts retain normalization and batch CI.
            return False, "snapshot admission deferred to conflict handling (budget normalization or drop)"
        if merged.returncode != 0 or not merged.stdout.strip():
            raise ValueError("the PR merge tree could not be read")
        tree = merged.stdout.splitlines()[0]
        # CI diffs its synthetic PR merge against the base parent. A
        # three-dot diff would retain runtime edits already landed on base.
        files, regular = _net_diff(base, tree)
        payload = {"root": _out("rev-parse", "--show-toplevel"),
                   "selector": _out("show", f"{base}:{SNAPSHOT_SELECTOR}"),
                   "scope": _out("show", f"{base}:{CI_SCOPE_CODE}"),
                   "files": sorted(files), "regular": regular, "ci_scope": None}
        with tempfile.TemporaryDirectory(prefix="integrate-snapshot-scope-") as tmp:
            if _out("ls-tree", base, "--", DOCS_SCOPE):
                for path in DOCS_SCOPE_FILES:
                    target = Path(tmp) / path
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.write_text(_out("show", f"{base}:{path}") + "\n", encoding="utf-8")
                payload["ci_scope"] = tmp
            # -S too: an installed package named `rust` or `ops` must not
            # shadow the base's copies.
            result = _run([sys.executable, "-I", "-S", "-c", _SNAPSHOT_INPUTS],
                          input=json.dumps(payload), check=False)
        if result.returncode:
            return None, ("the frozen snapshot input selector failed: "
                          + ((result.stderr or "").strip().splitlines() or ["no output"])[-1]
                          + "; retry build after fixing its inputs")
        verdict = json.loads(result.stdout)
        if (not isinstance(verdict, list) or len(verdict) != 3
                or not all(type(value) is bool for value in verdict)):
            raise ValueError("snapshot input selector returned no three booleans")
        rows, always, with_docs_lane = verdict
        if not rows or always:
            return False, ""
        if not with_docs_lane:
            return True, ""
    except (Refusal, OSError, ValueError) as exc:
        return None, _unread("snapshot inputs", exc) + "; retry build"
    # Only the docs lane skips these paths, and CI selects it only when its
    # test selection succeeds: the head's own run must show the skip.
    state, why = _scope_skip(member.sha, rollup)
    member.snapshot_ci_skip = state == "skipped"
    return {"skipped": (False, ""), "ran": (True, "")}.get(state, (None, why))


# `build` reads the scope skip to admit a member and `open` reads it again
# before publishing, so a retry names whichever of the two reported it.
_SCOPE_RETRY = "retry build (or open, if open reported this)"


def _scope_skip(sha: str, rollup: list[dict] | None) -> tuple[str, str]:
    """How the head's own pull-request run of the Rust workflow treated its
    Rust lanes: `skipped` only once that run's latest attempt completed
    successfully with its Scope job passed and the Rust job skipped
    unexpanded; `ran` when that attempt expanded a snapshot job (then its
    replay is the evidence); otherwise `pending`, with why. The rollup's
    Scope checks only locate the run (the newest one of this head's
    pull-request event and workflow); the verdict comes from the job list
    of the run's latest attempt, as ops/ci_batch_passed.py reads one, so a
    rerun's own jobs decide. Reads Actions metadata, never logs."""
    wait = ("the Rust workflow has not shown on the PR head whether its scope skips the Rust "
            "lanes (its pull-request run has not finished); " + _SCOPE_RETRY + " once it has")
    try:
        runs: dict[int, dict] = {}
        for check in rollup or []:
            if check.get("name") != SCOPE_JOB or "context" in check:
                continue
            match = _ACTIONS_JOB.search(check.get("detailsUrl") or "")
            if not match:
                continue
            meta = json.loads(gh("api", f"repos/{{owner}}/{{repo}}/actions/jobs/{match.group(1)}"))
            run_id = int(meta["run_id"])
            run = json.loads(gh("api", f"repos/{{owner}}/{{repo}}/actions/runs/{run_id}"))
            if (meta.get("head_sha") == sha and run.get("head_sha") == sha
                    and meta.get("name") == SCOPE_JOB and run.get("event") == "pull_request"
                    and str(run.get("path", "")).split("@", 1)[0] == SNAPSHOT_WORKFLOW):
                runs[run_id] = run
        if not runs:
            return "pending", wait
        run = max(runs.values(), key=lambda run: (str(run.get("created_at", "")), int(run.get("id") or 0)))
        run_id, attempt = int(run["id"]), int(run["run_attempt"])
        jobs = _attempt_jobs(run_id, attempt)
        if any(job.get("name") in SNAPSHOT_JOBS for job in jobs):
            return "ran", ""
        scope = [job for job in jobs if job.get("name") == SCOPE_JOB]
        if run.get("status") != "completed" or any(job.get("status") != "completed" for job in scope):
            return "pending", wait
        if (str(run.get("conclusion")).lower() == "success" and len(scope) == 1
                and str(scope[0].get("conclusion")).lower() == "success"
                and any(job.get("name") == UNEXPANDED_RUST_JOB and str(job.get("conclusion")).lower() == "skipped"
                        for job in jobs)):
            return "skipped", ""
        scope_ended = ", ".join(str(job.get("conclusion")).lower() for job in scope) or "absent"
        return "pending", (f"the Rust workflow's pull-request run {run_id} (attempt {attempt}) on the PR "
                           f"head ended {str(run.get('conclusion')).lower()} (Scope {scope_ended}) without "
                           "showing that its scope skipped the Rust lanes; rerun the Rust workflow or "
                           "push a new commit")
    except (Refusal, KeyError, TypeError, ValueError) as exc:
        return "pending", _unread("the Rust workflow's scope job metadata", exc) + "; " + _SCOPE_RETRY


def _attempt_jobs(run_id: int, attempt: int) -> list[dict]:
    """Every job of one attempt of a workflow run, across pages."""
    jobs: list[dict] = []
    page = 1
    while True:
        listing = json.loads(gh("api", f"repos/{{owner}}/{{repo}}/actions/runs/{run_id}/attempts/"
                                       f"{attempt}/jobs?per_page=100&page={page}"))
        if not isinstance(listing, dict) or not isinstance(listing.get("jobs"), list) \
                or not isinstance(listing.get("total_count"), int):
            raise ValueError(f"the jobs of run {run_id} attempt {attempt} could not be read")
        jobs.extend(job for job in listing["jobs"] if isinstance(job, dict))
        if len(jobs) >= listing["total_count"] or not listing["jobs"]:
            if len(jobs) < listing["total_count"]:
                raise ValueError(f"the jobs of run {run_id} attempt {attempt} ended at {len(jobs)} "
                                 f"of {listing['total_count']}")
            return jobs
        page += 1


def _snapshot_state(sha: str, rollup: list[dict] | None,
                    required: bool | None) -> tuple[str, str]:
    """Read the exact Actions jobs and step, never their output text."""
    if required is False:
        return "not required", ""
    if required is None:
        return "unverified", "snapshot inputs have not been verified; rebuild the batch"
    eligible, runs = [], {}
    try:
        for check in rollup or []:
            name = check.get("name")
            if name not in SNAPSHOT_JOBS or "context" in check:
                continue
            match = _ACTIONS_JOB.search(check.get("detailsUrl") or "")
            if not match:
                continue
            meta = json.loads(gh("api", f"repos/{{owner}}/{{repo}}/actions/jobs/{match.group(1)}"))
            run_id = int(meta["run_id"])
            if run_id not in runs:
                runs[run_id] = json.loads(gh("api", f"repos/{{owner}}/{{repo}}/actions/runs/{run_id}"))
            run = runs[run_id]
            if (meta.get("head_sha") != sha or run.get("head_sha") != sha
                    or meta.get("name") != name or run.get("event") != "pull_request"
                    or str(run.get("path", "")).split("@", 1)[0] != SNAPSHOT_WORKFLOW
                    or int(meta["run_attempt"]) != int(run["run_attempt"])):
                continue
            eligible.append({"name": name, "workflowName": SNAPSHOT_WORKFLOW,
                             "status": meta["status"], "conclusion": meta.get("conclusion"),
                             "startedAt": meta.get("started_at"), "completedAt": meta.get("completed_at"),
                             "snapshot_meta": meta})
        latest = {check["name"]: check["snapshot_meta"] for check in _latest_checks(eligible)}
        waiting = []
        for name in SNAPSHOT_JOBS:
            meta = latest.get(name)
            steps = meta.get("steps", []) if meta else []
            matches = [step for step in steps if step.get("name") == SNAPSHOT_STEP]
            if len(matches) != 1:
                if meta and _check_state(meta) == CANCELLED:
                    waiting.append(f"{name} was cancelled before replay; push a new commit or rerun the Rust workflow")
                elif meta and meta.get("status") == "completed":
                    waiting.append(f"{name}: exact replay step absent or ambiguous; push a head containing "
                                   "the step (merge master forward if needed), or rerun the Rust workflow")
                else:
                    waiting.append(name)
                continue
            step = matches[0]
            conclusion = str(step.get("conclusion") or "").upper()
            if conclusion in FAILED:
                return "failing", f"{name}: {SNAPSHOT_STEP} is red on the PR head"
            if step.get("status") != "completed" or conclusion not in PASSING:
                if conclusion == CANCELLED or _check_state(meta) == CANCELLED:
                    waiting.append(f"{name} was cancelled before replay finished; push a new commit or rerun the Rust workflow")
                else:
                    waiting.append(name)
                continue
            if conclusion == "SKIPPED":
                prior = [s for s in steps if int(s["number"]) < int(step["number"])]
                if any(_check_state(s) == CANCELLED for s in prior):
                    waiting.append(f"{name} was cancelled before replay; push a new commit or rerun the Rust workflow")
                elif any(_check_state(s) in FAILED for s in prior):
                    # continue-on-error prerequisites can fail legitimately
                    # when this OS has no goldens. The job's verdict decides.
                    if _check_state(meta) in FAILED:
                        return "failing", f"{name}: snapshot replay skipped in a failed job"
                    if meta.get("status") != "completed" or _check_state(meta) not in PASSING:
                        waiting.append(name)
        if waiting:
            return "pending", "own-head snapshot replay is pending: " + ", ".join(waiting)
        return "satisfied", ""
    except (Refusal, KeyError, TypeError, ValueError) as exc:
        return "unverified", _unread("snapshot job metadata", exc) + "; retry build/open"


def _check_state(check: dict) -> str:
    """A CheckRun's conclusion or a StatusContext's state, upper-cased."""
    return (check.get("conclusion") or check.get("state") or "").upper()


def _checks(rollup: list[dict] | None) -> str:
    """One word for a head's CI: green, pending, cancelled, unverified,
    failing or none (`_checks_why`)."""
    return _checks_why(rollup)[0]


def _report_only(check: dict) -> bool:
    """Whether a rollup entry is the report-only check: an Actions check run
    of exactly REPORT_ONLY_CHECK's workflow whose name starts with its prefix."""
    workflow, prefix = REPORT_ONLY_CHECK
    return (check.get("__typename") != "StatusContext" and "context" not in check
            and check.get("workflowName") == workflow
            and str(check.get("name") or "").startswith(prefix))


def _report_only_red(rollup: list[dict] | None) -> tuple[str, ...]:
    """The report-only checks whose latest run did not pass, by name."""
    return tuple(sorted({_check_name(check) for check in _latest_checks(rollup)
                         if _report_only(check) and not _unfinished(check)
                         and _check_state(check) not in PASSING}))


def _checks_why(rollup: list[dict] | None) -> tuple[str, str]:
    """(one word for a head's CI, why) over every check but the report-only
    one (REPORT_ONLY_CHECK, which `_report_only_red` lists separately); for
    `failing` the why names the red checks."""
    counted = [check for check in rollup or [] if not _report_only(check)]
    word, why = _counted_checks_why(counted if rollup else rollup)
    if word == "failing" and not why:
        red = sorted({_check_name(check) for check in _standing_failures(counted)})
        why = ", ".join(red)
    return word, why


def _counted_checks_why(rollup: list[dict] | None) -> tuple[str, str]:
    """(one word for a head's CI, why): green, pending, cancelled,
    unverified, failing or none; `failing` and `unverified` keep a member
    out of a batch, and for `unverified` the why names the read that failed.

    A cancelled Actions job that is the latest attempt of its check is read
    for the runner's timeout annotation: a timeout is `failing`, and
    annotations that cannot be read leave the head `unverified` (retry).
    A FAILURE of a gate job counts as cancelled when it failed at its
    cancelled-need step only because jobs it needs were cancelled
    (`_gate_cancelled`); any other failure is `failing` before any read.

    A failure is counted unless a run of the same check finished after it
    started (`_standing_failures`): a head carries one run per event for
    workflows such as Python freeze, so a failure made before a
    `freeze-exception` label is superseded by the labelled event's run,
    while a newer failure still outweighs an older success, and an older
    run that is still going hides nothing."""
    if not rollup:
        return "none", ""
    failures = _standing_failures(rollup)
    if any(_check_state(check) != "FAILURE"
           or not _ACTIONS_JOB.search(check.get("detailsUrl") or "")
           for check in failures):
        return "failing", ""                # no gate's failure: nothing to read
    local: dict = {}
    if failures:
        local = _local_workflows()
        gates = _local_gates(local)
        if not all(_gate_named(check, gates) for check in failures):
            return "failing", ""            # the checkout defines no such gate
    latest = {id(check) for check in _latest_checks(rollup)}
    pending = cancelled = False
    unread = ""                             # the first read that failed
    runs: dict = {}
    probes: dict = {}
    for check in failures:
        verdict, why = _gate_cancelled(check, runs, probes, local)
        if verdict is False:
            return "failing", ""
        cancelled = True
        unread = unread or (why if verdict is None else "")
    for check in rollup:
        if _check_state(check) == CANCELLED:
            if id(check) not in latest:
                continue                    # an attempt a rerun replaced
            job = _ACTIONS_JOB.search(check.get("detailsUrl") or "")
            if not job:
                cancelled = True            # no Actions job: no annotations
                continue
            timed_out, why = _probe_timeout(job.group(1), probes)
            if timed_out:
                return "failing", ""
            cancelled = True
            unread = unread or (why if timed_out is None else "")
    pending = any(_unfinished(check) for check in rollup
                  if _check_state(check) != CANCELLED)
    return (("unverified", unread) if unread else ("pending", "") if pending
            else ("cancelled", "") if cancelled else ("green", ""))


def _unread(what: str, exc: BaseException) -> str:
    """`<what> could not be read (<cause>)`, with gh's first line as the cause."""
    if isinstance(exc, Refusal):
        cause = (str(exc).strip().splitlines() or ["no answer"])[0]
    else:
        cause = f"unexpected reply: {type(exc).__name__}: {exc}"
    return f"{what} could not be read ({cause})"


def _probe_timeout(job_id: str, probes: dict) -> tuple[bool | None, str]:
    """Whether a cancelled Actions job ran past its timeout-minutes, from the
    runner's annotation read by the job's id (its check-run id); None (with
    why) when the annotations cannot be read. `probes` caches the answer by
    job id within one `_checks_why`."""
    if job_id in probes:
        return probes[job_id]
    try:
        # Every page (a job's own annotations can come first), one JSON
        # string per message so a multi-line message is matched whole.
        out = gh("api", f"repos/{{owner}}/{{repo}}/check-runs/{job_id}/annotations",
                 "--paginate", "--jq", ".[].message | @json")
        messages = [json.loads(line) for line in out.splitlines() if line.strip()]
        answer: tuple[bool | None, str] = (
            any(isinstance(m, str) and TIMEOUT_ANNOTATION.match(m) for m in messages), "")
    except (Refusal, ValueError) as exc:
        answer = (None, _unread(f"the annotations of job {job_id}", exc))
    probes[job_id] = answer
    return answer


# A gate job runs under `always()` and fails unless the jobs it needs passed,
# so a cancel that stopped those jobs still leaves it FAILURE: rust.yml's
# `Parity / <os>` on #1059's head 3dda95a1 (run 40992819326, job
# 123859514294, 2026-10-30) failed only because `Rust / <os>` was cancelled.
# Its check run carries no cause (annotation "Process completed with exit
# code 1"), so the cause is read from the workflow, the job's steps and the
# run's jobs. Without `always()` a job is skipped once its run is cancelled,
# so it cannot fail this way and its FAILURE stays its own.
_ALWAYS = re.compile(r"\balways\(\s*\)")
_EXPRESSION = re.compile(r"\$\{\{.*?\}\}", re.S)
# The gate step that fails exactly when a job it needs was cancelled (and
# skips the verdict step then), so a failure there has no other cause; a
# gate without it fails at its verdict, which a broken verdict script would
# do as well (Codex's repro on #1068: a `throw` there beside a cancelled
# need), so it is never downgraded. Only these keys, which change nothing
# the step does beyond its condition and command.
CANCEL_STEP_IF = "${{ contains(needs.*.result, 'cancelled') }}"
CANCEL_STEP_RUN = "exit 1"
CANCEL_STEP_KEYS = {"name", "id", "if", "run"}
# Gate job keys that change how a step starts (its directory, shell,
# environment or machine) before its script runs, so the cancelled-need
# step could fail on them: a gate carrying any is never downgraded. Its
# other keys, and the workflow's `defaults` and `env`, must equal the
# checkout's copy, which the gate already runs under.
GATE_STEP_SETTINGS = {"defaults", "env", "container", "services"}
WORKFLOW_STEP_SETTINGS = ("defaults", "env")
# The runner's own first step: workflow step i (from 0) is API step i + 2.
SETUP_STEP = "Set up job"
# A job conclusion that is no failure on the head: a skip the gate admits or
# rejects by design, or a cancel (whose timeout is read separately).
_NO_VERDICT = {"success", "skipped", "neutral", "cancelled"}


def _yaml():
    try:
        import yaml   # PyYAML, a project dependency; only a failed check needs it
    except ImportError:
        raise Refusal("telling a gate failed by cancelled jobs from a real failure "
                      "reads the workflow with PyYAML, a project dependency this "
                      "Python lacks; nothing was changed: run `python -m pip install "
                      "pyyaml` (or use the project's environment) and try again") from None
    return yaml


def _template(name: str) -> re.Pattern:
    """A `name:` template as the names GitHub gives its runs: every `${{ }}`
    expression matches any text (a skipped matrix job keeps it literally)."""
    return re.compile(".+".join(re.escape(part) for part in _EXPRESSION.split(name)))


def _job_pattern(job_id: str, job: dict) -> re.Pattern:
    """What a workflow job's runs are named: its `name` template, or its id,
    which a matrix leg suffixes with its values in parentheses. A named
    matrix job whose name holds no expression may get that suffix too; no
    run here confirms it, so such a job matches none of its runs and its
    gate is never downgraded (it stays failing)."""
    name = job.get("name")
    if not isinstance(name, str):
        return re.compile(re.escape(job_id) + r"( \(.+\))?")
    return _template(name)


def _workflow(text: str, where: str) -> dict:
    """A workflow file parsed, its jobs keyed by id as text."""
    yaml = _yaml()
    try:
        data = yaml.safe_load(text)
    except yaml.YAMLError as exc:
        raise ValueError(f"{where} is no YAML: {exc}") from exc
    jobs = data.get("jobs") if isinstance(data, dict) else None
    if not isinstance(jobs, dict):
        raise ValueError(f"{where} defines no jobs")
    return dict(data, jobs={str(k): v for k, v in jobs.items() if isinstance(v, dict)})


def _needs(job: dict) -> set[str]:
    needs = job.get("needs") or []
    return {needs} if isinstance(needs, str) else {str(n) for n in needs}


def _is_gate(job: dict) -> bool:
    return bool(_needs(job)) and bool(_ALWAYS.search(str(job.get("if", ""))))


def _local_workflows() -> dict[str, dict]:
    """This checkout's workflows by workflow name. `build` reads them on
    origin/master and `open` on the batch branch, whose members can add or
    change a gate: that only widens the gate filter, and a gate whose
    settings differ from the batch's copy is still refused."""
    _yaml()
    folder = Path(_out("rev-parse", "--show-toplevel")) / ".github" / "workflows"
    workflows = {}
    for path in sorted(folder.glob("*.y*ml")):
        try:
            data = _workflow(path.read_text(encoding="utf-8"), path.name)
        except (OSError, ValueError):
            continue                        # unreadable here: no gate seen
        workflows.setdefault(str(data.get("name") or f".github/workflows/{path.name}"), data)
    return workflows


def _local_gates(workflows: dict[str, dict]) -> list[tuple[str, re.Pattern]]:
    """(workflow name, run-name pattern) of every gate job in the checkout's
    workflows, the filter that keeps a plain failure from any API read. A
    gate only the member's head defines is not seen, so its failure stays
    failing."""
    return [(name, _job_pattern(job_id, job))
            for name, data in workflows.items()
            for job_id, job in data["jobs"].items() if _is_gate(job)]


def _gate_named(check: dict, gates: list[tuple[str, re.Pattern]]) -> bool:
    return any(workflow == check.get("workflowName") and pattern.fullmatch(_check_name(check))
               for workflow, pattern in gates)


def _is_cancel_step(step: dict) -> bool:
    """Named, with exactly `if: CANCEL_STEP_IF` and `run: exit 1`, and no key
    but CANCEL_STEP_KEYS."""
    return (set(step) <= CANCEL_STEP_KEYS and isinstance(step.get("name"), str)
            and isinstance(step.get("if"), str) and step["if"].strip() == CANCEL_STEP_IF
            and isinstance(step.get("run"), str) and step["run"].strip() == CANCEL_STEP_RUN)


def _gate_steps(head: dict, gate_id: str, local: dict | None) -> tuple[list[str], int] | None:
    """(the gate's step names, its cancelled-need step's index) when the
    gate at the head can only fail that step on a cancel: no key in
    GATE_STEP_SETTINGS, its other keys but `steps` and the workflow's
    `defaults` and `env` equal to `local` (the checkout's copy), every step a
    `run` step (no action, so no pre or post step) with a unique literal
    name, and exactly one cancelled-need step. None otherwise."""
    gate = head["jobs"][gate_id]
    mine = (local or {}).get("jobs", {}).get(gate_id)
    if not isinstance(mine, dict) or GATE_STEP_SETTINGS & set(gate):
        return None
    if ({k: v for k, v in gate.items() if k != "steps"}
            != {k: v for k, v in mine.items() if k != "steps"}):
        return None
    if any(head.get(key) != local.get(key) for key in WORKFLOW_STEP_SETTINGS):
        return None
    steps = gate.get("steps")
    if not isinstance(steps, list) or not all(isinstance(s, dict) for s in steps):
        return None
    names = [s.get("name") for s in steps]
    if (any(not isinstance(n, str) or "${{" in n for n in names)
            or len(set(names)) != len(names)
            or any("uses" in s or not isinstance(s.get("run"), str) for s in steps)):
        return None
    cancels = [i for i, s in enumerate(steps) if _is_cancel_step(s)]
    return (names, cancels[0]) if len(cancels) == 1 else None


def _failed_at_cancel_step(steps: list, names: list[str], index: int) -> bool:
    """Whether a gate job's API steps are the workflow's, in place, and the
    one that failed is its cancelled-need step: API step 1 is the runner's
    SETUP_STEP, workflow step i is API step i + 2 under its own name, and
    every other step succeeded or skipped."""
    ran = {int(step["number"]): (str(step["name"]), step.get("conclusion")) for step in steps}
    if ran.get(1, ("",))[0] != SETUP_STEP:
        return False
    if any(ran.get(i + 2, ("",))[0] != name for i, name in enumerate(names)):
        return False
    failed = [number for number, (_, c) in ran.items() if c not in ("success", "skipped")]
    return failed == [index + 2] and ran[index + 2][1] == "failure"


def _static_parity_peer(gate_id: str, jobs: dict) -> str | None:
    """Match the same verdict split into two static required check names."""
    systems = {"parity": "ubuntu-latest", "parity-windows": "windows-latest"}
    if gate_id not in systems or not systems.keys() <= jobs.keys():
        return None
    for job_id, system in systems.items():
        job = jobs[job_id]
        if job.get("name") != f"Parity / {system}" or job.get("runs-on") != system or "strategy" in job:
            return None
    common = [{k: v for k, v in jobs[job_id].items() if k not in ("name", "runs-on")}
              for job_id in systems]
    return next(job_id for job_id in systems if job_id != gate_id) if common[0] == common[1] else None


def _gate_cancelled(check: dict, runs: dict, probes: dict,
                    local: dict[str, dict]) -> tuple[bool | None, str]:
    """Whether a FAILURE check is a gate that failed only because jobs it
    needs were cancelled, with why when that cannot be read. All must hold:

    - its job in the workflow file at the run's head commit runs under
      `always()`, has `needs` and can fail its cancelled-need step on
      nothing but a cancel (`_gate_steps`, against the checkout's copy in
      `local`). GitHub runs a pull request's workflow from its merge ref,
      which the API does not name, so every job the run lists must match a
      job of that file, or the downgrade is refused;
    - that step is, by position and name, the only one that failed, on this
      leg and on every other failed leg of the gate in the run attempt,
      whether the rollup lists that leg or not (`_failed_at_cancel_step`).
      The two static Parity jobs count as legs only when their verdict
      definitions agree and both match the checkout's cancel contract.
      A leg may also run no step at all in an attempt that concluded
      `cancelled` (cancelled while starting, so it gave no verdict);
    - no other job in the run attempt failed, timed out or needs action
      (the report-only check aside, REPORT_ONLY_CHECK), and none the gate
      needs is unfinished;
    - a job it needs, and nothing outside its needs, was cancelled, and no
      such job ran past its timeout.

    False when that is not proven; None when GitHub's record cannot be read.
    `runs` caches each run attempt's and job's read, `probes` the timeout
    reads."""
    job = _ACTIONS_JOB.search(check.get("detailsUrl") or "")
    if not job:
        return False, ""

    def job_meta(job_id: str) -> dict:
        if ("job", job_id) not in runs:
            runs[("job", job_id)] = json.loads(
                gh("api", f"repos/{{owner}}/{{repo}}/actions/jobs/{job_id}"))
        return runs[("job", job_id)]

    what = f"job {job.group(1)}"
    try:
        meta = job_meta(job.group(1))
        key = (int(meta["run_id"]), int(meta["run_attempt"]))
        if key not in runs:
            what = f"run {key[0]}"
            run = json.loads(gh("api", f"repos/{{owner}}/{{repo}}/actions/runs/{key[0]}"))
            path, head = str(run["path"]).split("@", 1)[0], str(meta["head_sha"])
            what = f"{path} at {head[:12]}"
            data = _workflow(gh("api", "-H", "Accept: application/vnd.github.raw+json",
                                f"repos/{{owner}}/{{repo}}/contents/{path}?ref={head}"), what)
            what = f"the jobs of run {key[0]} attempt {key[1]}"
            out = gh("api", "--paginate",
                     f"repos/{{owner}}/{{repo}}/actions/runs/{key[0]}/attempts/{key[1]}/jobs"
                     # 100 a page made GitHub answer 502 on every try for a
                     # 140-job attempt (run 40995606796, 2026-10-30); 50 worked.
                     "?per_page=50", "--jq", ".jobs[] | @json")
            # The run's record describes its latest attempt only.
            ended = run.get("conclusion") if int(run.get("run_attempt") or 0) == key[1] else None
            runs[key] = (data, [json.loads(line) for line in out.splitlines() if line.strip()],
                         ended)
        data, listed, ended = runs[key]
        defs = data["jobs"]
        what = f"the jobs of run {key[0]} attempt {key[1]}"
        patterns = {job_id: _job_pattern(job_id, d) for job_id, d in defs.items()}

        def owners(name: str) -> set[str]:
            return {job_id for job_id, p in patterns.items() if p.fullmatch(name)}

        gate = owners(str(meta["name"]))
        if len(gate) != 1:
            return False, ""                # not one job of this workflow
        gate_id = gate.pop()
        definition = defs[gate_id]
        needs = _needs(definition)
        shape = _gate_steps(data, gate_id, local.get(str(check.get("workflowName"))))
        if not _is_gate(definition) or shape is None:
            return False, ""                # no gate, or none that names a cancel
        shapes = {gate_id: shape}
        peer = _static_parity_peer(gate_id, defs)
        if peer is not None:
            peer_shape = _gate_steps(data, peer, local.get(str(check.get("workflowName"))))
            if peer_shape is not None:
                shapes[peer] = peer_shape
        if any(not owners(str(other["name"])) for other in listed):
            return False, ""                # the run is not this file's
        legs = [(str(meta["id"]), gate_id)] + [
            (str(other["id"]), next(iter(named))) for other in listed
            if len(named := owners(str(other["name"]))) == 1 and named <= shapes.keys()
            and other.get("id") != meta.get("id")
            and other.get("conclusion") is not None
            and other.get("conclusion") not in _NO_VERDICT]
        stepless = []
        for leg, owner in legs:
            names, index = shapes[owner]
            what = f"job {leg}"
            leg_meta = job_meta(leg)
            steps = leg_meta.get("steps")
            if steps == [] and ended == "cancelled" and leg_meta.get("conclusion") == "failure":
                # Cancelling the attempt while this leg was starting failed it
                # before any step ran (#1074's 7cb16da6), so it gave no
                # verdict; the needed jobs below still decide.
                stepless.append(leg)
                continue
            if not isinstance(steps, list) or not steps:
                return None, f"the steps of job {leg} could not be read (none listed)"
            what = f"the steps of job {leg}"
            if not _failed_at_cancel_step(steps, names, index):
                return False, ""            # this leg failed for another reason
        what = f"the jobs of run {key[0]} attempt {key[1]}"
        cancelled = []
        for other in listed:
            named = owners(str(other["name"]))
            if other.get("id") == meta.get("id") or (len(named) == 1 and named <= shapes.keys()):
                continue                    # a leg of this gate, read above
            if _report_only({"workflowName": check.get("workflowName"),
                             "name": other.get("name")}):
                continue                    # shown, never counted (REPORT_ONLY_CHECK)
            conclusion = other.get("conclusion")
            if conclusion is not None and conclusion not in _NO_VERDICT:
                return False, ""            # a job of the run failed
            if not named & needs:
                continue
            if conclusion is None:
                return False, ""            # a needed job never finished
            if conclusion == "cancelled" and named <= needs:
                cancelled.append(str(other["id"]))
    except (Refusal, ValueError, KeyError, TypeError, AttributeError) as exc:
        return None, _unread(what, exc)
    if not cancelled:
        if stepless:
            # The cancel reached only the gate: nothing failed, but no
            # verdict was given either, so a rerun of its CI decides.
            return None, (f"gate job {stepless[0]} was cancelled before it ran a step "
                          "and no job it needs was cancelled (rerun its CI)")
        return False, ""                    # no needed job was cancelled
    verdict: tuple[bool | None, str] = (True, "")
    for job_id in cancelled:
        timed_out, why = _probe_timeout(job_id, probes)
        if timed_out:
            return False, ""
        if timed_out is None and verdict[0]:
            verdict = (None, why)
    return verdict


def _unfinished(check: dict) -> bool:
    return (check.get("status") not in (None, "COMPLETED")
            or _check_state(check) in ("", "PENDING", "EXPECTED"))


def _check_name(check: dict) -> str:
    return check.get("name") or check.get("context") or "an unnamed check"


def _labeled_at(number: int, label: str) -> str | None:
    """When the label was last applied (ISO 8601 sorts as text), if known."""
    jq = (f'.[] | select(.event == "labeled" and .label.name == "{label}")'
          " | .created_at")
    try:
        out = gh("api", "--paginate", f"repos/{{owner}}/{{repo}}/issues/{number}/events",
                 "--jq", jq)
    except Refusal:
        return None
    times = [line.strip() for line in out.splitlines() if line.strip()]
    return max(times) if times else None


def ready(label: str, base_sha: str | None = None, *, exclude: set[int] | None = None) -> list[Member]:
    """Open labelled pull requests on master, in label-applied order."""
    fields = "number,title,headRefOid,url,isDraft,reviewDecision,statusCheckRollup,labels"
    rows = json.loads(gh("pr", "list", "--state", "open", "--label", label,
                         "--base", BASE, "--limit", "100", "--json", fields) or "[]")
    if exclude:
        rows = [row for row in rows if row["number"] not in exclude]
    members = []
    for r in rows:
        checks, why = _checks_why(r.get("statusCheckRollup"))
        members.append(Member(number=r["number"], title=r["title"], sha=r["headRefOid"],
                              url=r["url"], review=r.get("reviewDecision") or "NONE",
                              checks=checks, draft=bool(r.get("isDraft")), checks_why=why,
                              report_only_red=_report_only_red(r.get("statusCheckRollup")),
                              labels=tuple(label.get("name", "") for label in r.get("labels") or []
                                           if isinstance(label, dict))))
    base_sha = base_sha or _out("rev-parse", f"{REMOTE}/{BASE}")
    for m, row in zip(members, rows):
        jobs = {c.get("name"): c for c in _latest_checks(row.get("statusCheckRollup") or [])}
        m.rust_jobs = "; ".join(f"{name}: {_check_state(jobs[name]).lower() or str(jobs[name].get('status', 'pending')).lower()}"
                              if name in jobs else f"{name}: absent"
                              for name in ("Rust / ubuntu-latest", "Rust / windows-latest"))
        if not m.draft and m.checks not in ("failing", "unverified"):
            m.snapshot_required, why = _snapshot_requirement(
                m, base_sha, row.get("statusCheckRollup"))
            m.snapshot, m.snapshot_why = _snapshot_state(
                m.sha, row.get("statusCheckRollup"), m.snapshot_required)
            m.snapshot_why = why or m.snapshot_why
        m.labeled_at = _labeled_at(m.number, label)
    # Known label times first, oldest first; the rest by number.
    return sorted(members, key=lambda m: (m.labeled_at is None, m.labeled_at or "",
                                          m.number))


def _fetch_head(number: int) -> str:
    git("fetch", "-q", REMOTE, f"pull/{number}/head")
    return _out("rev-parse", "FETCH_HEAD")


def _merge_tree(ours: str, theirs: str) -> tuple[bool, list[str]]:
    """Would `theirs` merge into `ours` cleanly? Touches no working tree."""
    proc = git("merge-tree", "--write-tree", "--name-only", "--no-messages",
               ours, theirs, check=False)
    if proc.returncode not in (0, 1):
        raise Refusal("`git merge-tree --write-tree` failed (needs git 2.38+): "
                      + proc.stderr.strip())
    lines = proc.stdout.splitlines()[1:]
    return proc.returncode == 0, [line for line in lines if line]


def _changed(sha: str, base: str) -> set[str]:
    # No rename detection: a rename lists both its old and its new path.
    return set(_out("diff", "--name-only", "--no-renames", f"{base}...{sha}").splitlines())


def _open_batches(*, complete: bool = False) -> list[tuple[int, str, str, str]]:
    """(number, branch, url, head sha) of every open pull request from an
    `integrate/` branch of this repository, however named. A fork's branch
    can carry any name, so fork pull requests are not batches."""
    rows = json.loads(gh("pr", "list", "--state", "open", "--limit", str(OPEN_PR_LIMIT), "--json",
                         "number,headRefName,url,headRefOid,isCrossRepository")
                      or "[]")
    if complete and len(rows) >= OPEN_PR_LIMIT:
        raise Refusal("the open pull request listing reached its limit; a batch could be missing. "
                      f"Use a batch for this pull request or retry below {OPEN_PR_LIMIT} open PRs")
    return [(r["number"], r["headRefName"], r.get("url", ""), r.get("headRefOid", ""))
            for r in rows
            if r.get("headRefName", "").startswith(PREFIX)
            and not r.get("isCrossRepository", False)]


def _used_numbers(date: str, *, stacked: bool = False) -> set[int]:
    """Batch numbers taken on `date`: by earlier batch pull requests (whose
    branches GitHub deletes on merge), remote branches and local branches."""
    rows = json.loads(gh("pr", "list", "--state", "all", "--limit", "300",
                         "--search", "integrate in:title",
                         "--json", "number,headRefName") or "[]")
    names = [r.get("headRefName", "") for r in rows]
    remote = _out("ls-remote", "--heads", REMOTE, f"{PREFIX}*")
    names += [line.split("refs/heads/", 1)[1]
              for line in remote.splitlines() if "refs/heads/" in line]
    names += _out("for-each-ref", "--format=%(refname:short)",
                  f"refs/heads/{PREFIX}").splitlines()
    if stacked:
        names += _out("for-each-ref", "--format=%(refname:short)",
                      f"refs/heads/{STACKED_PREFIX}").splitlines()
    used = set()
    for name in names:
        match = BATCH_RE.match(name) or STACKED_RE.match(name)
        if match and match.group(1) == date:
            used.add(int(match.group(2)))
    return used


def _preflight(*, require_master: bool = True) -> tuple[str, str]:
    """Refuse unless the checkout is clean and at origin/master.

    Returns (what to switch back to, origin/master's sha)."""
    if _out("status", "--porcelain", "--untracked-files=no"):
        raise Refusal("the checkout has uncommitted changes to tracked files; "
                      "commit or discard them, or run from a fresh worktree")
    git("fetch", "-q", REMOTE, BASE)
    base_sha = _out("rev-parse", f"{REMOTE}/{BASE}")
    if require_master and _out("rev-parse", "HEAD") != base_sha:
        raise Refusal(f"HEAD is not {REMOTE}/{BASE} ({base_sha[:12]}); run "
                      f"`git switch --detach {REMOTE}/{BASE}` (or use a fresh "
                      "worktree) and try again")
    branch = git("symbolic-ref", "-q", "--short", "HEAD", check=False).stdout.strip()
    return branch or base_sha, base_sha


def _collision(member: Member, conflicted: list[str], merged: list[Member],
               base_sha: str) -> str:
    clean, files = _merge_tree(base_sha, member.sha)
    if not clean:
        return (f"conflicts with {BASE} itself in {', '.join(files)}; merge "
                f"{BASE} forward, rerun its targeted tests, then re-apply the label")
    culprits = [f"#{m.number}" for m in merged
                if _changed(m.sha, base_sha) & set(conflicted)]
    who = ", ".join(culprits) or ("the batch so far ("
                                  + ", ".join(f"#{m.number}" for m in merged) + ")")
    return (f"conflicts with {who} in {', '.join(conflicted)}; once that "
            f"merges, merge {BASE} forward, rerun its targeted tests, then re-apply the label")


def _not_ready(m: Member) -> str | None:
    """Why a labelled pull request sits this batch out, keeping its label.

    Other CI can be pending, cancelled or absent: the batch's CI is its
    CI. The own-head snapshot checkpoint must finish when required, and a
    failing head is a known failure and waits."""
    if m.draft:
        return "is a draft"
    if m.checks == "failing":
        red = f" ({m.checks_why})" if m.checks_why else ""
        return (f"CI on its head is failing{red}; it joins a batch once a rerun of "
                "the failed job passes or a push replaces that head")
    if m.checks == "unverified":
        why = m.checks_why or "GitHub's record of its CI could not be read"
        return (f"{why}, so a timeout or a failure is not ruled out; it joins a "
                "batch built once that read succeeds")
    if m.snapshot in ("pending", "failing", "unverified"):
        return m.snapshot_why or "own-head snapshot replay has not finished successfully"
    return None


def _project_version(rev: str) -> str | None:
    """`project.version` in pyproject.toml at `rev`, read as text (no tomllib
    on Python 3.10): the first `version = "..."` line of the [project] table."""
    shown = git("show", f"{rev}:pyproject.toml", check=False)
    if shown.returncode != 0:
        return None
    in_project = False
    for line in shown.stdout.splitlines():
        if line.startswith("["):
            in_project = line.strip() == "[project]"
        elif in_project and (match := VERSION_LINE_RE.match(line)):
            return match.group(1)
    return None


@functools.lru_cache(maxsize=1)
def _release_version_reader():
    # Load this controller's reader (rust/ci/release_version.py beside it),
    # never Python from the candidate head.
    name = "_integrate_release_version"
    spec = importlib.util.spec_from_file_location(
        name, Path(__file__).resolve().parents[1] / "rust" / "ci" / "release_version.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    try:
        spec.loader.exec_module(module)
    except OSError as error:
        sys.modules.pop(name, None)
        raise Refusal(f"this controller checkout cannot load rust/ci/release_version.py "
                      f"({error.strerror or error}), which decides a release cut; "
                      "update the controller checkout (git pull) and retry") from None
    return module


def _native_version(rev: str) -> str | None:
    """The release version at `rev`: `[package] version` in the native client
    crate (rust/shim/Cargo.toml), or None where `rev` has none."""
    reader = _release_version_reader()
    shown = git("show", f"{rev}:{reader.AUTHORITY}", check=False)
    if shown.returncode != 0:
        return None
    try:
        return reader.from_manifest(shown.stdout)
    except reader.VersionError:
        return None


def _changes_release_version(base: str, head: str) -> bool:
    """Whether `head` changes the release version against `base`: the native
    one, or pyproject.toml's while the wheel is published. Each counts only
    where both revisions carry it, so a revision before the crate existed is
    no signal, and neither is the pull request that deletes pyproject.toml
    with the package (it changes no version)."""
    for read in (_native_version, _project_version):
        versions = read(base), read(head)
        if None not in versions and versions[0] != versions[1]:
            return True
    return False


def _fragments(rev: str) -> set[str]:
    """The changelog fragments at `rev`: changelog.d/*.md but its README, as
    ops/assemble_changelog.py folds them."""
    listed = git("ls-tree", "-z", "--name-only", rev, f"{CHANGELOG_FRAGMENTS}/", check=False)
    return {path for path in listed.stdout.split("\0")
            if path.endswith(".md") and path != f"{CHANGELOG_FRAGMENTS}/README.md"}


def _is_release_cut(base_sha: str, m: Member) -> bool:
    """A member whose own diff changes the release version (_changes_release_version)."""
    common = git("merge-base", base_sha, m.sha, check=False)
    return common.returncode == 0 and _changes_release_version(common.stdout.strip(), m.sha)


def _unfolded_reason(base_sha: str, fork: str, m: Member) -> str | None:
    """Why a release cut forked at ``fork`` may not merge onto ``base_sha``:
    the merge would leave changelog fragments unfolded."""
    at_base, at_fork, at_cut = _fragments(base_sha), _fragments(fork), _fragments(m.sha)
    # What the merge keeps: master's fragments the cut did not fold, and any
    # the cut adds.
    unfolded = sorted((at_base - (at_fork - at_cut)) | (at_cut - at_fork))
    if not unfolded:
        return None
    return (f"it is a release cut, but merging it onto {BASE} leaves "
            f"{len(unfolded)} changelog fragment(s) unfolded "
            f"({', '.join(unfolded[:3])}{', ...' if len(unfolded) > 3 else ''}), "
            "so the release would ship changes its notes do not describe; merge "
            f"{BASE} forward, run `python ops/assemble_changelog.py` again, "
            "rerun the cut's pinned tests, then re-apply the label")


def _release_cut_alone(plan: Plan, members: list[Member], refused: dict | None = None) -> list[Member]:
    """The members to merge: all of them, or only the first ready release cut
    (a member whose own diff changes the release version), with the others
    left out keeping their labels.

    The cut is alone because the release is tagged at the batch's merge:
    whatever shares the batch ships in the release, but only the fragments
    the cut folded are its notes. For the same reason a cut that would leave
    a fragment unfolded on the batch head (one that landed on master after
    the cut was folded, or one the cut adds) is left out, with what to do.
    A cut the freeze refuses (``refused``: its own change, or one its head
    carries) is not chosen: it is dropped with the rest of the merge, and the
    other members batch as usual."""
    refused = refused or {}
    for m in members:
        if _not_ready(m) or _fetch_head(m.number) != m.sha:
            continue
        # The same test _merge_members leaves a member out by (its own entry,
        # or _carried: a refused one its head carries that does not merely
        # wait on a labelled parent). A cut skipped here for any other reason
        # would still merge there, beside the other members.
        if m.sha in refused or _carried(refused, m):
            continue
        base = _out("merge-base", plan.base_sha, m.sha)
        if not _changes_release_version(base, m.sha):
            continue
        # Likewise a cut that fails the pull request checks. Only the cut is
        # judged here; the rest are judged as they merge, so a check that
        # cannot run on a member this cut defers does not stop it.
        if _hygiene_verdict(plan, m):
            continue
        reason = _unfolded_reason(plan.base_sha, base, m)
        if reason:
            plan.dropped.append(Dropped(m, reason))
            print(f"  dropped #{m.number}: {reason}")
            # Another cut among the rest is still batched alone.
            return _release_cut_alone(plan, [other for other in members if other is not m], refused)
        for other in members:
            if other is not m:
                plan.dropped.append(Dropped(
                    other, f"#{m.number} is a release cut, which is batched alone: the "
                           "release is tagged at the batch's merge, so anything beside "
                           "the cut would ship without being in the release notes; this "
                           "joins the next batch", comment=False))
        print(f"  #{m.number} is a release cut; it is batched alone")
        return [m]
    return members


def _budget_text(rev: str, path: str) -> str | None:
    shown = git("show", f"{rev}:{path}", check=False)
    return shown.stdout if shown.returncode == 0 else None


@functools.lru_cache(maxsize=1)
def _harness_reader():
    # Load this controller's parser, never Python from the candidate head.
    name = "_integrate_harness_selection"
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name("harness_selection.py"))
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


@functools.lru_cache(maxsize=128)
def _harness_recipe(head: str):
    """The immutable head's workflow, literal list and classified parity units."""
    if not re.fullmatch(r"[0-9a-f]{40}", head):
        raise Refusal("harness selection needs a full batch-head commit id; rebuild the batch")
    reader = _harness_reader()

    def read(path):
        source = _budget_text(head, path)
        if source is None:
            raise reader.SelectionError(f"cannot read {path} at {head[:12]}")
        return source

    try:
        paths = _out("ls-tree", "-r", "--name-only", head).splitlines()
        return reader.recipe(read, paths)
    except (reader.SelectionError, OSError) as error:
        raise Refusal(f"batch-head harness coverage refused at {head[:12]}: {error}; "
                      "fix the workflow selection or its classification before gating") from None


def _budget_json(rev: str, path: str):
    text = _budget_text(rev, path)
    return None if text is None else json.loads(text)


def _data_module(source: str, name: str):
    # The caller supplies master's immutable source, never member code.
    with tempfile.TemporaryDirectory() as temporary:
        path = Path(temporary) / f"{name}.py"
        path.write_text(source, encoding="utf-8")
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    return module


@functools.lru_cache(maxsize=None)
def _budget_tools(base_sha: str):
    """The base commit's budget reader/resolver, frozen by immutable commit ID.

    A stacked build uses the open parent's head. Its rebuild uses merged master.
    """
    source = _budget_text(base_sha, CI_BUDGET_CODE)
    if source is None:
        return None
    try:
        module = _data_module(source, "_batch_ci_budget")
        supported = all(hasattr(module, name) for name in (
            "definition_fingerprints", "parse_fingerprint_baseline", "parse_acceptance_document",
            "parse_acceptance", "approval_reason", "scope_matrix", "fingerprints", "UNRESOLVED",
            "budget_data", "merge_budget_data"))
        if not supported:
            if _budget_text(base_sha, CI_FINGERPRINTS) is not None:
                raise ValueError("master's fingerprint baseline has no compatible reader")
            return None  # The initial format migration is bootstrapped on its own head.
        scope = _budget_text(base_sha, CI_SCOPE_CODE)
        resolver = _data_module(scope, "_batch_parity_scope") if scope is not None else None
    except (Exception, SystemExit) as error:
        raise Refusal(f"{BASE}'s CI budget reader cannot load ({type(error).__name__}); fix it on {BASE} before building") from None
    return module, resolver, scope


def _budget_records(rev: str, module) -> list[dict]:
    # One `git cat-file --batch` for the whole directory: one `git show` per
    # file took about 12 s for master's 278 accepts on Windows (8 December 2026).
    listing = git("ls-tree", "-r", "-z", "--name-only", rev, "--", CI_ACCEPT, check=False)
    if listing.returncode != 0:
        raise ValueError("CI acceptance files could not be listed")
    paths = [path for path in listing.stdout.split("\0") if path.endswith(".json")]
    if any("\n" in path for path in paths):
        raise ValueError("a CI acceptance file name holds a line break")
    if not paths:
        return []
    try:
        shown = subprocess.run(["git", "cat-file", "--batch"], capture_output=True,
                               input="".join(f"{rev}:{path}\n" for path in paths).encode("utf-8"))
    except FileNotFoundError:
        raise Refusal("git is not on PATH") from None
    if shown.returncode != 0:
        raise ValueError("CI acceptance files could not be read")
    out, cursor, records = shown.stdout, 0, []
    for path in paths:
        end = out.find(b"\n", cursor)
        header = out[cursor:end].split() if end >= 0 else []
        if len(header) != 3 or header[1] != b"blob" or not header[2].isdigit():
            raise ValueError(f"CI acceptance file {path} could not be read at {rev[:12]}")
        start = end + 1
        body = out[start:start + int(header[2])]
        cursor = start + int(header[2]) + 1
        records.extend(module.parse_acceptance_document(json.loads(body.decode("utf-8", errors="replace"))))
    return records


def _budget_check_names(names) -> None:
    for name in names:
        if (not isinstance(name, str) or "/" in name or "\\" in name
                or not name.endswith((".yml", ".yaml"))):
            raise ValueError("CI budget workflow names must be YAML basenames")


def _budget_definitions(rev: str, names, module) -> tuple[dict, dict, str | None]:
    import yaml
    definitions, raw = {}, {}
    scope = _budget_text(rev, CI_SCOPE_CODE)
    _budget_check_names(names)
    for name in names:
        source = _budget_text(rev, f".github/workflows/{name}")
        try:
            workflow = {"jobs": {}} if source is None else yaml.safe_load(source)
        except yaml.YAMLError:
            raise ValueError(f"{name} is not valid YAML at {rev[:12]}") from None
        if (not isinstance(workflow, dict) or not isinstance(workflow.get("jobs"), dict)
                or not all(isinstance(job, dict) for job in workflow["jobs"].values())):
            raise ValueError(f"{name} at {rev[:12]} has invalid workflow data")
        raw[name] = workflow
        try:
            definitions[name] = module.definition_fingerprints(name, workflow, scope)
        except (AttributeError, TypeError, KeyError):
            raise ValueError(f"{name} at {rev[:12]} has a malformed job definition") from None
    return definitions, raw, scope


def _budget_names(rev: str) -> set:
    """The workflows ``rev``'s authored budget names."""
    data = _budget_json(rev, CI_BUDGET)
    if data is not None and not isinstance(data, dict):
        raise ValueError(f"{CI_BUDGET} at {rev[:12]} is not a JSON object")
    return set(data or {})


def _budget_base_baselines(base_sha: str, module) -> dict | None:
    """The batch base's generated baseline, or None when the base predates
    generated baselines (no file). A file that exists is parsed, so a
    malformed one (JSON null included) refuses the build: it is the base's."""
    try:
        text = _budget_text(base_sha, CI_FINGERPRINTS)
        if text is None:
            return None
        baselines = module.parse_fingerprint_baseline(json.loads(text))
        _budget_check_names(baselines)
        return baselines
    except (ValueError, TypeError, KeyError) as error:
        raise Refusal(f"the batch base {base_sha[:12]}'s CI budget baseline cannot be read ({error}); "
                      "fix it there before building") from None


def _budget_base_scope(base_sha: str, module) -> set:
    """Every workflow the batch base budgets or baselines: a lane the base
    newly budgeted is judged too, though the member's own tree never did."""
    try:
        names = _budget_names(base_sha)
        _budget_check_names(names)
    except ValueError as error:
        raise Refusal(f"the batch base {base_sha[:12]}'s CI budget cannot be read ({error}); "
                      "fix it there before building") from None
    return names | set(_budget_base_baselines(base_sha, module) or {})


def _budget_base_state(base_sha: str, names, module) -> tuple[dict | None, dict]:
    """The batch base's generated baseline (None before baselines were
    generated) and lane definitions. They are the base's, so one that cannot
    be read refuses the build rather than dropping a member."""
    baselines = _budget_base_baselines(base_sha, module)
    try:
        definitions, _, _ = _budget_definitions(base_sha, names, module)
    except (ValueError, TypeError, KeyError) as error:
        raise Refusal(f"the batch base {base_sha[:12]}'s CI workflows cannot be read ({error}); "
                      "fix them there before building") from None
    return baselines, definitions


def _budget_target(base_sha: str) -> tuple[str, str]:
    """How a refusal names the batch base, and what the author waits for
    first when the base is an open batch a stacked build sits on."""
    if _is_ancestor(base_sha, f"{REMOTE}/{BASE}"):
        return f"{BASE} ({base_sha[:12]})", ""
    return f"the open batch at {base_sha[:12]}", f"once the open batch at {base_sha[:12]} lands, "


def _budget_fix(lanes, checked: bool = False) -> str:
    """The author's next step. ``checked`` when the PR's own change to a
    lane may be gone once it merges master (it only removed an accept, say),
    so `check` decides whether there is anything left to accept."""
    commands = " and ".join(
        f"`python rust/ci/ci_budget.py accept --workflow {lane.split('/', 1)[0]} "
        f"--job {lane.split('/', 1)[1]} --reason \"...\"`" for lane in lanes)
    if checked:
        return (f"merge {BASE} into the PR; if `python rust/ci/ci_budget.py check` then names "
                f"{'the lane' if len(lanes) == 1 else 'these lanes'}, rerun {commands}; push, then re-apply the label")
    return f"merge {BASE} into the PR, rerun {commands}, push, then re-apply the label"


def _budget_stale_lane(records: list[dict], name: str, job: str, recorded, landed, value,
                       generated: bool = True) -> str:
    befores = sorted({str(row.get("before") or "none") for row in records
                      if not row.get("legacy") and row.get("workflow") == name
                      and row.get("job") == job and row.get("fingerprint") == value})
    said = f"its accept names before {', '.join(befores)}" if befores else "it has no accept"
    moved = (f"the base's baseline is now {landed or 'none'}" if generated and landed != recorded
             else "the base has since changed the job's definition")
    return f"{name}/{job}: the PR changed it from baseline {recorded or 'none'}, {moved}; {said}"


def _budget_base_holds(value, at_base, base_baselines, landed) -> bool:
    """Whether the batch base already holds a member's definition of a lane
    (both made the same edit, or both removed the job): merged, it is no
    change, so nothing of the member's lands there."""
    return value == at_base and (base_baselines is None or landed == at_base)


def _budget_changed_lanes(base_sha: str, sha: str) -> dict[str, str | None]:
    """The `workflow/job` lanes whose definition ``sha`` changed since its
    merge base with the batch base and the base does not already hold, each
    with ``sha``'s definition (None for a removed job). It only names which
    members touched a lane; what lands is judged on the merged head."""
    tools = _budget_tools(base_sha)
    if tools is None:
        return {}
    module = tools[0]
    common = _out("merge-base", base_sha, sha)
    names = _budget_names(sha) | _budget_names(common) | _budget_base_scope(base_sha, module)
    current, _, _ = _budget_definitions(sha, names, module)
    previous, _, _ = _budget_definitions(common, names, module)
    base_baselines, at_base = _budget_base_state(base_sha, names, module)
    return {f"{name}/{job}": current[name].get(job) for name in names
            for job in current[name].keys() | previous[name].keys()
            if current[name].get(job) != previous[name].get(job)
            and not _budget_base_holds(current[name].get(job), at_base[name].get(job), base_baselines,
                                       (base_baselines or {}).get(name, {}).get(job))}


def _budget_unaccepted(rev: str, recorded: dict, module) -> tuple[dict[str, tuple], list[dict]]:
    """Every lane at ``rev`` whose definition differs from the batch base's
    baseline ``recorded`` with no accept at ``rev`` binding the two, as
    `workflow/job` -> (baseline, definition); and the accepts read. This is
    what `ci_budget.py check` refuses before the baseline is regenerated."""
    names = _budget_names(rev) | set(recorded)
    definitions, _, _ = _budget_definitions(rev, names, module)
    records = _budget_records(rev, module)
    lanes = {}
    for name in sorted(names):
        defs, base = definitions[name], recorded.get(name, {})
        for job in sorted(defs.keys() | base.keys()):
            if (defs.get(job) != base.get(job)
                    and not module.approval_reason(records, name, job, base.get(job), defs.get(job))):
                lanes[f"{name}/{job}"] = (base.get(job), defs.get(job))
    return lanes, records


# A merge that changes none of these leaves every lane's definition and accepts as they were.
_BUDGET_INPUTS = (".github/workflows", CI_BUDGET, CI_ACCEPT, CI_SCOPE_CODE)
_TREE_ENTRY = re.compile(r"[0-7]{6} (?:blob|tree) [0-9a-f]{40,64}\t\S.*")


def _budget_uncovered(plan: Plan, rev: str) -> tuple[dict[str, tuple], list[dict]]:
    """`_budget_unaccepted` for ``rev`` against the plan's base, remembered on
    the plan by the object ids of ``rev``'s budget inputs, which (with the
    base, which fixes the baseline and the reader) decide it: the batch so
    far before a merge is the head after the previous one, and the backstop
    reads the last merged head again. Only called once the base is known to
    have a readable baseline."""
    module = _budget_tools(plan.base_sha)[0]
    recorded = _budget_base_baselines(plan.base_sha, module)
    key = _out("ls-tree", rev, "--", *_BUDGET_INPUTS)
    lines = key.splitlines()
    remember = bool(lines) and all(_TREE_ENTRY.fullmatch(line) for line in lines)
    memo = vars(plan).setdefault("_budget_uncovered", {})
    if remember and (plan.base_sha, key) in memo:
        return memo[(plan.base_sha, key)]
    result = _budget_unaccepted(rev, recorded, module)
    if remember:
        memo[(plan.base_sha, key)] = result
    return result


def _budget_base_unreadable(plan: Plan) -> None:
    """Refuse the build as the base's when the base's own accepts or
    workflows cannot be read. Called only once the tree being judged is
    itself unreadable or still uncovered: a member that repairs the base's
    accept is judged on its own tree, which is fine."""
    try:
        _budget_uncovered(plan, plan.base_sha)
    except (ValueError, TypeError, KeyError) as error:
        raise Refusal(f"the batch base {plan.base_sha[:12]}'s CI budget accepts or workflows cannot be "
                      f"read ({error}); fix them there before building") from None


def _undo_merge_if_budget_unaccepted(plan: Plan, member: Member, before: str) -> bool:
    """Drop the merge just made for ``member`` when, merged onto the batch
    so far, it leaves a lane no accept binds to the base's baseline (#2210):
    two members editing one job merge into a definition neither accepted, a
    member removes an accept an earlier one needs, or an edit to the scope
    helper moves a member's new matrix job. Judged on the merged trees, so
    a stacked child or a change the base already holds is no collision.
    True when it was undone."""
    tools = _budget_tools(plan.base_sha)
    if tools is None:
        return False
    module = tools[0]
    if _budget_base_baselines(plan.base_sha, module) is None:
        return False   # before generated baselines there is no baseline to bind; legacy reasons were judged per member
    if not _out("diff", "--name-only", before, "HEAD", "--", *_BUDGET_INPUTS):
        return False
    try:
        now, records = _budget_uncovered(plan, "HEAD")
    except (ValueError, TypeError, KeyError) as error:
        now, records, failure = None, [], error
    try:
        earlier, earlier_records = _budget_uncovered(plan, before)
    except (ValueError, TypeError, KeyError):
        if now == {}:
            return False   # the merged tree reads clean: whatever was wrong before, this member is fine
        _budget_base_unreadable(plan)   # the base's own fault refuses the build
        return False   # an unreadable batch so far is not this member's doing; the head backstop judges it
    if now is None:
        reason = f"CI budget metadata refused: merged onto the batch so far, {failure}"
    else:
        lanes = {lane: value for lane, value in now.items() if earlier.get(lane) != value}
        reason = _budget_combination(plan, member, lanes, records, earlier_records, module) if lanes else None
    if reason is None:
        return False
    git("reset", "-q", "--hard", before)
    plan.dropped.append(Dropped(member, reason))
    print(f"  dropped #{member.number}: {reason}")
    return True


def _budget_combination(plan: Plan, member: Member, lanes: dict[str, tuple], records: list[dict],
                        earlier_records: list[dict], module) -> str:
    target, _ = _budget_target(plan.base_sha)
    details, removed = [], []
    for lane, (baseline, merged) in sorted(lanes.items()):
        name, job = lane.split("/", 1)
        if module.approval_reason(earlier_records, name, job, baseline, merged):
            # Covered before this merge by an accept the merge deleted.
            removed.append(lane)
            details.append(f"{lane}: the merge removes the accept binding {target}'s baseline "
                           f"{baseline or 'none'} to "
                           + (f"its definition {merged}" if merged else "removing the job"))
            continue
        # Only the accepts that could bear on it: from this baseline, or to this definition.
        accepts = sorted({f"{row.get('before') or 'none'} -> {row.get('fingerprint') or 'none'}"
                          for row in records if not row.get("legacy")
                          and row.get("workflow") == name and row.get("job") == job
                          and (row.get("before") == baseline or row.get("fingerprint") == merged)})
        details.append(f"{lane}: {target}'s baseline is {baseline or 'none'}, the merged definition "
                       f"{merged or 'removes the job'}; "
                       + (f"its accepts bind {', '.join(accepts)}" if accepts
                          else "no accept fragment starts from that baseline or ends at that definition "
                               "(legacy imports approve nothing)"))
    changed = sorted(set(lanes) - set(removed))
    try:
        owners = sorted({m.number for m in plan.merged if m.sha != member.sha
                         and not _is_ancestor(m.sha, member.sha)
                         and set(changed) & _budget_changed_lanes(plan.base_sha, m.sha).keys()}) if changed else []
    except (ValueError, TypeError, KeyError):
        owners = []   # naming them is a courtesy; the uncovered lane is the reason
    steps = []
    if removed:
        steps.append(f"restore the accept{'s' if len(removed) > 1 else ''} the PR removed for {', '.join(removed)}, "
                     "push, then re-apply the label")
    if changed:
        steps.append("once this batch lands, " + _budget_fix(changed, checked=True))
    return ("CI budget metadata refused: merged onto the batch so far, it leaves "
            f"{'a CI lane' if len(lanes) == 1 else 'CI lanes'} no accept covers ({'; '.join(details)})"
            + (f"; {', '.join(f'#{n}' for n in owners)} merged earlier in this batch "
               f"change{'s' if len(owners) == 1 else ''} {', '.join(changed)} too, so each accept "
               "covers only its own definition" if owners else "")
            + "; " + "; and ".join(steps))


def _budget_head_refusal(plan: Plan, module) -> str | None:
    """What `ci_budget.py check` would refuse on the merged head before its
    baseline is regenerated: every lane whose definition differs from the
    base's baseline with no accept binding the two. The member checks and
    the per-merge check should leave nothing here; this backstop keeps a
    path they miss from landing an unaccepted lane under a regenerated
    baseline."""
    if _budget_base_baselines(plan.base_sha, module) is None:
        return None   # baselines are not generated yet; legacy reasons were verified per member
    try:
        lanes, _ = _budget_uncovered(plan, "HEAD")
    except (ValueError, TypeError, KeyError):
        _budget_base_unreadable(plan)   # an unreadable base is the base's; otherwise the head's own error stands
        raise
    if not lanes:
        return None
    _budget_base_unreadable(plan)
    own, _ = _budget_uncovered(plan, plan.base_sha)
    target, wait = _budget_target(plan.base_sha)
    # The base's own unaccepted definition, carried unchanged: no member's doing.
    inherited = sorted(lane for lane in lanes if own.get(lane) == lanes[lane])
    rest = sorted(set(lanes) - set(inherited))
    parts = []
    if rest:
        owners = sorted({m.number for m in plan.merged
                         if set(rest) & _budget_changed_lanes(plan.base_sha, m.sha).keys()})
        parts.append(f"the merged batch head changes {', '.join(rest)} with no accept binding {target}'s "
                     "baseline to the merged definition"
                     + (f" (changed by {', '.join(f'#{n}' for n in owners)}); leave those members"
                        if owners else "; no member changes it on its own, so leave the members that change CI")
                     + f" out of the next build, then {wait}each must " + _budget_fix(rest))
    if inherited:
        parts.append(f"{target}'s own workflows differ from its baseline at {', '.join(inherited)} with no "
                     "accept binding the two, which no member caused; fix that there before building")
    return ". ".join(parts) + ". Nothing was committed"


def _budget_member_evidence(base_sha: str, member: Member) -> list[dict]:
    """Verify every changed lane's reason before a generated baseline can cover it."""
    tools = _budget_tools(base_sha)
    if tools is None:
        return []
    module, resolver, base_scope = tools
    common = _out("merge-base", base_sha, member.sha)
    # An author cannot make a changed lane look measured by regenerating this file.
    if (_budget_text(base_sha, CI_FINGERPRINTS) is not None
            and _budget_text(common, CI_FINGERPRINTS) != _budget_text(member.sha, CI_FINGERPRINTS)):
        raise ValueError("PR changed generated fingerprints; restore the baseline and run ci_budget.py accept")
    names = _budget_names(member.sha) | _budget_names(common) | _budget_base_scope(base_sha, module)
    data = _budget_json(member.sha, CI_BUDGET)
    before = _budget_json(common, CI_BUDGET)
    current, raw, scope = _budget_definitions(member.sha, names, module)
    previous, _, _ = _budget_definitions(common, names, module)
    records = _budget_records(member.sha, module)
    baseline_document = _budget_json(common, CI_FINGERPRINTS)
    baselines = module.parse_fingerprint_baseline(baseline_document) if baseline_document is not None else {}
    # The member's lanes are what it changed since its merge base, but they
    # land on the batch base: an accept holds only while the base has not
    # moved the lane since then (#2210).
    base_baselines, at_base = _budget_base_state(base_sha, names, module)
    imported = []
    missing: list[str] = []   # every job without a reviewed reason, named at once
    stale: list[str] = []     # every job the base moved since the merge base
    forked: list[str] = []    # every job judged against a pre-baseline merge base
    for name in sorted(names):
        entry = (data or {}).get(name, {})
        old_entry = (before or {}).get(name, {})
        if not isinstance(entry, dict) or not isinstance(old_entry, dict):
            raise ValueError(f"{CI_BUDGET} entry {name} is not a JSON object")
        legacy = "fingerprints" in old_entry
        if not legacy and ("fingerprints" in entry or "accepted" in entry):
            raise ValueError("PR reintroduced legacy CI budget fields; record an acceptance fragment")
        recorded = old_entry.get("fingerprints", {}) if legacy else baselines.get(name, {})
        landed = (base_baselines or {}).get(name, {})
        # A lane the base already holds exactly as the member has it (both
        # removed it, say) is no change once merged.
        changed = {job for job in current[name].keys() | previous[name].keys()
                   if current[name].get(job) != previous[name].get(job)
                   and not _budget_base_holds(current[name].get(job), at_base[name].get(job),
                                              base_baselines, landed.get(job))}
        if base_baselines is not None and changed and (legacy or baseline_document is None):
            # A legacy reason was reviewed before generated baselines existed,
            # so nothing ties it to the baseline the batch base records.
            forked.extend(f"{name}/{job}" for job in sorted(changed))
            continue
        moved = {job for job in changed if at_base[name].get(job) != previous[name].get(job)
                 or base_baselines is not None and landed.get(job) != recorded.get(job)}
        stale.extend(_budget_stale_lane(records, name, job, recorded.get(job), landed.get(job),
                                        current[name].get(job), base_baselines is not None)
                     for job in sorted(moved))
        changed -= moved
        legacy_actual = module.fingerprints(raw[name])
        if legacy and name == "rust.yml" and any(module.scope_matrix(raw[name]["jobs"].get(job, {})) for job in changed):
            if resolver is None or scope is None or scope.replace("\r\n", "\n") != (base_scope or "").replace("\r\n", "\n"):
                raise ValueError("legacy parity resolver differs; merge master and record an acceptance fragment")
            legacy_actual = module.fingerprints(resolver.resolve(copy.deepcopy(raw[name])))
        for job in sorted(changed):
            value = current[name].get(job)
            reason = module.approval_reason(records, name, job, recorded.get(job), value)
            if reason is None and legacy:
                expected = legacy_actual.get(job)
                if value is not None and (expected == module.UNRESOLVED or entry.get("fingerprints", {}).get(job) != expected):
                    raise ValueError(f"{name}/{job} has unverified legacy cost data; run ci_budget.py accept")
                reason = next((row.get("reason") for row in entry.get("accepted", [])
                               if row.get("job") == job and row.get("fingerprint") == expected
                               and isinstance(row.get("reason"), str) and row["reason"].strip()), None)
                runs = entry.get("measured_on", [])
                if reason is None and runs != old_entry.get("measured_on", []) and len(runs) >= 2:
                    reason = "Re-measured from hosted runs " + ", ".join(map(str, runs))
                if reason:
                    imported.append({"workflow": name, "job": job,
                                     "fingerprint": expected or previous[name].get(job), "reason": reason})
            if reason is None:
                missing.append(f"{name}/{job}")
        if legacy:
            existing = {json.dumps(row, sort_keys=True) for row in old_entry.get("accepted", [])}
            imported.extend({"workflow": name, **row} for row in entry.get("accepted", [])
                            if json.dumps(row, sort_keys=True) not in existing)
    problems = []
    if forked or stale:
        target, wait = _budget_target(base_sha)
    if forked:
        problems.append(f"{', '.join(forked)} changed on a branch forked before CI budget baselines were "
                        f"generated, so no reviewed reason binds them to the baseline {target} records; "
                        + wait + _budget_fix(forked))
    if stale:
        problems.append(f"{target} moved {'these lanes' if len(stale) > 1 else 'this lane'} since the PR's "
                        "merge base, so no accept recorded against the merge base covers the merged "
                        f"definition ({'; '.join(stale)}); "
                        + wait + _budget_fix([line.split(':', 1)[0] for line in stale]))
    if missing:
        problems.append(f"{', '.join(missing)} changed without a reviewed cost reason; "
                        "run ci_budget.py accept" + (" for each" if len(missing) > 1 else ""))
    if problems:
        raise ValueError(". ".join(problems))
    # Historical records remain audit evidence, never fresh cost approvals.
    unique = {json.dumps(row, sort_keys=True): row for row in imported}
    for row in unique.values():
        module.parse_acceptance(row, legacy=True)
    return list(unique.values())


def _merge_budget_conflict(base_sha: str, conflicted: list[str]) -> bool:
    tools = _budget_tools(base_sha)
    if tools is None or conflicted != [CI_BUDGET]:
        return False
    module = tools[0]
    try:
        stages = [json.loads(_out("show", f":{stage}:{CI_BUDGET}")) for stage in (1, 2, 3)]
        merged = module.merge_budget_data(*stages)
    except (ValueError, TypeError):
        return False  # Incompatible authored prices/limits still drop the member.
    root = Path(_out("rev-parse", "--show-toplevel")).resolve()
    target = _metadata_target(root, CI_BUDGET)
    target.write_text(json.dumps(merged, indent=2, allow_nan=False) + "\n", encoding="utf-8", newline="\n")
    git("add", "--", CI_BUDGET)
    git("commit", "--no-edit")
    return True


def _metadata_target(root: Path, relative: str) -> Path:
    target = root / relative
    try:
        resolved = target.resolve()
    except (OSError, RuntimeError):
        raise Refusal("generated CI metadata path cannot be resolved; restore regular repository files before building") from None
    if not resolved.is_relative_to(root) or resolved != target or target.is_symlink():
        raise Refusal("generated CI metadata path is redirected; restore regular repository files before building")
    return target


def _merge_census_conflict(base_sha: str, conflicted: list[str]) -> bool:
    # Budget normalization completes its merge itself, so mixed conflicts
    # still drop. Never accept a placeholder when master has no generator.
    if conflicted != [CENSUS_JSON] or _census_inputs(base_sha) is None:
        return False
    stages = _out("ls-files", "--stage", "--", CENSUS_JSON).splitlines()
    if (len(stages) != 3
            or any(line.split()[0] not in ("100644", "100755") for line in stages)):
        return False
    root = Path(_out("rev-parse", "--show-toplevel")).resolve()
    target = _metadata_target(root, CENSUS_JSON)
    if not target.is_file():
        return False
    # Deterministic placeholder only: _merge_batch must regenerate the head
    # before it can save a plan, and rebuilds without the culprits on failure.
    git("checkout", "--ours", "--", CENSUS_JSON)
    git("add", "--", CENSUS_JSON)
    git("commit", "--no-edit")
    return True


def _regenerate_budget(plan: Plan, root: Path) -> set[str]:
    tools = _budget_tools(plan.base_sha)
    if tools is None:
        return set()
    module = tools[0]
    data = _budget_json("HEAD", CI_BUDGET)
    if data is None:
        raise Refusal("the merged head removed its CI budget; restore it before building")
    try:
        definitions, _, _ = _budget_definitions("HEAD", data, module)
        document = {"schema": 1, "workflows": definitions}
        module.parse_fingerprint_baseline(document)
        if refusal := _budget_head_refusal(plan, module):
            raise Refusal(refusal)
        payloads = {CI_FINGERPRINTS: document}
        authored = module.budget_data(data)
        if authored != data:
            payloads[CI_BUDGET] = authored
        for member in plan.merged:
            imported = _budget_member_evidence(plan.base_sha, member)
            if imported:
                path = f"{CI_ACCEPT}/imported-{member.sha}.json"
                payloads[path] = {"schema": 1, "legacy": True, "source_head": member.sha, "accepted": imported}
        serialized = {path: json.dumps(value, indent=2, sort_keys=True, allow_nan=False) + "\n"
                      for path, value in payloads.items()}
        targets = {path: _metadata_target(root, path) for path in serialized}
    except (ValueError, TypeError, KeyError) as error:
        raise Refusal(f"CI budget metadata cannot be derived ({error}); fix the member before building") from None
    created = []
    try:
        for path, text in serialized.items():
            target = targets[path]
            if not target.exists():
                created.append(target)
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text, encoding="utf-8", newline="\n")
            git("add", "--", path)
    except (OSError, Refusal):
        git("reset", "-q", "--hard", "HEAD")
        for target in created:
            if target.is_file() and target.resolve().is_relative_to(root):
                target.unlink()
        raise Refusal("generated CI metadata could not be written; check the checkout's disk and permissions") from None
    return set(serialized)


FREEZE_GUARD = "rust/ci/python_freeze.py"


def _guard_text(rev: str) -> str | None:
    shown = git("show", f"{rev}:{FREEZE_GUARD}", check=False)
    return shown.stdout if shown.returncode == 0 else None


FROZEN_PACKAGE = "pseudolife_memory"


class _RetiredFreeze:
    """The Python freeze once the package is deleted: a base with neither
    the guard nor the package has nothing left to freeze, so every change
    is admitted. Same interface as the guard module the callers load."""

    EXCEPTION_LABEL = "freeze-exception"

    @staticmethod
    def changed_paths(root: Path, base: str, head: str) -> list[str] | None:
        try:
            result = subprocess.run(["git", "diff", "--no-renames", "--name-only", "-z", base, head],
                                    cwd=root, capture_output=True, timeout=60)
        except (OSError, subprocess.SubprocessError):
            return None
        if result.returncode != 0:
            return None
        return [path for path in result.stdout.decode("utf-8", "surrogateescape").split("\0") if path]

    @staticmethod
    def frozen_paths(paths: list[str]) -> list[str]:
        return []

    @staticmethod
    def refusal(paths: list[str]) -> str:
        return ""


def _package_at(rev: str) -> bool:
    """Whether `rev`'s tree still holds the frozen package's directory."""
    return bool(_out("ls-tree", "--name-only", rev, "--", FROZEN_PACKAGE))


def _freeze_module(base_sha: str, members: list[Member] = (), head: str = ""):
    """The base commit's copy of the Python freeze guard, loaded in this process.

    A stacked build uses the open parent's head, which includes unmerged code.
    Its rebuild judges admission again with merged master. An earlier member
    merged into the batch being built cannot decide a later one's admission.

    A base without it refuses, with one exception told apart by history,
    not presence: when no commit in the base's history ever touched the
    guard, this is the batch that introduces it (the guard and this check
    land together, so `open` and `merge` run this code against a master
    that has never had it). Its members are then judged with the one copy
    the members carry, which the batch head (``head``, when given) must
    still hold. Anything else, a master that had the guard and lost it
    above all, refuses: admitting Python changes silently is the one
    outcome this must not have.

    The pull request that deletes the package removes the guard with it:
    a base that has neither (``_package_at``) gets ``_RetiredFreeze``,
    which freezes nothing. A base that lost the guard but still holds the
    package refuses as before."""
    text = _guard_text(base_sha)
    if text is None and not _package_at(base_sha):
        return _RetiredFreeze
    if text is None:
        # --full-history: default history simplification follows only the
        # parent a merge is TREESAME to, so a guard dropped while resolving a
        # merge would read as never added. A shallow clone may hide both.
        if _out("rev-parse", "--is-shallow-repository") == "true":
            raise Refusal(f"this checkout is a shallow clone, so it cannot tell whether {BASE} "
                          f"ever had {FREEZE_GUARD}; run `git fetch --unshallow {REMOTE}` "
                          "and try again")
        if _out("rev-list", "-1", "--full-history", base_sha, "--", FREEZE_GUARD):
            raise Refusal(f"{BASE} has no {FREEZE_GUARD} although it had one, so the Python "
                          "freeze cannot be applied to this batch; restore it on master. The "
                          "pull request that deletes pseudolife_memory/ removes this check "
                          "in the same change")
        copies: dict[str, list[Member]] = {}
        for m in members:
            carried = _guard_text(m.sha)
            if carried is not None:
                copies.setdefault(carried, []).append(m)
        if not copies:
            raise Refusal(f"{BASE} has never had {FREEZE_GUARD} and no member adds it, so "
                          "the Python freeze cannot be applied; build with master's own "
                          "ops/integrate.py, or include the pull request that adds the guard")
        if len(copies) > 1:
            numbers = ", ".join(f"#{m.number}" for carriers in copies.values() for m in carriers)
            raise Refusal(f"the members introducing {FREEZE_GUARD} ({numbers}) carry different "
                          "copies of it; batch one copy at a time")
        (text, carriers), = copies.items()
        if head and _guard_text(head) != text:
            raise Refusal(f"this batch introduces {FREEZE_GUARD} with #{carriers[0].number}'s "
                          "copy, but its head holds another; rebuild it")
        print(f"  {BASE} has never had {FREEZE_GUARD}: this batch introduces it, so its "
              f"members are judged with the copy #{carriers[0].number} adds")
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "python_freeze.py"
        path.write_text(text, encoding="utf-8")
        spec = importlib.util.spec_from_file_location("_batch_python_freeze", path)
        module = importlib.util.module_from_spec(spec)
        try:
            spec.loader.exec_module(module)
        except (Exception, SystemExit) as exc:
            raise Refusal(f"{BASE}'s own {FREEZE_GUARD} fails to load ({exc!r}); fix it on "
                          f"{BASE} before building") from None
    return module


def _frozen_refusal(freeze, commit: str, labels) -> str | None:
    """Why a merge commit on the batch branch may not stay: what it changes
    against its first parent touches the frozen Python package and the
    member does not carry the exception label. Judged on the merge itself,
    not on a merge-base diff: with two merge bases, `git merge-base` reports
    one, and a member can set a frozen file back with an empty diff from it.
    The `Python freeze` check is early feedback on the pull request; this is
    the gate, since the batch is exempt from that check and a member's own
    run can be absent, queued or cancelled."""
    paths = freeze.changed_paths(Path.cwd(), f"{commit}^1", commit)   # the checkout `build` runs in
    if paths is None:
        return "its change could not be read for the Python freeze check; rebuild once git can read it"
    refused = freeze.frozen_paths(paths)
    if refused and freeze.EXCEPTION_LABEL not in labels:
        return freeze.refusal(refused)
    return None


def _undo_merge_if_frozen(plan: Plan, m: Member, freeze) -> bool:
    """Drop the merge just made for ``m`` when it changes frozen paths
    without the label; True when it was undone."""
    frozen = _frozen_refusal(freeze, "HEAD", m.labels)
    if not frozen:
        return False
    git("reset", "-q", "--hard", "HEAD^1")
    plan.dropped.append(Dropped(m, frozen))
    print(f"  dropped #{m.number}: {frozen}")
    return True


def _labels_now(number: int) -> tuple[str, ...]:
    view = json.loads(gh("pr", "view", str(number), "--json", "labels") or "{}")
    return tuple(label.get("name", "") for label in view.get("labels") or [] if isinstance(label, dict))


def _batch_freeze_refusal(plan: Plan) -> str | None:
    """Why the built batch may not be published or merged, judged on the
    batch as a whole with master's guard: every commit since its base must
    be a member's merge or the one generated commit, the generated commit
    touches nothing frozen, and a member merge that changes frozen paths
    still carries the exception label (read again now: it may have been
    removed since `build`). A member whose head the batch already
    contained has no merge of its own: its changes entered under the
    containing member's merge, judged with that member's labels."""
    if not _is_ancestor(plan.base_sha, plan.head):
        return (f"{plan.branch}'s head {plan.head[:12]} does not descend from its base "
                f"{plan.base_sha[:12]}; rebuild it")
    freeze = _freeze_module(plan.base_sha, plan.merged, plan.head)
    members = {m.sha: m for m in plan.merged if m.number not in plan.contained}
    seen: set[str] = set()
    generated = 0
    for commit in _out("rev-list", "--first-parent", "--reverse",
                       f"{plan.base_sha}..{plan.head}").split():
        parents = _out("rev-list", "--parents", "-n", "1", commit).split()[1:]
        if len(parents) == 2 and parents[1] in members:
            m = members[parents[1]]
            seen.add(m.sha)
            first = _frozen_refusal(freeze, commit, (freeze.EXCEPTION_LABEL,))
            if first:   # unreadable
                return f"#{m.number}'s merge {commit[:12]}: {first}"
            if _frozen_refusal(freeze, commit, ()):
                frozen = _frozen_refusal(freeze, commit, _labels_now(m.number))
                if frozen:
                    return (f"#{m.number} no longer carries the {freeze.EXCEPTION_LABEL} label its "
                            f"Python change was admitted with: {frozen}; rebuild without it, or "
                            "restore the label if the maintainer's exception stands")
            continue
        subject = _out("log", "-1", "--format=%s", commit)
        if len(parents) == 1 and subject == CENSUS_SUBJECT and generated == 0:
            generated += 1
            frozen = _frozen_refusal(freeze, commit, ())
            if frozen:
                return f"the generated commit {commit[:12]} changes the frozen package: {frozen}"
            continue
        return (f"commit {commit[:12]} ({subject!r}) on {plan.branch} is neither a member merge "
                "nor the one generated commit; nothing is fixed inside a batch, so rebuild it")
    missing = [f"#{m.number}" for m in plan.merged if m.sha not in seen
               and not (m.number in plan.contained and _is_ancestor(m.sha, plan.head))]
    if missing:
        return f"the batch lacks the merges of {', '.join(missing)}; rebuild it"
    for m in plan.merged:
        if _own_frozen_refusal(freeze, plan.base_sha, m, (freeze.EXCEPTION_LABEL,)):
            return f"#{m.number}'s change could not be read for the Python freeze check; rebuild it"
        if _own_frozen_refusal(freeze, plan.base_sha, m, ()):
            frozen = _own_frozen_refusal(freeze, plan.base_sha, m, _labels_now(m.number))
            if frozen:
                return (f"#{m.number}'s own change touches the frozen package without the "
                        f"{freeze.EXCEPTION_LABEL} label: {frozen}; rebuild without it, or "
                        "restore the label if the maintainer's exception stands")
    for number in plan.carried:
        if freeze.EXCEPTION_LABEL not in _labels_now(number):
            return (f"#{number}'s change to the frozen package is in this batch through a stacked "
                    f"pull request, and #{number} no longer carries the {freeze.EXCEPTION_LABEL} "
                    "label it was admitted with; rebuild without the stack, or restore the label "
                    "if the maintainer's exception stands")
    return None


def _is_ancestor(ancestor: str, descendant: str) -> bool:
    return git("merge-base", "--is-ancestor", ancestor, descendant, check=False).returncode == 0


# The one frozen-package file a release cut changed (the packaged compose
# copy): the only package path a cut may change, label or no label. Read only
# for a base that still carries the freeze; master has deleted the package.
CUT_FROZEN_FILES = frozenset({"pseudolife_memory/compose/docker-compose.yml"})
# The open pull requests build lists to find any a member's head carries; a
# listing that reaches this many may be cut off, so build refuses.
OPEN_PR_LIMIT = 500


def _own_frozen_paths(freeze, base_sha: str, sha: str) -> list[str] | None:
    """The frozen paths a pull request's own change against master touches
    (from its merge base); None when it cannot be read."""
    common = git("merge-base", base_sha, sha, check=False)
    paths = freeze.changed_paths(Path.cwd(), common.stdout.strip(), sha) if common.returncode == 0 else None
    return None if paths is None else freeze.frozen_paths(paths)


def _has_commit(sha: str) -> bool:
    return git("cat-file", "-e", f"{sha}^{{commit}}", check=False).returncode == 0


def _open_rows() -> list[dict]:
    """Every open pull request, whatever its base: one a member's head
    carries is judged on its own change. Fails closed on a failed or
    possibly cut-off listing, since a missing row is a parent unjudged."""
    try:
        text = gh("pr", "list", "--state", "open", "--limit", str(OPEN_PR_LIMIT), "--json",
                  "number,headRefOid,labels")
    except Refusal as error:
        raise Refusal(f"build lists every open pull request, to judge any a member's head carries "
                      f"for the Python freeze, and that listing failed: {error}; rerun once "
                      "`gh pr list --state open` works (`gh auth status`, the network)") from None
    rows = json.loads(text or "[]")
    if len(rows) >= OPEN_PR_LIMIT:
        raise Refusal(f"the listing of open pull requests reached its limit of {OPEN_PR_LIMIT}, so an "
                      "open pull request a member's head carries could be missing from it and go "
                      "unjudged by the Python freeze; raise OPEN_PR_LIMIT in ops/integrate.py and rebuild")
    return rows


def _fetch_listed(members: list[Member]) -> None:
    """Fetch each listed head not yet local, so the freeze can read it."""
    for m in members:
        if not _has_commit(m.sha):
            git("fetch", "-q", REMOTE, f"pull/{m.number}/head", check=False)


class _Prepass:
    """What the freeze decided before anything merges, for every listed
    member and every open pull request a member's head carries:
    ``refused`` (sha -> (number, reason, keep the label)) and ``exceptions``
    (sha -> (number, frozen paths)) for the labelled changes to the package."""

    def __init__(self):
        self.refused: dict[str, tuple[int, str, bool]] = {}
        self.exceptions: dict[str, tuple[int, set[str]]] = {}


def _freeze_prepass(plan: Plan, freeze, members: list[Member]) -> _Prepass:
    """Each pull request is judged on its own change, whichever merge carries
    it. A member's head can carry open pull requests that are not listed
    (no batch label, or not ready): those are found among the open pull
    requests whose head is in a member's history, and judged the same way."""
    result = _Prepass()
    listed = {m.number for m in members}
    _fetch_listed(members)
    # A listed head that cannot be had (it moved after listing) is left to
    # _merge_members, which drops it as moved; nothing of it can merge.
    present = [m for m in members if _has_commit(m.sha)]
    judged: list[tuple[Member, bool]] = [(m, True) for m in present]
    history: set[str] = set()
    for m in present:
        history.update(_out("rev-list", m.sha, f"^{plan.base_sha}").split())
    heads = {m.sha for m in present}
    for row in _open_rows():
        head = row.get("headRefOid") or ""
        # Whatever its base: a parent stacked on another branch is carried
        # all the same. A head a member has is judged as that member.
        if row.get("number") in listed or head not in history or head in heads:
            continue
        labels = tuple(label.get("name", "") for label in row.get("labels") or [] if isinstance(label, dict))
        judged.append((Member(number=row["number"], title="", sha=head, url="", review="", checks="",
                              labels=labels), False))
    own: dict[str, list[str]] = {}
    for m, is_member in judged:
        paths = _own_frozen_paths(freeze, plan.base_sha, m.sha)
        if paths is None:
            # The checkout's fault or the branch's, not the change's: no
            # comment, no label removed, and nothing is built.
            raise Refusal(f"#{m.number}'s change against {BASE} could not be read for the Python "
                          f"freeze check (git merge-base or diff of {m.sha[:12]} failed): the batch "
                          "checkout is shallow or missing objects (fetch with full history), or the "
                          f"branch has no history in common with {BASE} (remove `{plan.label}` from "
                          f"#{m.number} until it does); no label was changed")
        own[m.sha] = paths
        beyond = sorted(set(paths) - CUT_FROZEN_FILES)
        if paths and beyond and _is_release_cut(plan.base_sha, m):
            result.refused[m.sha] = (m.number, (
                f"it is a release cut, and its change against {BASE} also changes "
                f"{', '.join(beyond)} inside the frozen Python package, where a cut may change only "
                f"{', '.join(sorted(CUT_FROZEN_FILES))} (the version cut), label or no label: move "
                f"that change to its own pull request, then re-apply `{plan.label}`"), False)
        elif paths and freeze.EXCEPTION_LABEL in m.labels:
            result.exceptions[m.sha] = (m.number, set(paths))
    for m, is_member in judged:
        paths = own[m.sha]
        if not paths or freeze.EXCEPTION_LABEL in m.labels or m.sha in result.refused:
            continue
        # A stacked child whose frozen files are exactly a labelled
        # parent's (nothing frozen changes from that parent's head to its
        # own) waits for that parent, keeping its label, rather than being
        # told to rewrite in Rust a change it did not make. One that edits
        # them further has a Python change of its own, refused below.
        parents = [number for sha, (number, _) in result.exceptions.items()
                   if sha != m.sha and _is_ancestor(sha, m.sha) and _frozen_between(freeze, sha, m.sha) == []]
        if parents:
            names = ", ".join(f"#{number}" for number in parents)
            result.refused[m.sha] = (m.number, (
                f"its own change against {BASE} holds {names}'s labelled change to the frozen "
                f"Python package, since it is stacked on {names}; it joins once {names} has "
                f"landed, or carries `{freeze.EXCEPTION_LABEL}` itself if the maintainer rules "
                "the exception covers it"), True)
            continue
        reason = freeze.refusal(paths)
        if is_member and set(paths) <= CUT_FROZEN_FILES and _is_release_cut(plan.base_sha, m):
            # Not "do it in Rust": a cut may still edit the packaged compose
            # copy, under an exception only the maintainer grants, per cut.
            reason += (f" This is a release cut, which may still edit that version file under an "
                       f"exception only the maintainer grants: once the maintainer has ruled it for "
                       f"this cut, it carries `{freeze.EXCEPTION_LABEL}` (applied by the maintainer, "
                       f"or by the conductor after that ruling), then re-apply `{plan.label}`")
        result.refused[m.sha] = (m.number, reason, False)
    return result


def _frozen_between(freeze, a: str, b: str) -> list[str] | None:
    """The frozen paths that differ between two commits; None when unread."""
    paths = freeze.changed_paths(Path.cwd(), a, b)
    return None if paths is None else freeze.frozen_paths(paths)


def _own_frozen_refusal(freeze, base_sha: str, m: Member, labels) -> str | None:
    """Why a member's own change against master (from its merge base) may
    not land: it touches the frozen package without the exception label.
    Judged per pull request, whichever merge carries the change: a stacked
    child merged first carries its parent's change, and the parent still
    needs its own label."""
    common = git("merge-base", base_sha, m.sha, check=False)
    paths = (freeze.changed_paths(Path.cwd(), common.stdout.strip(), m.sha)
             if common.returncode == 0 else None)
    if paths is None:
        return "its change could not be read for the Python freeze check; rebuild once git can read it"
    refused = freeze.frozen_paths(paths)
    if refused and freeze.EXCEPTION_LABEL not in labels:
        return freeze.refusal(refused)
    return None


def _carried(refused: dict, m: Member) -> list[int]:
    """The refused pull requests ``m``'s head carries. A waiting entry (keep)
    only waits on a labelled parent, and its frozen files are that parent's:
    carrying it carries nothing unruled."""
    return [number for sha, (number, _, keep) in refused.items()
            if not keep and sha != m.sha and _is_ancestor(sha, m.sha)]


def _carried_reason(freeze, carried: list[int]) -> str:
    names = ", ".join(f"#{number}" for number in carried)
    return (f"its head carries {names}'s change to the frozen Python package, which "
            f"{names} is not labelled `{freeze.EXCEPTION_LABEL}` for; it joins once "
            f"{names} lands, leaves the stack, or the maintainer rules {names}'s change "
            "an exception")


def _once_ready(base_sha: str, m: Member, freeze, prepass: _Prepass) -> list[str]:
    """What would still refuse a member that sits this batch out as not
    ready, once it is: the checks `_merge_members` runs only after
    readiness, judged against master alone. Without this, a pending replay
    hides a budget or freeze refusal until the replay has finished."""
    if not _has_commit(m.sha):
        return [f"its listed head {m.sha[:12]} is not in this checkout (it moved after listing), "
                "so it was not judged further; rebuild to judge it"]
    reasons: list[str] = []
    # The freeze's own verdict, as `_merge_members` would give it; the merge
    # check below would only repeat it, and for a child waiting on a
    # labelled parent would contradict it.
    judged = False
    if m.sha in prepass.refused:
        reasons.append(prepass.refused[m.sha][1])
        judged = True
    if carried := _carried(prepass.refused, m):
        reasons.append(_carried_reason(freeze, carried))
        judged = True
    if _is_release_cut(base_sha, m):
        unfolded = _unfolded_reason(base_sha, _out("merge-base", base_sha, m.sha), m)
        if unfolded:
            reasons.append(unfolded)
    try:
        _budget_member_evidence(base_sha, m)
    except (ValueError, TypeError, KeyError, Refusal) as error:
        reasons.append(f"CI budget metadata refused: {error}")
    try:
        if failed := _hygiene_verdict(Plan(branch="", base_sha=base_sha), m, quiet=True):
            reasons.append(failed)
    except Refusal as error:
        reasons.append(str(error))
    merged = git("merge-tree", "--write-tree", "--name-only", "--no-messages", base_sha, m.sha, check=False)
    lines = merged.stdout.splitlines()
    if merged.returncode == 1:
        files = [line for line in lines[1:] if line]
        # `_merge_members` normalizes a conflict in the budget file alone
        # (`_merge_budget_conflict`), so only that merge can tell.
        if files != [CI_BUDGET]:
            reasons.append(f"its merge onto {BASE} conflicts in {', '.join(files) or 'files git did not name'}")
    elif merged.returncode != 0 or not lines:
        reasons.append(f"its merge onto {BASE} could not be computed ({merged.stderr.strip() or 'no tree'})")
    elif not judged:
        frozen = _frozen_between(freeze, base_sha, lines[0])
        if frozen is None:
            reasons.append(f"its merge onto {BASE} could not be read for the Python freeze check")
        elif frozen and freeze.EXCEPTION_LABEL not in m.labels:
            reasons.append(freeze.refusal(frozen))
    return list(dict.fromkeys(reasons))


def _report_once_ready(base_sha: str, waiting: list[tuple[Member, str]], freeze, prepass: _Prepass) -> None:
    """Report only: it never refuses, so a build it follows stands as built."""
    for m, _ in waiting:
        try:
            later = _once_ready(base_sha, m, freeze, prepass)
        except Refusal as error:
            later = [f"it could not be judged further ({error})"]
        print(f"  #{m.number}, once ready: " + ("nothing else refuses it" if not later else
                                                "; and ".join(later)))


# The pull request checks of ci.yml's guards step (rust/ci/pr_hygiene.py): a
# changelog fragment or a `Changelog: none - <reason>` line, and GitHub
# noreply commit addresses. A pull request can reach a batch without that
# step having passed on its head (opened before the step existed, a diff
# that ran the full lanes instead, a push after it was labelled), so `build`
# runs the same `evaluate` on every member before merging it (maintainer
# ruling, 11 December 2026) and leaves out, keeping its label, one that
# fails. A check it cannot evaluate refuses the build.
HYGIENE = "rust/ci/pr_hygiene.py"
HYGIENE_MODULES = (("rust.ci.pr_hygiene", HYGIENE),
                   ("rust.ci.parity_scope", CI_SCOPE_CODE),
                   ("ops.ci_batch_passed", "ops/ci_batch_passed.py"))


@functools.lru_cache(maxsize=1)
def _hygiene():
    """This controller's rust/ci/pr_hygiene.py, the one implementation of the
    checks, never Python from a member head: `build` loads it before it
    switches to the batch branch or merges anything."""
    root = Path(__file__).resolve().parents[1]
    added = str(root) not in sys.path
    if added:
        sys.path.insert(0, str(root))
    try:
        module = importlib.import_module(HYGIENE_MODULES[0][0])
    except Exception as error:   # any failure to load is a refusal, never a pass
        raise Refusal(f"this controller checkout cannot load {HYGIENE} ({type(error).__name__}: {error}), "
                      "which runs the pull request checks on each member; update the controller "
                      "checkout (git pull) and retry; nothing was built") from None
    finally:
        if added:
            sys.path.remove(str(root))
    for name, relative in HYGIENE_MODULES:
        loaded = getattr(sys.modules.get(name), "__file__", None)
        if not loaded or Path(loaded).resolve() != (root / relative).resolve():
            raise Refusal(f"`{name}` loaded from {loaded or 'nowhere'}, not this controller's {relative}: "
                          "an installed package named `rust` or `ops` shadows the checkout. Uninstall it "
                          "or run build from a clean environment; nothing was built")
    return module


def _hygiene_verdict(plan: Plan, m: Member, *, quiet: bool = False) -> str:
    """The guards step's pull request checks on `m`'s pinned head, merged
    with the batch base as GitHub merges a pull request with its base: why
    it is left out, in one line, or "" when it passes. Anything that cannot
    be read refuses. `quiet` (the once-ready report) prints nothing."""
    if m.sha in plan.hygiene:
        return plan.hygiene[m.sha][1]
    hygiene = _hygiene()
    why = f"could not run the pull request checks on #{m.number} at {m.sha[:12]}"
    fix = ("; it is judged again at the next build" if quiet
           else f"; nothing was built. Retry build once GitHub answers, or remove `{plan.label}` "
                f"from #{m.number} to build the others without it")
    others = ("" if quiet else f"; nothing was built (remove `{plan.label}` from #{m.number} to "
              "build the others without it)")
    # Fork and bot as the guards step decides them: its own functions on the
    # REST pull request its event carries (head and base repositories,
    # `user.type`). A field it reads that is absent or of the wrong type is
    # unknown, never the default those functions would fall back to.
    try:
        pull = json.loads(gh("api", f"repos/{{owner}}/{{repo}}/pulls/{m.number}"))
    except (Refusal, ValueError) as error:
        raise Refusal(f"{why}: GitHub's record of the pull request could not be read ({error}){fix}") from None
    head = pull.get("head") if isinstance(pull, Mapping) else None
    head_repo = head.get("repo", ...) if isinstance(head, Mapping) else ...   # ...: absent
    unread = [name for name, ok in (
        ("user.type", isinstance(pull, Mapping) and isinstance(pull.get("user"), Mapping)
         and isinstance(pull["user"].get("type"), str)),
        ("head.repo", head_repo is None or isinstance(head_repo, Mapping)
         and isinstance(head_repo.get("full_name"), str)),
        ("base.repo.full_name", isinstance(pull, Mapping) and isinstance(pull.get("base"), Mapping)
         and isinstance(pull["base"].get("repo"), Mapping)
         and isinstance(pull["base"]["repo"].get("full_name"), str)),
    ) if not ok]
    if unread:
        raise Refusal(f"{why}: GitHub's record of the pull request has no readable "
                      f"{', '.join(f'`{name}`' for name in unread)}, so whether it is a fork's or a bot's "
                      f"pull request is unknown{fix}; if it repeats, read "
                      f"`gh api repos/{{owner}}/{{repo}}/pulls/{m.number}`")
    event = {"pull_request": pull}
    fork, bot = hygiene.from_fork(event), hygiene.opened_by_bot(event)
    # The merge tree, as CI's merge checkout is the head merged with its
    # base: a conflicting merge still writes one (its conflicted files with
    # markers), and a member merged after a census or budget conflict needs
    # a verdict too.
    merged = git("merge-tree", "--write-tree", "--name-only", "--no-messages",
                 plan.base_sha, m.sha, check=False)
    tree = merged.stdout.splitlines()[0].strip() if merged.stdout.strip() else ""
    if merged.returncode not in (0, 1) or not re.fullmatch(r"[0-9a-f]{40}", tree):
        raise Refusal(f"{why}: `git merge-tree` of the base {plan.base_sha[:12]} and the head wrote "
                      f"no tree ({merged.stderr.strip() or 'no output'}); needs git 2.38+, and both "
                      f"commits fetched{others}")
    try:
        changes = hygiene.net_changes(Path(_out("rev-parse", "--show-toplevel")), plan.base_sha, tree)
    except (subprocess.SubprocessError, OSError, ValueError) as error:
        raise Refusal(f"{why}: its changes against the base {plan.base_sha[:12]} could not be read "
                      f"({error}); retry build, and if it repeats, run `git diff --name-status "
                      f"{plan.base_sha[:12]} {tree[:12]}` here{others}") from None

    def get(path: str):
        return json.loads(gh("api", path))

    try:
        # A commit missing a field the checks read is unreadable, not a
        # failure: pull_request_commits refuses it, for the guards step too.
        commits = hygiene.pull_request_commits(get, "{owner}/{repo}", plan.base_sha, m.sha)
    except (Refusal, hygiene.ApiError, OSError, ValueError, AttributeError, TypeError) as error:
        raise Refusal(f"{why}: GitHub's comparison of the base {plan.base_sha[:12]} and the head "
                      f"could not be read in full ({type(error).__name__}: {error}){fix}; an HTTP 4xx "
                      "or a short listing that repeats needs the maintainer to look at that "
                      "comparison") from None
    problems, warnings = hygiene.evaluate(changes, commits, fork=fork, bot=bot)
    reason = ""
    if problems:
        # The address problems (one per commit) said once, naming every
        # offending commit and one fix; the changelog problem as written.
        per_commit = set(hygiene.author_problems(commits))
        parts = ([hygiene.address_summary(commits) or ""] if per_commit & set(problems) else [])
        parts += [problem for problem in problems if problem not in per_commit]
        reason = (f"fails the pull request checks on its head {m.sha[:12]} ({HYGIENE}, as ci.yml's "
                  "guards step runs them): " + " ".join(part for part in parts if part)
                  + " It keeps its label and joins a batch built after the fix is pushed.")
    plan.hygiene[m.sha] = (m.number, reason)
    if quiet:
        return reason
    for warning in warnings:
        print(f"  warning #{m.number}: {hygiene.FORK_WARNING}{warning}")
    if not problems:
        addresses = (f"{len(warnings)} address warning(s) above, which do not fail a fork pull request"
                     if warnings else "noreply addresses")
        fragment = ("changelog check skipped, a bot opened it" if bot else
                    "changelog fragment present or not needed")
        print(f"  checked #{m.number} {m.sha[:12]}: pull request checks passed "
              f"({len(commits)} commit(s): {addresses}; {fragment})")
    return reason


def _hygiene_landing(plan: Plan) -> None:
    """A member left out by the checks whose commits a merged member's head
    carries (a stacked child) lands through that member, whose own checks
    covered them (its compare lists them; its net diff includes them): say
    so on the left-out member's line rather than claim it stays out."""
    for d in plan.dropped:
        number, reason = plan.hygiene.get(d.member.sha, (None, ""))
        if not reason or number != d.member.number:
            continue
        d.reason = d.reason.split(LANDS_WITH, 1)[0]
        through = [m.number for m in plan.merged
                   if m.sha != d.member.sha and _is_ancestor(d.member.sha, m.sha)
                   and not _is_ancestor(d.member.sha, plan.base_sha)]
        if through:
            names = ", ".join(f"#{n}" for n in through)
            d.reason += (f"{LANDS_WITH}{names}, whose head carries them and whose own pull request "
                         "checks passed on them")
            print(f"  #{d.member.number}'s commits land with {names}")


LANDS_WITH = " Its commits land with "


def _admit(plan: Plan, m: Member) -> None:
    """Every merge site admits a member through here: only a head whose pull
    request checks passed in this build joins the batch."""
    if plan.hygiene.get(m.sha, (None, None))[1] != "":
        raise Refusal(f"#{m.number} reached the merge at {m.sha[:12]} without passing the pull "
                      "request checks; this is a bug in ops/integrate.py, and nothing was built")
    plan.merged.append(m)


def _merge_members(plan: Plan, members: list[Member], freeze=None, prepass: _Prepass | None = None) -> None:
    freeze = freeze or _freeze_module(plan.base_sha, members)
    # Every pull request's own change is judged before anything merges
    # (_freeze_prepass, over the whole listing when _merge_batch gives it),
    # so a member whose head carries a refused one (a stacked child over a
    # parent still waiting on its CI, or not listed at all) is left out too,
    # whichever order they were labelled in.
    prepass = prepass or _freeze_prepass(plan, freeze, members)
    own = prepass.refused
    for m in members:
        reason = _not_ready(m)
        if reason:
            plan.dropped.append(Dropped(m, reason, comment=False))
            continue
        head = _fetch_head(m.number)
        if head != m.sha:
            plan.dropped.append(Dropped(
                m, f"head moved from {m.sha[:12]} to {head[:12]} after listing; "
                   "rebuild to include it", comment=False))
            continue
        if m.sha in own:
            _, reason, keep = own[m.sha]
            plan.dropped.append(Dropped(m, reason, comment=not keep))
            print(f"  {'left out' if keep else 'dropped'} #{m.number}: {reason}")
            continue
        carried = _carried(own, m)
        if carried:
            reason = _carried_reason(freeze, carried)
            plan.dropped.append(Dropped(m, reason, comment=False))
            print(f"  left out #{m.number}: {reason}")
            continue
        reason = _hygiene_verdict(plan, m)
        if reason:
            plan.dropped.append(Dropped(m, reason, comment=False))
            print(f"  left out #{m.number}: {reason}")
            continue
        try:
            _budget_member_evidence(plan.base_sha, m)
        except (ValueError, TypeError, KeyError) as error:
            reason = f"CI budget metadata refused: {error}"
            plan.dropped.append(Dropped(m, reason))
            print(f"  dropped #{m.number}: {reason}")
            continue
        # rerere off: a replayed resolution would be a conflict resolved
        # inside the batch, and would hide the conflict from --diff-filter=U.
        before = _out("rev-parse", "HEAD")
        proc = git("-c", "rerere.enabled=false", "merge", "--no-ff", "--no-edit", "-m",
                   f"Merge #{m.number} into {plan.branch}: {m.title}", m.sha,
                   check=False)
        if proc.returncode == 0 and _out("rev-parse", "HEAD") == before:
            # "Already up to date": the batch holds this head already (a
            # stacked child merged first, or a head on master GitHub has not
            # marked merged). No merge commit to judge; HEAD^1 would be the
            # previous member's merge, or below the base.
            if not _is_ancestor(m.sha, before):
                raise Refusal(f"merging #{m.number} made no commit, yet its head "
                              f"{m.sha[:12]} is not in the batch")
            _admit(plan, m)
            plan.contained.append(m.number)
            print(f"  merged #{m.number} {m.sha[:12]} {m.title} (already contained)")
            continue
        if proc.returncode == 0:
            if _undo_merge_if_frozen(plan, m, freeze):
                continue
            if _undo_merge_if_harness_incomplete(plan, m, before):
                continue
            if _undo_merge_if_budget_unaccepted(plan, m, before):
                continue
            _admit(plan, m)
            print(f"  merged #{m.number} {m.sha[:12]} {m.title}")
            continue
        conflicted = _out("diff", "--name-only", "--diff-filter=U").splitlines()
        if _merge_census_conflict(plan.base_sha, conflicted):
            if _undo_merge_if_frozen(plan, m, freeze):
                continue
            if _undo_merge_if_harness_incomplete(plan, m, before):
                continue
            if _undo_merge_if_budget_unaccepted(plan, m, before):
                continue
            _admit(plan, m)
            plan.census_conflicts.append(m.number)
            print(f"  merged #{m.number} {m.sha[:12]}; census conflict awaits regeneration")
            continue
        if _merge_budget_conflict(plan.base_sha, conflicted):
            if _undo_merge_if_frozen(plan, m, freeze):
                continue
            if _undo_merge_if_harness_incomplete(plan, m, before):
                continue
            if _undo_merge_if_budget_unaccepted(plan, m, before):
                continue
            _admit(plan, m)
            print(f"  merged #{m.number} {m.sha[:12]} after normalizing derived CI budget metadata")
            continue
        if git("rev-parse", "-q", "--verify", "MERGE_HEAD", check=False).returncode == 0:
            git("merge", "--abort")
        if not conflicted:
            raise Refusal(f"merging #{m.number} failed without a conflict: "
                          + (proc.stderr.strip() or proc.stdout.strip()))
        reason = _collision(m, conflicted, plan.merged, plan.base_sha)
        plan.dropped.append(Dropped(m, reason))
        print(f"  dropped #{m.number}: {reason}")
    _hygiene_landing(plan)


def _undo_merge_if_harness_incomplete(plan: Plan, member: Member, before: str) -> bool:
    # A refusal is attributable only when the preceding combined tree was
    # readable. Judge each tentative merge before any compile or full suite.
    try:
        _harness_recipe(before)
    except Refusal:
        # A repair can span members. An inherited unreadable tree cannot be
        # blamed on this member; the completed head is still checked strictly.
        return False
    head = _out("rev-parse", "HEAD")
    try:
        _harness_recipe(head)
    except Refusal as error:
        git("reset", "--hard", before)
        reason = str(error)
        plan.dropped.append(Dropped(member, reason))
        print(f"  dropped #{member.number}: {reason}")
        return True
    return False


# The census script is member code, so it runs without the operator's tokens
# in its environment: only what Python and git need to start, on Windows or
# POSIX. (It still runs as the operator, as the full suite does.)
CENSUS_ENV = ("PATH", "PATHEXT", "SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "COMSPEC",
              "TEMP", "TMP", "TMPDIR", "HOME", "USERPROFILE", "LANG", "LC_ALL",
              "PYTHONUTF8", "PYTHONIOENCODING")


def _census_module(base_sha: str):
    """Load the census module from the base commit, or return None.

    A stacked build uses the open parent's head. Its rebuild uses merged master.
    """
    shown = git("show", f"{base_sha}:{CENSUS}", check=False)
    if shown.returncode != 0:
        return None
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "producer_census.py"
        path.write_text(shown.stdout, encoding="utf-8")
        spec = importlib.util.spec_from_file_location("_batch_producer_census", path)
        module = importlib.util.module_from_spec(spec)
        try:
            spec.loader.exec_module(module)
        except (Exception, SystemExit) as exc:
            raise Refusal(f"{BASE}'s own {CENSUS} fails to load ({exc!r}); the census "
                          f"is broken on {BASE} itself, so fix it there before "
                          "building") from None
    return module


def _census_inputs(base_sha: str) -> set[str] | None:
    """Read CURRENCY_INPUTS from the base commit's census module, when present.

    This includes the open parent's code during a stacked build. The script
    itself is an input, so edits by members of the batch being built are caught.
    """
    module = _census_module(base_sha)
    return None if module is None else set(module.CURRENCY_INPUTS)


def _census_drift(rev: str) -> set[str]:
    """The paths whose trusted manual shapes the census committed at `rev`
    withdrew (its `manual_drift`), parsed as data; empty when it has none."""
    shown = git("show", f"{rev}:{CENSUS_JSON}", check=False)
    if shown.returncode != 0:
        return set()
    try:
        drift = json.loads(shown.stdout).get("manual_drift")
    except (ValueError, AttributeError, RecursionError):
        return set()
    if not isinstance(drift, list):
        return set()
    return {d["path"] for d in drift
            if isinstance(d, dict) and isinstance(d.get("path"), str)}


def _census_run(root: Path, *args: str, event: dict | None = None
                ) -> subprocess.CompletedProcess:
    """Run the batch head's census script, member code, with only the
    environment Python and git need (CENSUS_ENV) and, for `--ci-check`, the
    GitHub event CI would give it."""
    env = {k: v for k, v in os.environ.items() if k.upper() in CENSUS_ENV}
    with tempfile.TemporaryDirectory() as tmp:
        if event is not None:
            path = Path(tmp) / "event.json"
            path.write_text(json.dumps(event), encoding="utf-8")
            env["GITHUB_EVENT_PATH"] = str(path)
        return _run([sys.executable, CENSUS, *args], check=False, cwd=root, env=env)


def _census_ci_fails(root: Path, plan: Plan) -> bool:
    """Would CI's producer census check fail on HEAD, the batch's pull
    request? Runs the step CI runs, `rust/producer_census.py --ci-check`,
    with the event of a pull request from the batch branch on its base,
    which CI gates on census currency whatever the diff."""
    # A stacked head must pass the same strict currency check as the real
    # batch. Only the simulated event uses the eventual integration prefix.
    ref = PREFIX + plan.branch.removeprefix(STACKED_PREFIX) if plan.stacked_parent else plan.branch
    event = {"pull_request": {"base": {"sha": plan.base_sha}, "head": {"ref": ref}}}
    proc = _census_run(root, "--ci-check", event=event)
    if proc.returncode == 1 and "producer census is stale" in proc.stderr:
        return True
    if proc.returncode != 0:
        raise Refusal(f"`python {CENSUS} --ci-check` failed ({proc.returncode}) on "
                      f"the batch head: {proc.stderr.strip() or proc.stdout.strip()}")
    return False


def _census_failure(proc: subprocess.CompletedProcess, root: Path) -> str:
    """The census script's failure in one line, its last output line, with
    this machine's paths replaced: it is posted on a public pull request."""
    lines = (proc.stderr.strip() or proc.stdout.strip()).splitlines()
    text = lines[-1].strip() if lines else ""
    for path, name in ((root, "<checkout>"), (Path.home(), "<home>")):
        for form in {str(path), path.as_posix()}:
            text = re.sub(re.escape(form), name, text, flags=re.IGNORECASE)
    return f"exit {proc.returncode}" + (f": {text[:300]}" if text else "")


def _regenerate_census(plan: Plan) -> str | None:
    """Regenerate the producer census on HEAD with the head's own script and
    commit it as the batch's one generated commit when it changed: derived
    data, so no member is edited and no member ever has to regenerate it
    (#960 and #974 each went stale three times on 2026-10-26 doing so).
    Returns the script's failure, leaving HEAD as it was, or None."""
    root = Path(_out("rev-parse", "--show-toplevel")).resolve()
    census_needed = _census_inputs(plan.base_sha) is not None
    if census_needed:
        if not (root / CENSUS).is_file():
            return f"the batch head has no {CENSUS}"
        proc = _census_run(root)
        if proc.returncode != 0:
            git("reset", "-q", "--hard", "HEAD")
            return _census_failure(proc, root)
    # Staged first: when a member deleted the census, the rewrite is untracked
    # and an unstaged diff would never show (or commit) it.
    if (root / CENSUS_JSON).is_file():
        git("add", "--", CENSUS_JSON)
    census_changed = _out("diff", "--name-only", "HEAD").splitlines()
    if any(path != CENSUS_JSON for path in census_changed):
        git("reset", "-q", "--hard", "HEAD")
        raise Refusal(f"`python {CENSUS}` on the batch head changed "
                      f"{', '.join(census_changed)}, not only {CENSUS_JSON}; "
                      "nothing was committed. Find the member that made it do so "
                      "and leave it out of the next build")
    try:
        budget_paths = _regenerate_budget(plan, root)
    except Refusal:
        git("reset", "-q", "--hard", "HEAD")
        raise
    changed = _out("diff", "--name-only", "HEAD").splitlines()
    if not changed:
        # A member's own census can already be current and still withdraw
        # manual shapes master's had not.
        plan.census_drift = sorted(_census_drift("HEAD") - _census_drift(plan.base_sha))
        return None
    if set(changed) - ({CENSUS_JSON} | budget_paths):
        git("reset", "-q", "--hard", "HEAD")
        raise Refusal(f"`python {CENSUS}` on the batch head changed "
                      f"{', '.join(changed)}, outside the declared generated metadata; "
                      "nothing was committed. Find the member that made it do so "
                      "(run it on each member's head) and leave it out of the next build")
    git("commit", "-q", "-m", CENSUS_SUBJECT, "-m",
        "Generated producer census and CI fingerprint metadata on the batch head; "
        "authored budgets and reviewed reasons were preserved, and no member code was edited.", "--", *changed)
    if census_needed and _census_ci_fails(root, plan):
        raise Refusal(f"the census `python {CENSUS}` just wrote on the batch head is "
                      "already stale by its own `--ci-check`, so the script does not "
                      f"reproduce its output: if a member changes {CENSUS}, leave it "
                      "out of the next build; otherwise fix the script on master")
    plan.census_commit = _out("rev-parse", "HEAD")
    plan.census_drift = sorted(_census_drift("HEAD") - _census_drift(plan.base_sha))
    print(f"  regenerated CI metadata in {plan.census_commit[:12]}")
    return None


def _census_reason(member: Member, files: list[str], failure: str,
                   culprits: list[Member]) -> str:
    others = [f"#{m.number}" for m in culprits if m is not member]
    also = (f"; {' and '.join(others)} also change{'s' if len(others) == 1 else ''} "
            "them and left this batch too" if others else "")
    return (f"changes the producer census inputs ({', '.join(files)}), and "
            f"`python {CENSUS}` fails on the batch head ({failure}){also}; make it run "
            f"on this branch merged with {BASE}, rerun its targeted tests, then "
            "re-apply the label")


def _remerge(plan: Plan, members: list[Member], dropped: list[Dropped],
             out: set[int], freeze=None, prepass: _Prepass | None = None) -> None:
    """Merge `members` but `out` again from the base, in their order."""
    git("reset", "-q", "--hard", plan.base_sha)
    plan.merged, plan.dropped, plan.contained, plan.carried = [], list(dropped), [], []
    plan.census_conflicts = []
    _merge_members(plan, [m for m in members if m.number not in out], freeze, prepass)
    _record_carried(plan, prepass)


def _record_carried(plan: Plan, prepass: _Prepass | None) -> None:
    """The labelled exceptions in the batch head that did not merge themselves."""
    if prepass is None:
        return
    merged = {m.number for m in plan.merged}
    head = _out("rev-parse", "HEAD")
    plan.carried = sorted({number for sha, (number, _) in prepass.exceptions.items()
                           if number not in merged and _is_ancestor(sha, head)})


def _merge_batch(plan: Plan, members: list[Member]) -> tuple:
    """Merge the members, then regenerate derived CI metadata on the head
    (see `_regenerate_census`). When the head's census script fails, the
    members whose own diff changes the census inputs leave and the rest
    merge again from the base. Nothing else is added inside a batch."""
    # The freeze judges the whole listing (and the open pull requests it
    # carries) before the cut search narrows it to one member.
    try:
        _harness_recipe(plan.base_sha)
    except Refusal as error:
        print(f"warning: base {plan.base_sha[:12]} has unreadable harness coverage: {error}; "
              "members may repair it, but the completed head must read cleanly", file=sys.stderr)
    _hygiene()   # loaded before the first merge, if build has not loaded it
    _fetch_listed(members)       # the first landing reads the guard the members carry
    freeze = _freeze_module(plan.base_sha, members)
    prepass = _freeze_prepass(plan, freeze, members)
    judged = (freeze, prepass)
    members = _release_cut_alone(plan, members, prepass.refused)
    cut_drops = list(plan.dropped)
    _merge_members(plan, members, freeze, prepass)
    _harness_recipe(_out("rev-parse", "HEAD"))
    _record_carried(plan, prepass)
    _refuse_a_cut_beside_others(plan)
    inputs = _census_inputs(plan.base_sha)
    if not plan.merged or inputs is None and _budget_tools(plan.base_sha) is None:
        return judged    # master has no supported generated metadata
    drops: list[Dropped] = []
    # Each round drops at least one member, so this ends. A member a dropped
    # one had kept out (a conflict with it) merges in the next round, and is
    # searched like the rest.
    while plan.merged and (failure := _regenerate_census(plan)) is not None:
        culprits = [(m, sorted(_changed(m.sha, plan.base_sha) & inputs)) for m in plan.merged]
        culprits = [(m, files) for m, files in culprits if files]
        if not culprits:
            without = (" without the members that change its inputs" if drops else
                       f", and no member's own diff changes {', '.join(sorted(inputs))}")
            raise Refusal(f"`python {CENSUS}` fails on the batch head ({failure}){without}. "
                          f"Run it on {REMOTE}/{BASE}: if it fails there too, the cause is "
                          "master or this machine; otherwise run it on each member's head "
                          "and leave out the one that breaks it")
        left = [m for m, _ in culprits]
        for m, files in culprits:
            drops.append(Dropped(m, _census_reason(m, files, failure, left)))
            print(f"  dropped #{m.number}: {drops[-1].reason}")
        out = {d.member.number for d in drops}
        print("  merging again without " + ", ".join(f"#{n}" for n in sorted(out)))
        _remerge(plan, members, cut_drops + drops, out, freeze, prepass)
        _refuse_a_cut_beside_others(plan)
    for number in plan.census_conflicts:
        print(f"  Regenerated census conflict for #{number}")
    return judged


def _refuse_a_cut_beside_others(plan: Plan) -> None:
    """A release cut is batched alone (_release_cut_alone says why); a batch
    that merged one beside anything else is refused, whatever let it through,
    so a drift between the cut search and the merge fails loudly instead of
    shipping changes outside the release notes."""
    cuts = [m.number for m in plan.merged if _is_release_cut(plan.base_sha, m)]
    if cuts and len(plan.merged) > 1:
        others = ", ".join(f"#{m.number}" for m in plan.merged if m.number not in cuts)
        raise Refusal(f"release cut {', '.join(f'#{n}' for n in cuts)} merged beside {others}, but a "
                      "cut is batched alone (the release is tagged at the batch's merge); nothing was "
                      "built. This is a fault in ops/integrate.py's cut search: build with only the "
                      "cut labelled, and report it")


def _new_markers(base_sha: str) -> list[str]:
    def files(rev: str) -> set[str]:
        proc = git("grep", "-l", "-E", MARKER_RE, rev, check=False)
        return {line.split(":", 1)[1] for line in proc.stdout.splitlines() if ":" in line}
    return sorted(files("HEAD") - files(base_sha))


def _touches_rust(base_sha: str, head: str) -> bool:
    """Does the batch change anything under rust/ but the generated census,
    which also changes when only scanned files outside rust/ did?"""
    changed = _out("diff", "--name-only", "--no-renames", base_sha, head).splitlines()
    return any(path.startswith(RUST_CHECK_DIR + "/") and path != CENSUS_JSON
               for path in changed)


def _rust_check_env() -> dict[str, str]:
    env = {k: v for k, v in os.environ.items()
           if not SECRET_ENV_RE.search(k) and not URL_CREDENTIALS_RE.search(v)}
    env["CARGO_TERM_COLOR"] = "never"   # plain `error[...]` lines to read
    return env


def _rust_check_remote() -> tuple[dict[str, str] | None, str]:
    """Where the check runs: (None, "") for this host, (config, "") for the
    remote in rust-check.remote, or (None, cause) when it cannot run."""
    where = os.environ.get(RUST_CHECK_WHERE_ENV, "")
    if where not in ("", "local", "remote"):
        return None, f"{RUST_CHECK_WHERE_ENV} must be local or remote, not {where!r}"
    if where == "local":
        return None, ""
    if not RUST_CHECK_REMOTE.exists() and where != "remote":
        return None, ""
    return _remote_config(RUST_CHECK_REMOTE, RUST_CHECK_ROLES, RUST_CHECK_DEFAULT_ROLE)


def _remote_config(path: Path, roles: tuple[str, ...], default_role: str) -> tuple[dict[str, str] | None, str]:
    if path.exists() and not path.is_file():
        return None, f"{path} is not a file; make it one or remove it"
    if not path.is_file():
        return None, f"no {path.name} (docs/dev/dev-machines.md)"
    try:
        text = path.read_text(encoding="utf-8-sig")
    except UnicodeDecodeError as exc:
        # Windows PowerShell 5.1's `>` and Out-File write UTF-16.
        return None, (f"cannot read {path.name} as UTF-8 ({exc.reason}); "
                      "write it as UTF-8 (pwsh 7, or Set-Content -Encoding utf8)")
    except OSError as exc:
        return None, f"cannot read {path.name}: {exc}"
    cfg: dict[str, str] = {}
    for number, line in enumerate(text.splitlines(), 1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        m = re.match(r"\s*([a-z_]+)\s*=\s*(.*?)\s*$", line)
        if not m or m.group(1) not in ("ssh", "repo", "role"):
            return None, (f"{path.name} line {number} is not one of ssh=, repo= "
                          "or role=")
        if m.group(1) in cfg:
            return None, f"{path.name} gives {m.group(1)}= twice"
        cfg[m.group(1)] = m.group(2)
    bad = f"{path.name} needs"
    # An ssh destination that starts with "-" would be read as an option.
    if not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.@-]*", cfg.get("ssh", "")):
        return None, f"{bad} ssh=<an ~/.ssh/config alias>"
    if not RUST_CHECK_REPO_RE.fullmatch(cfg.get("repo", "")):
        return None, (f"{bad} repo=<the path of a clone there>, in letters, digits, "
                      "spaces and _ . : \\ / ~ - only")
    cfg.setdefault("role", default_role)
    if cfg["role"] not in roles:
        return None, (f"{bad} role= to be one of {', '.join(roles)}: the batch "
                      "body prints it, so never a machine's name")
    return cfg, ""


def _cargo_verdict(code: int, lines: list[str]) -> tuple[str, str]:
    """The plan's record and the errors to print, from cargo's exit and output."""
    if code == 0:
        return "passed", ""
    errors = [line for line in lines if line.startswith("error")]
    first = errors[0].strip() if errors else f"exit {code}"
    start = lines.index(errors[0]) if errors else max(len(lines) - 40, 0)
    return f"failed: {first[:300]}", "\n".join(lines[start:start + 60])


def _ps_literal(value: str) -> str:
    """A PowerShell single-quoted literal. ASCII only, since PowerShell also
    takes the typographic quotes (U+2018 to U+201B) as quotes."""
    if not value.isascii():
        raise Refusal(f"refusing a non-ASCII value for the far half: {value!r}")
    return "'" + value.replace("'", "''") + "'"


def _remote_far(plan: Plan, cfg: dict[str, str], script_text: str, name: str,
                params: str, timeout: int, *,
                log_path: Path | None = None) -> tuple[int | None, str, list[str]]:
    """Run a far half (ops/rust-harness-remote.ps1)
    on the dev machine `cfg` names, with the batch as a git bundle on ssh's
    stdin (`<branch> ^<base>`: everything master lacks), so nothing is pushed.
    Returns the far half's exit code from its own verdict line (None when it
    gave none), the cause when it did not run, and its output lines."""
    role = cfg["role"]
    ref = f"refs/heads/{plan.branch}"
    if _out("rev-parse", ref) != plan.head:
        return None, f"{plan.branch} is not at {plan.head[:12]}", []
    with tempfile.TemporaryDirectory() as tmp:
        bundle = Path(tmp) / "batch.bundle"
        try:
            git("bundle", "create", "-q", str(bundle), ref, f"^{plan.bundle_base}")
            data = base64.b64encode(bundle.read_bytes()).decode("ascii")
        except (Refusal, OSError) as exc:
            return None, f"the batch bundle could not be made: {exc}", []
    # The nonce associates a verdict with this dispatch; it is not a secret
    # (Bash exposes its script text in -c argv). The SSH exit code must also
    # agree with the verdict, so member output alone cannot make a pass.
    nonce = secrets.token_hex(16)
    script = ("& {\n" + script_text + "\n} -Repo " + _ps_literal(cfg["repo"])
              + " -Base " + _ps_literal(plan.bundle_base) + " -Head " + _ps_literal(plan.head)
              + " -Ref " + _ps_literal(ref) + params + " -Nonce " + _ps_literal(nonce))
    # stdin carries the script (its first line) and then the bundle; the
    # command line carries only RUST_CHECK_BOOTSTRAP, since an encoded
    # command past about 8 KB is refused through Windows' ssh.exe.
    data = base64.b64encode(script.encode("utf-8")).decode("ascii") + "\n" + data
    argv = [*RUST_CHECK_SSH, "-o", "BatchMode=yes", "-o", "ConnectTimeout=20",
            "-o", "ServerAliveInterval=30", "-o", "ServerAliveCountMax=4",
            "-o", "ForwardAgent=no", "-o", "ClearAllForwardings=yes", "-o", "ForwardX11=no", cfg["ssh"],
            f"pwsh -NoProfile -NonInteractive -EncodedCommand {RUST_CHECK_BOOTSTRAP}"]
    try:
        proc = _gate_ssh(argv, data, timeout, log_path)
    except Refusal as exc:
        return None, f"on the {role}: {exc}", []
    except subprocess.TimeoutExpired:
        lines = log_path.read_text(encoding="utf-8").splitlines() if log_path and log_path.exists() else []
        return None, f"the {role} gave no verdict in {timeout} s; check its owned run before retrying", lines
    lines = [line for line in (proc.stdout + proc.stderr).splitlines() if line.strip()]
    last = lines[-1].strip() if lines else ""
    # Only the far half's own last line decides; a run cut short has none.
    tag = f"{name} {nonce}: "
    said = last.removeprefix(tag) if last.startswith(tag) else None
    exited = re.fullmatch(r"(?:cargo|pytest) exit (-?\d+)", said) if said is not None else None
    if exited and proc.returncode == int(exited.group(1)):
        return int(exited.group(1)), "", lines
    if said is not None and said.startswith("not run: "):
        return None, f"on the {role}: {said.removeprefix('not run: ')[:300]}", lines
    how = "ssh" if proc.returncode == 255 else "the far half"
    return None, f"on the {role}: {how} exit {proc.returncode}: {last[:300] or 'no output'}", lines


def _gate_ssh(argv: list[str], data: str, timeout: int, log: Path | None) -> subprocess.CompletedProcess:
    """Stream progress and lock-holder messages while feeding a possibly large bundle."""
    import threading

    lines: list[str] = []
    errors: list[str] = []
    try:
        output = log.open("w", encoding="utf-8") if log else tempfile.TemporaryFile(mode="w", encoding="utf-8")
    except OSError as exc:
        raise Refusal(f"cannot open the gate log: {exc}") from None
    try:
        proc = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
    except OSError as exc:
        output.close()
        raise Refusal(f"cannot start ssh: {exc}") from None

    def feed() -> None:
        try:
            proc.stdin.write(data)
            proc.stdin.close()
        except (OSError, ValueError):
            pass  # SSH's exit and final verdict decide whether input arrived.

    def drain() -> None:
        try:
            for line in proc.stdout:
                lines.append(line)
                output.write(line)
                output.flush()
                print(line, end="", flush=True)
        except OSError as exc:
            errors.append(str(exc))
        finally:
            output.close()
            proc.stdout.close()

    writer = threading.Thread(target=feed, daemon=True)
    reader = threading.Thread(target=drain, daemon=True)
    writer.start()
    reader.start()
    try:
        proc.wait(timeout=timeout)
    except (subprocess.TimeoutExpired, KeyboardInterrupt):
        proc.kill()
        proc.wait()
        raise
    finally:
        writer.join(timeout=5)
        reader.join(timeout=5)
    if reader.is_alive() or writer.is_alive():
        raise Refusal("ssh's streams did not close; check its owned remote run before retrying")
    if errors:
        raise Refusal(f"could not retain the gate output: {errors[0]}")
    return subprocess.CompletedProcess(argv, proc.returncode, "".join(lines), "")


def _remote_rust_check(plan: Plan, cfg: dict[str, str]) -> tuple[str, str]:
    """RUST_CHECK on the remote dev machine: the batch goes there as a git
    bundle on ssh's stdin (`<branch> ^<base>`: everything master lacks), and
    RUST_CHECK_REMOTE_SCRIPT checks it out and runs cargo."""
    role = cfg["role"]
    if RUST_CHECK_REMOTE_SCRIPT is None:
        return "not run: ops/rust-check-remote.ps1 is missing from this checkout", ""
    ref = f"refs/heads/{plan.branch}"
    if _out("rev-parse", ref) != plan.head:
        return f"not run: {plan.branch} is not at {plan.head[:12]}", ""
    with tempfile.TemporaryDirectory() as tmp:
        bundle = Path(tmp) / "batch.bundle"
        try:
            git("bundle", "create", "-q", str(bundle), ref, f"^{plan.bundle_base}")
            data = base64.b64encode(bundle.read_bytes()).decode("ascii")
        except (Refusal, OSError) as exc:
            return f"not run: the batch bundle could not be made: {exc}", ""
    # The nonce associates a verdict with this dispatch. The verdict must
    # also agree with the SSH exit code; tagged stdout alone is not a pass.
    nonce = secrets.token_hex(16)
    try:
        script = ("& {\n" + RUST_CHECK_REMOTE_SCRIPT + "\n} -Repo " + _ps_literal(cfg["repo"])
                  + " -Base " + _ps_literal(plan.bundle_base) + " -Head " + _ps_literal(plan.head)
                  + " -Ref " + _ps_literal(ref) + " -Nonce " + _ps_literal(nonce))
    except Refusal as exc:
        return f"not run: {exc}", ""
    # stdin carries the script (its first line) and then the bundle; the
    # command line carries only RUST_CHECK_BOOTSTRAP, since an encoded
    # command past about 8 KB is refused through Windows' ssh.exe.
    data = base64.b64encode(script.encode("utf-8")).decode("ascii") + "\n" + data
    # Nothing is forwarded to the machine where a member's build script runs.
    argv = [*RUST_CHECK_SSH, "-o", "BatchMode=yes", "-o", "ConnectTimeout=20",
            "-o", "ServerAliveInterval=30", "-o", "ServerAliveCountMax=4",
            "-o", "ForwardAgent=no", "-o", "ClearAllForwardings=yes", "-o", "ForwardX11=no",
            cfg["ssh"],
            f"pwsh -NoProfile -NonInteractive -EncodedCommand {RUST_CHECK_BOOTSTRAP}"]
    print(f"  running `{RUST_CHECK_COMMAND}` in {RUST_CHECK_DIR}/ on {plan.head[:12]} "
          f"on the {role} (the batch goes there as a git bundle; nothing is pushed)")
    try:
        proc = _run(argv, input=data, check=False, timeout=RUST_CHECK_REMOTE_TIMEOUT)
    except Refusal as exc:
        return f"not run: on the {role}: {exc}", ""
    except subprocess.TimeoutExpired:
        return (f"not run: the {role} gave no verdict in {RUST_CHECK_REMOTE_TIMEOUT} s", "")
    lines = [line for line in (proc.stdout + proc.stderr).splitlines() if line.strip()]
    last = lines[-1].strip() if lines else ""
    # Only the far half's own last line decides; a run cut short has none.
    tag = f"rust-check {nonce}: "
    said = last.removeprefix(tag) if last.startswith(tag) else None
    exited = re.fullmatch(r"cargo exit (-?\d+)", said) if said is not None else None
    if exited:
        cargo = [line for line in lines if not line.startswith("rust-check")]
        return _cargo_verdict(int(exited.group(1)), cargo)
    if said is not None and said.startswith("not run: "):
        return f"not run: on the {role}: {said.removeprefix('not run: ')[:300]}", ""
    last = last[:300] or "no output"
    how = "ssh" if proc.returncode == 255 else "the far half"
    return f"not run: on the {role}: {how} exit {proc.returncode}: {last}", ""


def _rust_check(plan: Plan) -> tuple[str, str]:
    """Run RUST_CHECK on the batch head when the batch changes anything
    under rust/: on the remote dev machine when rust-check.remote names one,
    else here. Returns the plan's record and cargo's errors to print, and
    records in the plan where it ran."""
    if not _touches_rust(plan.base_sha, plan.head):
        return "not needed", ""
    root = Path(_out("rev-parse", "--show-toplevel"))
    if not (root / RUST_CHECK_DIR / "Cargo.toml").is_file():
        return f"not run: the batch head has no {RUST_CHECK_DIR}/Cargo.toml", ""
    cfg, cause = _rust_check_remote()
    if cause:
        plan.rust_check_where = "unconfigured"
        return f"not run: {cause}", ""
    if cfg:
        plan.rust_check_where = cfg["role"]
        return _remote_rust_check(plan, cfg)
    if os.environ.get(RUST_CHECK_WHERE_ENV) == "local":
        plan.rust_check_where = "local"
    print(f"  running `{RUST_CHECK_COMMAND}` in {RUST_CHECK_DIR}/ on {plan.head[:12]}")
    try:
        proc = _run(list(RUST_CHECK), check=False, cwd=root / RUST_CHECK_DIR,
                    env=_rust_check_env())
    except Refusal as exc:
        return f"not run: {exc}", ""
    return _cargo_verdict(proc.returncode, proc.stderr.strip().splitlines())


def _rust_check_machine(plan: Plan) -> str:
    """The machine the plan's check ran on, as the refusals name it."""
    if plan.rust_check_where in ("", "local", "unconfigured"):
        return "this machine"
    return f"the {plan.rust_check_where}"


RUST_CHECK_OK = ("passed", "not needed")


def _rust_check_recipe() -> str:
    return f"{RUST_CHECK_COMMAND} in {RUST_CHECK_DIR}/"


def _rust_check_refusal(plan: Plan) -> str:
    """Why `open` refuses this plan's Rust compile check result."""
    again = (f"switch back with `git switch --detach {REMOTE}/{BASE}`, remove the "
             "local branch and build again")
    if not plan.rust_check:
        return (f"{plan.branch} was built before `build` ran the Rust compile check "
                f"(`{RUST_CHECK_COMMAND}`); {again}")
    # cargo's own words cannot tell the batch from the machine (a lock file
    # two members left inconsistent reads like a network failure, and a
    # linker or memory failure prints "could not compile"), so master decides.
    if plan.rust_check.startswith("failed"):
        return (f"the batch does not compile at {plan.head[:12]}: `{RUST_CHECK_COMMAND}` "
                f"in {RUST_CHECK_DIR}/ {plan.rust_check}. Run the same command on "
                f"{REMOTE}/{BASE} ({plan.base_sha[:12]}) on {_rust_check_machine(plan)}: "
                f"if it fails there too, the cause is master or {_rust_check_machine(plan)} "
                "(cargo's network, disk, linker or "
                "memory; a proxy with a password in its URL is withheld), so fix that "
                f"and {again}. Otherwise it is a red batch and nothing is fixed inside "
                "it: bisect it (docs/dev/merge-batches.md, \"Validating it\", step 3), "
                f"drop the culprit with a comment and remove its label, then {again}")
    if plan.rust_check_where == "unconfigured":
        return (f"the Rust compile check did not run at {plan.head[:12]} "
                f"({plan.rust_check.removeprefix('not run: ')}); fix {RUST_CHECK_REMOTE.name} "
                f"or {RUST_CHECK_WHERE_ENV} (docs/dev/dev-machines.md, \"Batch compile "
                f"check\"), then {again}")
    if plan.rust_check_where not in ("", "local"):
        return (f"the Rust compile check did not run at {plan.head[:12]} "
                f"({plan.rust_check.removeprefix('not run: ')}), and the batch changes "
                f"{RUST_CHECK_DIR}/; fix that on the {plan.rust_check_where} (ssh to it, "
                f"its clone, its cargo; docs/dev/dev-machines.md), then {again}. "
                f"{RUST_CHECK_WHERE_ENV}=local runs the check on this host instead, "
                "only where this host may take the load")
    return (f"the Rust compile check did not run at {plan.head[:12]} "
            f"({plan.rust_check.removeprefix('not run: ')}), and the batch changes "
            f"{RUST_CHECK_DIR}/; fix that (rustup's cargo on PATH), then {again}")


def _cell(text: str) -> str:
    """A pull request title made safe for one Markdown table cell."""
    return " ".join(text.split()).replace("|", "\\|").replace("`", "'")


def _rust_check_cell(plan: Plan) -> str:
    """The body's Rust compile check result; `open` publishes only these two
    (a failure's cargo output, with this machine's paths, never reaches it)."""
    if plan.rust_check == "passed":
        where = {"": "", "local": " on the maintainer's host"}.get(
            plan.rust_check_where, f" on the {plan.rust_check_where}")
        if plan.stacked_source and plan.stacked_source.compile_carried:
            record = plan.stacked_source
            return f"passed at `{record.head}`{where}, same tree `{record.tree}`"
        return f"passed at `{plan.head}`{where}, run by `build`"
    if plan.rust_check == "not needed":
        return (f"not needed, the batch changes nothing under `{RUST_CHECK_DIR}/` "
                "but the generated census")
    return "<run by `build`>"


# ── After a drop (docs/dev/merge-batches.md, "After a drop") ──
# The maintainer's ruling of 17 November 2026: when a batch opened and went
# red in hosted CI, and its culprit is dropped, the batch built again without
# it skips the local suite and harness (the compile check still runs) and
# merges once `test` passes on its new head, carrying the closed batch's
# passes for the jobs still running, but only when the dropped pull request
# shares no file with any remaining member or with code every test shares.
AFTER_DROP_DOC = 'docs/dev/merge-batches.md, "After a drop"'
# What the batch's own generated commit rewrites (_regenerate_census and
# _regenerate_budget): not a member's change, so not compared.
AFTER_DROP_GENERATED = (CENSUS_JSON, CI_FINGERPRINTS)
AFTER_DROP_GENERATED_PREFIXES = (f"{CI_ACCEPT}/imported-",)
# Dependency manifests and lock files, by file name.
AFTER_DROP_MANIFESTS = frozenset({"pyproject.toml", "uv.lock", "setup.py", "setup.cfg",
                                  "Cargo.toml", "Cargo.lock", "rust-toolchain.toml",
                                  "rust-toolchain", "package.json", "package-lock.json",
                                  "pnpm-lock.yaml", "yarn.lock"})
AFTER_DROP_REQUIREMENTS_RE = re.compile(r"requirements[^/]*\.txt")
# Settings a test runner, linter or build tool reads by itself, with no
# workflow naming them (`cargo nextest` reads .config/nextest.toml).
AFTER_DROP_TOOL_CONFIG = frozenset({"pytest.ini", "tox.ini", ".coveragerc", "clippy.toml",
                                    ".clippy.toml", "rustfmt.toml", ".rustfmt.toml",
                                    "deny.toml", ".python-version", ".nvmrc", ".npmrc"})
AFTER_DROP_TOOL_CONFIG_RE = re.compile(r"(tsconfig[^/]*\.json|(vite|vitest|eslint|prettier)"
                                       r"\.config\.[^/]+|\.eslintrc[^/]*|\.prettierrc[^/]*)")
# The job that must pass on the new head itself, never carried, and the job
# whose success makes a skipped one stand (both in ci.yml, workflow "CI").
AFTER_DROP_TEST = "test"
AFTER_DROP_TEST_KEY = ("check", "CI", "test")
AFTER_DROP_SCOPE_KEY = ("check", "CI", "scope")
# Never carried either on a head of only Rust and documentation: there it is
# the one job that runs the documents' tests, and a drop alone can break one
# (llms-full.txt against a guide the dropped member had regenerated it for).
AFTER_DROP_GUARDS = "guards"
AFTER_DROP_GUARDS_KEY = ("check", "CI", "guards")
# CodeQL's checks are never carried either: the analysis reads the whole
# tree, and the new head lost the dropped members' code, so the closed head's
# result says nothing about the new one (a finding a dropped member's code
# masked can appear). They are the jobs of .github/workflows/codeql.yml
# (`Analyze (<language>)`) and the result code scanning posts from their
# uploads, a check named `CodeQL` in no workflow. A status context or a job
# of another workflow with one of those names is another check.
CODE_SCANNING_WORKFLOW = "CodeQL"
CODE_SCANNING_RESULT_KEY = ("check", "", "CodeQL")
# `.format(pr=...)`: the escape names the batch to close.
CODE_SCANNING_WAIT = ("CodeQL's checks are never carried after a drop, so it must pass on "
                      "this head; code scanning posts its result after the analysis runs "
                      "finish. If it never appears, close #{pr} and build again without "
                      "--after-drop")


def _code_scanning_result(key: tuple) -> bool:
    """Is this check key (`_check_key`) code scanning's `CodeQL` result?"""
    return (key[:1] == ("check",) and len(key) == 3 and not key[1]
            and key[2] == CODE_SCANNING_RESULT_KEY[2])


def _code_scanning(key: tuple) -> bool:
    """Is this check key (`_check_key`) one of CodeQL's checks?"""
    return key[:2] == ("check", CODE_SCANNING_WORKFLOW) or _code_scanning_result(key)


def _code_scanning_red(rollup: list[dict] | None) -> list[dict]:
    """The latest `CodeQL` result code scanning posted, when it finished
    other than passing (its open alerts turned it red)."""
    return [c for c in _latest_checks(rollup)
            if _code_scanning_result(_check_key(c)) and not _unfinished(c)
            and _check_state(c) not in PASSING]


class CodeScanningRed(Refusal):
    """Every gate of the batch passed except code scanning's `CodeQL`
    result: `merge` may dismiss its open alerts when all are test code."""


# Code-scanning alerts in test code (docs/dev/merge-batches.md, "CodeQL";
# maintainer's request, 7 December 2026): `merge` dismisses a batch's open
# alerts as "used in tests" only when code scanning's result alone stands
# between an otherwise mergeable batch and its merge and every alert sits in
# test code at the batch head, as ops/codeql_test_code.py decides with
# master's (the batch base's) .github/codeql/test-only-paths.json; one alert
# anywhere else and it dismisses none.
CODE_SCANNING_REASON = "used in tests"
# GitHub answers 422 to a longer dismissed_comment (7 December 2026).
CODE_SCANNING_COMMENT_LIMIT = 280
# The alert listing is read a page at a time; a listing that fills its last
# page may be cut off, and is refused.
CODE_SCANNING_PAGE = 100
CODE_SCANNING_PAGES = 5
# How long `merge` waits for the `CodeQL` result to turn green after its
# dismissals, polling every CODE_SCANNING_POLL_SECONDS. On 7 December 2026
# it turned green on dismissal, without a rerun.
CODE_SCANNING_SETTLE_SECONDS = 300
CODE_SCANNING_POLL_SECONDS = 15
CODE_SCANNING_VIEW = "headRefName,headRefOid,baseRefName,state,isCrossRepository,statusCheckRollup"


@functools.lru_cache(maxsize=1)
def _test_code():
    # The reader beside this script: `merge` runs on the batch checkout, so it
    # is the batch's own copy, and CODE_SCANNING_DECIDERS refuses any batch
    # that changes it.
    name = "_integrate_codeql_test_code"
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name("codeql_test_code.py"))
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def _open_alerts(number: int) -> list[dict]:
    """The open code-scanning alerts on the batch's merge ref, every page;
    a listing that may be cut off refuses."""
    ref = f"refs/pull/{number}/merge"
    return _paged(f"repos/{{owner}}/{{repo}}/code-scanning/alerts?ref={ref}&state=open",
                  f"the open alerts on {ref}")


def _elsewhere(plan: Plan, alert: dict, globs: list) -> str | None:
    """Why the alert may not be dismissed because of where else it is open,
    or None. A dismissal applies on every branch, so each instance not yet
    fixed, on any ref, must be test code where it sits: in a file the
    test-only definition matches (the guard holds that on every batch that
    can reach master), or inside a #[cfg(test)] item of that file as it is
    at the instance's own commit."""
    reader = _test_code()
    ref = f"refs/pull/{plan.pr}/merge"
    here = (alert.get("most_recent_instance") or {}).get("location") or {}
    own = (here.get("path"), here.get("start_line"), here.get("end_line") or here.get("start_line"))
    seen_own = False
    # No `ref`: the listing then covers every ref (an empty `ref=` lists none).
    for inst in _paged(f"repos/{{owner}}/{{repo}}/code-scanning/alerts/{alert['number']}"
                       "/instances", f"alert #{alert['number']}'s instances"):
        if inst.get("state") == "fixed":
            continue
        loc = inst.get("location") or {}
        path, start = loc.get("path") or "", loc.get("start_line")
        end = loc.get("end_line") or start
        if inst.get("ref") == ref and (path, start, end) == own:
            seen_own = True
            continue                 # the instance already judged at the batch head
        where = f"{inst.get('ref') or 'an unknown ref'} ({path or '?'}:{start or '?'})"
        if not _safe_repo_path(path) or not isinstance(start, int) or not isinstance(end, int):
            return f"it is also open on {where}, with no readable file and line"
        if reader.matching_glob(globs, path) is not None:
            continue
        sha = inst.get("commit_sha") or ""
        text = _remote_text(path, sha) if re.fullmatch(r"[0-9a-f]{40}", sha) else None
        if text is None:
            return f"it is also open on {where}, whose file could not be read there"
        if reader.test_code_reason(globs, path, start, end, text) is None:
            return f"it is also open on {where}, which is not test code there"
    if not seen_own:
        # A listing without the instance just judged may be missing others.
        return (f"code scanning's instance listing for it does not show its instance on {ref} "
                f"at {own[0]}:{own[1]}, so it may be incomplete")
    return None


def _safe_repo_path(path: str) -> bool:
    """A repository-relative path that names one file and nothing else in a
    URL: no empty, `.` or `..` segment, and no control character."""
    return bool(path) and not re.search(r"[\x00-\x1f\x7f\\]", path) and all(
        seg not in ("", ".", "..") for seg in path.split("/"))


def _remote_text(path: str, sha: str) -> str | None:
    """A file's text at a commit GitHub holds (another ref's analysed
    commit), read as _blob_text reads a local one; None when unreadable."""
    try:
        content = gh("api", f"repos/{{owner}}/{{repo}}/contents/"
                            f"{urllib.parse.quote(path, safe='/')}?ref={sha}", "--jq", ".content")
    except Refusal:
        return None
    if not content.strip():
        return None                  # over the contents API's size limit
    try:
        return _source_text(base64.b64decode(content))
    except ValueError:
        return None


def _paged(path: str, what: str, done: str = "nothing was dismissed or merged") -> list[dict]:
    """Every row of a paginated code-scanning listing (`path` with any query
    but paging); one that fills its last page refuses. `done` says what this
    run has done so far."""
    rows: list[dict] = []
    sep = "&" if "?" in path else "?"
    for page in range(1, CODE_SCANNING_PAGES + 1):
        try:
            got = json.loads(gh("api", f"{path}{sep}per_page={CODE_SCANNING_PAGE}&page={page}")
                             or "[]")
        except (Refusal, ValueError) as exc:
            raise Refusal(f"reading code scanning's listing of {what} failed ({exc}); {done}. "
                          "Rerun `merge`") from None
        if not isinstance(got, list):
            raise Refusal(f"code scanning's listing of {what} is not a list; {done}. "
                          "Rerun `merge`")
        rows += got
        if len(got) < CODE_SCANNING_PAGE:
            return rows
    raise Refusal(f"code scanning's listing of {what} fills all {CODE_SCANNING_PAGES} pages of "
                  f"{CODE_SCANNING_PAGE}, so it may be cut off and an alert outside test code "
                  f"could be missing; {done}. Triage the alerts on GitHub (Security, Code "
                  "scanning) and rerun `merge`")


def _alert_line(alert: dict) -> str:
    loc = ((alert.get("most_recent_instance") or {}).get("location") or {})
    return (f"#{alert.get('number')} {(alert.get('rule') or {}).get('id', '?')} at "
            f"{loc.get('path', '?')}:{loc.get('start_line', '?')}")


def _dismissal_comment(rule: str, path: str, line: int, reason: str, pr: int) -> str:
    """The dismissed_comment: the rule and file first, then why and by what
    authority, within CODE_SCANNING_COMMENT_LIMIT characters. A path too
    long keeps its tail (the file name) after `...`."""
    def text(shown: str) -> str:
        return (f"{rule} in {shown}:{line} is test code, {reason}. Dismissed by "
                f"ops/integrate.py merge for batch #{pr} under the maintainer's standing "
                "permission for code-scanning alerts in test code.")
    comment = text(path)
    excess = len(comment) - CODE_SCANNING_COMMENT_LIMIT
    if excess > 0:
        keep = max(len(path.rsplit("/", 1)[-1]), len(path) - excess - 3)
        comment = text("..." + path[-keep:])
    return comment[:CODE_SCANNING_COMMENT_LIMIT]


# What decides test code: a batch changing any of these is not judged by
# them, and `merge` dismisses none of its alerts.
CODE_SCANNING_DECIDERS = (".github/codeql/test-only-paths.json", ".github/codeql/codeql-config.yml",
                          "ops/codeql_test_code.py", "tests/test_codeql_test_code.py",
                          "ops/integrate.py",
                          "ops/codeql_depinfo.py", "tests/test_codeql_depinfo.py")
# Line terminators other than LF and CRLF: a file holding one may number its
# lines differently from code scanning, so it is never test code.
_ODD_LINE_BREAKS = re.compile("\r(?!\n)|[\x0b\x0c\x1c-\x1e\x85\u2028\u2029]")


def _blob_text(rev: str, path: str) -> str | None:
    """A file's text at `rev` with LF line ends, or None when it is absent,
    not UTF-8, or holds a line break other than LF or CRLF."""
    proc = subprocess.run(["git", "cat-file", "blob", f"{rev}:{path}"], capture_output=True)
    return _source_text(proc.stdout) if proc.returncode == 0 else None


def _source_text(data: bytes) -> str | None:
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        return None
    return None if _ODD_LINE_BREAKS.search(text) else text.replace("\r\n", "\n")


def _test_alert_verdicts(plan: Plan, alerts: list[dict]) -> tuple[list, list[str]]:
    """([(alert, reason)] in test code, [alert line, why not] elsewhere),
    judged on the batch head's files with the test-only definition of the
    batch's base, which no member of the batch could have changed."""
    reader = _test_code()
    ref = f"refs/pull/{plan.pr}/merge"
    shown = _blob_text(plan.base_sha, reader.DEFINITION)
    try:
        globs = reader.load_definition(shown) if shown is not None else []
    except ValueError as exc:
        raise Refusal(f"{reader.DEFINITION} at {plan.base_sha[:12]} does not read ({exc}); "
                      "nothing was dismissed or merged. Fix it in a pull request; the maintainer "
                      "triages this batch's alerts") from None
    head_tree = _out("rev-parse", f"{plan.head}^{{tree}}")
    trees: dict[str, str] = {}
    texts: dict[str, str | None] = {}
    test, other = [], []
    for alert in alerts:
        instance = alert.get("most_recent_instance") or {}
        loc = instance.get("location") or {}
        path, start = loc.get("path") or "", loc.get("start_line")
        end = loc.get("end_line") or start
        why = None
        if (alert.get("tool") or {}).get("name") != "CodeQL":
            why = f"raised by {(alert.get('tool') or {}).get('name') or 'an unknown tool'}, not CodeQL"
        elif alert.get("state") != "open":
            why = f"its state is {alert.get('state')}, not open"
        elif instance.get("ref") != ref:
            why = f"its latest instance is on {instance.get('ref') or 'an unknown ref'}, not {ref}"
        elif not path or not isinstance(start, int) or not isinstance(end, int):
            why = "code scanning gives it no file and line"
        else:
            sha = instance.get("commit_sha") or ""
            if sha not in trees:
                trees[sha] = (gh("api", f"repos/{{owner}}/{{repo}}/git/commits/{sha}",
                                 "--jq", ".tree.sha").strip() if re.fullmatch(r"[0-9a-f]{40}", sha)
                              else "")
            if trees[sha] != head_tree:
                why = (f"it was found at {sha[:12] or 'an unknown commit'}, whose tree is not "
                       f"the batch head {plan.head[:12]}'s")
        if why is None:
            if path not in texts:
                texts[path] = _blob_text(plan.head, path)
            reason = reader.test_code_reason(globs, path, start, end, texts[path])
            if reason is None:
                why = "not in a test-only file or a #[cfg(test)] item"
            else:
                why = _elsewhere(plan, alert, globs)
                if why is None:
                    test.append((alert, reason))
                    continue
        other.append(f"{_alert_line(alert)} ({why})")
    return test, other


def _dismiss_test_alerts(plan: Plan) -> tuple[dict, list[str]]:
    """Dismiss every open alert on the batch's merge ref as used in tests
    when all of them are test code, report them on the batch, and wait for
    the `CodeQL` result to pass; the fresh pull request view and the alerts
    dismissed ("#n"). Refuses, and dismisses nothing, when any alert is
    elsewhere."""
    n = plan.pr
    ref = f"refs/pull/{n}/merge"
    changed = set(_out("diff", "--no-renames", "--name-only", plan.base_sha, plan.head).splitlines())
    deciders = sorted(changed.intersection(CODE_SCANNING_DECIDERS))
    if deciders:
        raise Refusal(f"code scanning's CodeQL result is red on #{n}, and the batch changes what "
                      "counts as test code or how `merge` judges it "
                      f"({', '.join(deciders)}), so `merge` dismisses none of "
                      "its alerts; nothing was dismissed or merged. The maintainer triages the "
                      f"open alerts on {ref}; rerun `merge` once the result is green")
    alerts = _open_alerts(n)
    if not alerts:
        raise Refusal(f"code scanning's CodeQL result is red on #{n}, but it lists no open "
                      f"alert on {ref}, so nothing says why; nothing was dismissed or merged. "
                      "Read the CodeQL check on the batch, rerun the CodeQL workflow there if "
                      "its upload failed, then rerun `merge`")
    test, other = _test_alert_verdicts(plan, alerts)
    if other:
        raise Refusal(f"code scanning's CodeQL result is red on #{n} and these open alerts on "
                      f"{ref} are not test code, or not only test code: {'; '.join(other)}. "
                      "Nothing was dismissed (all or none) or merged: fix the code, or drop the "
                      "member that brought the alert (an alert may also predate the batch), "
                      "then close the batch and build again; only the maintainer dismisses an "
                      "alert outside test code")
    comments = {}
    for alert, reason in test:
        loc = alert["most_recent_instance"]["location"]
        comment = _dismissal_comment((alert.get("rule") or {}).get("id") or "an alert",
                                     loc["path"], loc["start_line"], reason, n)
        assert len(comment) <= CODE_SCANNING_COMMENT_LIMIT
        comments[alert["number"]] = comment
    # No earlier dismissal as used in tests, and none of these, may have a
    # copy of its line outside test code (#2201), so `merge` never dismisses
    # and then refuses; judged before the gates' last read below, so the
    # calls it makes do not come between that read and the first dismissal.
    _refuse_outlived_test_dismissals(plan, [a for a, _ in test])
    # Every gate once more just before the first dismissal: a push, a rerun
    # or a red check since the first read stops it here, with nothing done.
    view = json.loads(gh("pr", "view", str(n), "--json", CODE_SCANNING_VIEW))
    try:
        _refuse_unmergeable(plan, view, defer_scanning=True)
    except CodeScanningRed:
        pass
    else:
        return view, []              # the result turned green meanwhile
    # And the alerts: one raised, or an instance found on another ref, since
    # they were judged stops it too.
    again, other = _test_alert_verdicts(plan, _open_alerts(n))
    if other or sorted(a["number"] for a, _ in again) != sorted(a["number"] for a, _ in test):
        raise Refusal(f"the open code-scanning alerts on {ref} changed while `merge` judged them"
                      f"{': ' + '; '.join(other) if other else ''}. Nothing was dismissed or "
                      "merged; rerun `merge`")
    done: list[str] = []

    def report(failure: str | None = None) -> None:
        lines = [f"`ops/integrate.py merge` dismissed {len(done)} code-scanning "
                 f"alert{'s' if len(done) != 1 else ''} on `{ref}` as \"{CODE_SCANNING_REASON}\", "
                 "every one of them in test code at the batch head "
                 f"{plan.head[:12]}, under the maintainer's standing permission "
                 "(docs/dev/merge-batches.md, \"CodeQL\"):", *done]
        if failure:
            lines.append(f"It stopped there: {failure}")
        text = "\n".join(lines)
        print(text)
        gh("pr", "comment", str(n), "--body-file", "-", input=text + "\n")

    dismissed: list[str] = []
    commented = False
    try:
        for alert, reason in test:
            number = alert["number"]
            try:
                gh("api", "--method", "PATCH",
                   f"repos/{{owner}}/{{repo}}/code-scanning/alerts/{number}",
                   "-f", "state=dismissed", "-f", f"dismissed_reason={CODE_SCANNING_REASON}",
                   "-f", f"dismissed_comment={comments[number]}")
            except Refusal as exc:
                if done:
                    report(f"dismissing #{number} failed ({exc})")
                    commented = True
                raise Refusal(f"{exc}\nDismissing #{number} failed after {len(done)} other "
                              "dismissal(s); nothing was merged. Rerun `merge`: it lists the "
                              "alerts still open and judges them again") from None
            done.append(f"- {_alert_line(alert)}: {reason}")
            dismissed.append(f"#{number}")
        report()
        commented = True
        deadline = _clock() + CODE_SCANNING_SETTLE_SECONDS
        while True:
            view = json.loads(gh("pr", "view", str(n), "--json", CODE_SCANNING_VIEW))
            rollup = view.get("statusCheckRollup")
            result = [c for c in _latest_checks(rollup) if _code_scanning_result(_check_key(c))]
            if result and not _unfinished(result[0]) and _check_state(result[0]) in PASSING:
                return view, dismissed
            if _clock() >= deadline:
                raise Refusal(f"{len(done)} test-code alert(s) on {ref} were dismissed, but code "
                              f"scanning's CodeQL result on #{n} is still "
                              f"{(_check_state(result[0]) if result else 'missing').lower() or 'running'} "
                              f"after {CODE_SCANNING_SETTLE_SECONDS} s; nothing was merged. Rerun "
                              "the CodeQL workflow on the batch (`gh run rerun <its run id>`), and "
                              "rerun `merge` once its result is green")
            _sleep(CODE_SCANNING_POLL_SECONDS)
    except Exception as exc:
        # Every exit after the first dismissal names what was dismissed.
        if not dismissed:
            raise
        raise _named_dismissals(exc, n, dismissed, commented) from (
            None if isinstance(exc, Refusal) else exc)


def _named_dismissals(exc: Exception, n: int, dismissed: list[str], commented: bool) -> Refusal:
    """`exc`, raised after this run dismissed `dismissed` ("#n"), as a
    refusal that names them."""
    cause = str(exc) if isinstance(exc, Refusal) else f"{type(exc).__name__}: {exc}"
    listed = (f"listed in its comment on #{n}" if commented else
              f"no comment on #{n} lists them; each alert's own dismissal comment says why")
    return Refusal(f"{cause}\nBefore this refusal, this run dismissed {', '.join(dismissed)} on "
                   f"refs/pull/{n}/merge as \"{CODE_SCANNING_REASON}\" ({listed}); they stay "
                   "dismissed")


# Dismissals that outlive their test code (issue #2201; docs/dev/merge-batches.md,
# "CodeQL"). Code scanning keeps an alert's dismissal and ties the alert to
# its rule, file and a hash of its line's text, not to the #[cfg(test)] around
# it, so a change that moves a dismissed test line into production code stays
# dismissed. Before it merges a batch, `merge` takes every alert dismissed as
# "used in tests" that code scanning lists on master or on the batch's merge
# ref, whoever dismissed it, and requires each copy of its line at the batch
# head, in its own file and in every file the batch adds or changes, to be
# test code.
#
# A batch's own analysis cannot be relied on to show the alert: on a pull
# request CodeQL reports only results whose flow touches the diff (measured
# 7 December 2026: 0 Rust results on most batch merge refs, against 18-25 on
# master), so removing a `#[cfg(test)]` line, or renaming the file, can leave
# the alert unreported there. The line is therefore found again by the text
# code scanning hashes (CODE_SCANNING_WINDOW) from every location it last saw
# it: on master, whose analyses must have caught up with the batch's base, and
# on the batch's merge ref. The open alerts `merge` is about to dismiss are
# judged the same way first, so it never dismisses and then refuses on them.
#
# The check refuses what it does not recognise: a row or reason it does not
# know, a definition, file or line it cannot read, and a listing that may be
# cut off.
#
# The analyses .github/workflows/codeql.yml runs, by category; a batch's merge
# ref and master must each hold every one.
CODE_SCANNING_CATEGORIES = ("/language:actions", "/language:javascript-typescript",
                            "/language:python", "/language:rust")
# Analyses are read from one page of this many, newest first: master's newest
# of each category, and every one of a batch's merge ref (four a CodeQL run),
# which may not fill it.
CODE_SCANNING_ANALYSES = 100
MASTER_REF = f"refs/heads/{BASE}"
# Every reason code scanning gives a dismissal; a row with any other refuses.
CODE_SCANNING_DISMISSAL_REASONS = ("false positive", "won't fix", CODE_SCANNING_REASON)


class _GitHubReadFailed(Exception):
    """A read from GitHub failed, which a rerun may get past."""


def _sentence(clause: str) -> str:
    return clause[:1].upper() + clause[1:]


def _commit_tree(sha: str, trees: dict[str, str]) -> str:
    """The tree of a commit code scanning analysed: the local object's, else
    GitHub's (a merge ref's commit is not fetched); "" for a malformed sha."""
    if sha not in trees:
        if _local_commit(sha):
            trees[sha] = _out("rev-parse", f"{sha}^{{tree}}")
        elif re.fullmatch(r"[0-9a-f]{40}", sha):
            trees[sha] = gh("api", f"repos/{{owner}}/{{repo}}/git/commits/{sha}",
                            "--jq", ".tree.sha").strip()
        else:
            trees[sha] = ""
    return trees[sha]


def _analyses_of(ref: str, what: str, done: str) -> list:
    """One page of code scanning's analyses of `ref`, newest first."""
    try:
        return json.loads(gh("api", f"repos/{{owner}}/{{repo}}/code-scanning/analyses?ref={ref}"
                                    f"&per_page={CODE_SCANNING_ANALYSES}&page=1") or "[]")
    except (Refusal, ValueError) as exc:
        raise Refusal(f"reading code scanning's analyses of {what} failed ({exc}); {done}. "
                      "Rerun `merge`") from None


def _newest_analyses(rows: list, what: str, done: str) -> dict[str, dict]:
    """The newest analysis of each category in CODE_SCANNING_CATEGORIES among
    `rows`; refuses when one is missing or failed, or a row is not one."""
    if not isinstance(rows, list):
        raise Refusal(f"code scanning's listing of {what} is not a list; {done}. Rerun `merge`")
    newest: dict[str, dict] = {}
    for row in rows:
        category = row.get("category") if isinstance(row, dict) else None
        if not isinstance(row, dict) or (category in CODE_SCANNING_CATEGORIES and not (
                isinstance(row.get("created_at"), str)
                and isinstance(row.get("commit_sha"), str))):
            raise Refusal(f"code scanning's listing of {what} holds a row `merge` does not "
                          f"recognise as an analysis ({str(row)[:120]}); {done}. Rerun `merge`")
        if category in CODE_SCANNING_CATEGORIES and (
                category not in newest or row["created_at"] > newest[category]["created_at"]):
            newest[category] = row
    missing = [c for c in CODE_SCANNING_CATEGORIES if c not in newest]
    failed = [c for c, row in newest.items() if row.get("error")]
    if missing or failed:
        raise Refusal(f"code scanning holds no finished analysis of {what} for "
                      f"{', '.join(missing + failed)}, so `merge` cannot tell whether an alert "
                      f"dismissed as \"{CODE_SCANNING_REASON}\" has left test code; {done}. Wait "
                      "for the CodeQL workflow there to finish, or rerun it, then rerun `merge`")
    return newest


def _refuse_unanalysed(plan: Plan, trees: dict[str, str], done: str) -> None:
    """Refuse unless code scanning analysed the batch head's tree on its merge
    ref, and master's analyses have caught up with the batch's base (only
    Markdown, which no analysis reads, may separate them), for every
    category: the two listings `merge` reads are then current."""
    ref = f"refs/pull/{plan.pr}/merge"
    head_tree = _out("rev-parse", f"{plan.head}^{{tree}}")
    rows = _analyses_of(ref, f"#{plan.pr}'s merge ref {ref}", done)
    if isinstance(rows, list) and len(rows) >= CODE_SCANNING_ANALYSES:
        raise Refusal(f"code scanning lists {len(rows)} or more analyses of {ref}, so the "
                      f"listing may be cut off; {done}. Close the batch and build again")
    batch = _newest_analyses(rows, f"#{plan.pr}'s merge ref {ref}", done)
    stale = []
    for category, row in sorted(batch.items()):
        sha = row.get("commit_sha") or ""
        try:
            tree = _commit_tree(sha, trees)
        except Refusal as exc:
            raise Refusal(f"code scanning's newest analysis of {ref} for {category} is of "
                          f"{sha[:12]}, which GitHub did not return ({exc}), so `merge` cannot "
                          f"tell whether it is of the batch head; {done}. Rerun `merge`; if it "
                          f"fails the same way, rerun the CodeQL workflow on #{plan.pr} first"
                          ) from None
        if tree != head_tree:
            stale.append(category)
    if stale:
        raise Refusal(f"code scanning's newest analysis of {ref} for {', '.join(stale)} is not "
                      f"of the batch head {plan.head[:12]}'s tree, so `merge` cannot tell "
                      f"whether an alert dismissed as \"{CODE_SCANNING_REASON}\" has left test "
                      f"code there; {done}. Rerun the CodeQL workflow on #{plan.pr}, then rerun "
                      "`merge` once its result is in")
    master = _newest_analyses(
        _analyses_of(MASTER_REF, MASTER_REF, done),
        f"{MASTER_REF} among its newest {CODE_SCANNING_ANALYSES}", done)
    for category, row in sorted(master.items()):
        sha = row.get("commit_sha") or ""
        known = _local_commit(sha)
        if known and _is_ancestor(plan.base_sha, sha):
            continue                 # master was analysed at or past the base
        # NUL-separated and unquoted, so a non-ASCII name still ends in .md.
        between = (git("-c", "core.quotePath=false", "diff", "--no-renames", "--name-only",
                       "-z", sha, plan.base_sha).stdout.split("\0")
                   if known and _is_ancestor(sha, plan.base_sha) else None)
        if between is None or any(p and not p.endswith(".md") for p in between):
            raise Refusal(f"code scanning's newest analysis of {BASE} for {category} is of "
                          f"{sha[:12] or 'an unknown commit'}, which code since then separates "
                          f"from the batch's base {plan.base_sha[:12]}, so an alert a batch "
                          f"merged since may be missing from master's listing; {done}. Wait for "
                          f"the CodeQL workflow on {BASE} to finish (rerun it if it failed; "
                          f"`git fetch` if {sha[:12]} is not here), then rerun `merge`")


# How code scanning finds a result's line again (codeql-action v4,
# src/fingerprints.ts, read 8 December 2026): a line's hash covers the next
# 100 UTF-16 code units of the file from the line's start, skipping spaces and
# tabs, keeping line feeds (a CR, or a CR LF pair, counts as one), then an end
# marker and padding; an alert follows the result whose line hash matches.
# The window here is 100 UTF-8 bytes, never more characters than code
# scanning's, so every pair of lines it hashes alike is alike here too: this
# finds a superset of its copies, which can only refuse more, never miss one.
# That hash also counts earlier equal hashes in the file, which is left out
# here, so every equal window is a copy.
CODE_SCANNING_WINDOW = 100


def _byte_windows(data: bytes) -> list[bytes | None]:
    """Each line's hashed window (index 0 is line 1); None for a last line
    of only spaces and tabs with no line feed, which the hash numbers not."""
    parts = data.replace(b"\r\n", b"\n").replace(b"\r", b"\n").split(b"\n")
    starts, pieces, size = [], [], 0
    for i, part in enumerate(parts):
        kept = part.replace(b" ", b"").replace(b"\t", b"") + (b"\n" if i < len(parts) - 1 else b"")
        starts.append(size if kept else None)
        pieces.append(kept)
        size += len(kept)
    stream = b"".join(pieces) + b"\0" * CODE_SCANNING_WINDOW
    return [None if at is None else stream[at:at + CODE_SCANNING_WINDOW] for at in starts]


def _blob_bytes(rev: str, path: str) -> bytes | None:
    """A file's bytes at `rev`, or None when no blob is there."""
    proc = subprocess.run(["git", "cat-file", "blob", f"{rev}:{path}"], capture_output=True)
    return proc.stdout if proc.returncode == 0 else None


def _local_commit(sha: str) -> bool:
    return bool(re.fullmatch(r"[0-9a-f]{40}", sha)) and git(
        "cat-file", "-e", f"{sha}^{{commit}}", check=False).returncode == 0


def _commit_bytes(plan: Plan, path: str, sha: str, head_tree: str,
                  trees: dict[str, str]) -> bytes | None:
    """A file's bytes at a commit code scanning analysed: the local object,
    else the batch head's when that commit has its tree, else GitHub's copy;
    None when it holds no such file or GitHub serves no content. Raises
    _GitHubReadFailed when GitHub does not answer."""
    if _local_commit(sha):
        return _blob_bytes(sha, path)
    try:
        tree = _commit_tree(sha, trees)
    except Refusal as exc:
        raise _GitHubReadFailed(f"GitHub did not return commit {sha[:12]} ({exc})") from None
    if tree == head_tree:
        return _blob_bytes(plan.head, path)
    try:
        content = gh("api", f"repos/{{owner}}/{{repo}}/contents/"
                            f"{urllib.parse.quote(path, safe='/')}?ref={sha}", "--jq", ".content")
    except Refusal as exc:
        raise _GitHubReadFailed(f"GitHub did not return {path} at {sha[:12]} ({exc})") from None
    if not content.strip():
        return None                  # over the contents API's size limit
    try:
        return base64.b64decode(content)
    except ValueError:
        return None


def _recheck_definitions(plan: Plan, reader, done: str) -> list:
    """The test-only definition at the batch's base and at its head; a base
    without one (the batch that brings it) is judged by the head's alone.
    Refuses a definition that is there but does not read."""
    definitions = []
    for rev in dict.fromkeys((plan.base_sha, plan.head)):
        if git("cat-file", "-e", f"{rev}:{reader.DEFINITION}", check=False).returncode != 0:
            if rev == plan.head:
                definitions.append([])   # no file is test-only by its globs
            continue
        shown = _blob_text(rev, reader.DEFINITION)
        try:
            if shown is None:
                raise ValueError("it is not UTF-8 text with LF or CRLF line ends")
            definitions.append(reader.load_definition(shown))
        except ValueError as exc:
            raise Refusal(f"{reader.DEFINITION} at {rev[:12]} does not read ({exc}), so `merge` "
                          f"cannot tell which files are test-only; {done}. Fix it in a pull "
                          "request, then rerun `merge`") from None
    return definitions


def _batch_files(plan: Plan, done: str) -> list[str]:
    """Every file at the batch head that differs from the base: added,
    changed, or the new path of a rename (listed without rename detection,
    so every rename is an added file whatever its similarity)."""
    proc = git("-c", "core.quotePath=false", "diff", "--no-renames", "--name-only",
               "--diff-filter=d", "-z", plan.base_sha, plan.head, check=False)
    if proc.returncode != 0:
        raise Refusal(f"`git diff` could not list the files #{plan.pr} adds or changes "
                      f"({proc.stderr.strip()}), so `merge` cannot search them for dismissed "
                      f"lines; {done}. Fetch {plan.base_sha[:12]} and {plan.head[:12]} into "
                      "the batch checkout, then rerun `merge`")
    return [p for p in proc.stdout.split("\0") if p]


def _dismissed_rows(where: str, done: str) -> list[dict]:
    """The alerts code scanning lists as dismissed as used in tests on
    `where`; refuses a row or reason it does not recognise."""
    rows = []
    for row in _paged(f"repos/{{owner}}/{{repo}}/code-scanning/alerts?ref={where}&state=dismissed",
                      f"the dismissed alerts on {where}", done):
        reason = row.get("dismissed_reason") if isinstance(row, dict) else None
        if not isinstance(row, dict) or row.get("state") != "dismissed" \
                or reason not in CODE_SCANNING_DISMISSAL_REASONS:
            raise Refusal(f"code scanning's listing of the dismissed alerts on {where} holds a "
                          f"row `merge` does not recognise ({str(row)[:160]}), so it cannot tell "
                          f"whether that alert was dismissed as \"{CODE_SCANNING_REASON}\"; "
                          f"{done}. Rerun `merge`; if it refuses the same row again, teach "
                          "`ops/integrate.py` that state or reason "
                          "(CODE_SCANNING_DISMISSAL_REASONS) in a pull request")
        if reason == CODE_SCANNING_REASON:
            rows.append(row)
    return rows


def _outlived_test_dismissals(plan: Plan, proposed: list[dict] = (),
                              done: str = "nothing was dismissed or merged"
                              ) -> tuple[list[str], str]:
    """The alerts dismissed as "used in tests", and the `proposed` open ones
    `merge` is about to dismiss, whose line, wherever code scanning last saw
    it (on master or on the batch's merge ref), has a copy at the batch head
    that is not test code or cannot be judged, one line each; and how many
    of them are there because a read from GitHub failed: "none", "some" or
    "all"."""
    reader = _test_code()
    ref = f"refs/pull/{plan.pr}/merge"
    trees: dict[str, str] = {}
    _refuse_unanalysed(plan, trees, done)
    definitions = _recheck_definitions(plan, reader, done)
    changed = _batch_files(plan, done)
    head_tree = _out("rev-parse", f"{plan.head}^{{tree}}")
    rows = [(ref, alert) for alert in proposed]
    for where in (MASTER_REF, ref):
        rows += [(where, row) for row in _dismissed_rows(where, done)]
    olds: dict[tuple[str, str], bytes | None | _GitHubReadFailed] = {}
    heads: dict[str, tuple | None] = {}

    def test_only(path: str) -> bool:
        return all(reader.matching_glob(globs, path) is not None for globs in definitions)

    def head_copies(path: str) -> tuple | None:
        """(text or None, {window: [line]}, lines) of `path` at the head;
        None when it is not there; ("unreadable",) when it is but no blob."""
        if path not in heads:
            if git("cat-file", "-e", f"{plan.head}:{path}", check=False).returncode != 0:
                heads[path] = None
            elif (data := _blob_bytes(plan.head, path)) is None:
                heads[path] = ("unreadable",)
            else:
                index: dict[bytes, list[int]] = {}
                windows = _byte_windows(data)
                for i, window in enumerate(windows):
                    if window is not None:
                        index.setdefault(window, []).append(i + 1)
                heads[path] = (_source_text(data), index, len(windows))
        return heads[path]

    found: dict[object, list[str]] = {}
    judged = unread = False          # an alert found for another reason; for a failed read
    for where, alert in rows:
        # Any field of another shape is not recognised: the row refuses.
        number = alert.get("number")
        instance = alert.get("most_recent_instance")
        instance = instance if isinstance(instance, dict) else {}
        loc = instance.get("location")
        loc = loc if isinstance(loc, dict) else {}
        path, start = loc.get("path"), loc.get("start_line")
        end = loc.get("end_line") or start
        sha = instance.get("commit_sha")
        seen = f"{path or '?'}:{start or '?'} on {where}"
        why, read_failed = None, False
        if type(number) is not int or not isinstance(path, str) or not _safe_repo_path(path) \
                or type(start) is not int or type(end) is not int or not 1 <= start <= end \
                or not isinstance(sha, str) or not re.fullmatch(r"[0-9a-f]{40}", sha):
            why = f"code scanning gives no readable number, file, line and commit for it ({seen})"
        elif not (searched := [p for p in dict.fromkeys((path, *changed)) if not test_only(p)]):
            pass                     # every file it could be in is test-only
        else:
            key = (path, sha)
            if key not in olds:
                try:
                    olds[key] = _commit_bytes(plan, path, sha, head_tree, trees)
                except _GitHubReadFailed as exc:
                    olds[key] = exc
            old = olds[key]
            windows = _byte_windows(old) if isinstance(old, bytes) else []
            wanted = windows[start - 1] if end <= len(windows) else None
            if isinstance(old, _GitHubReadFailed):
                read_failed = True
                why = f"reading its line where code scanning saw it ({seen}) failed: {old}"
            elif wanted is None:
                why = f"its line could not be read where code scanning saw it ({seen})"
            elif _source_text(old) is None:
                # A source file an alert sat in reads as text; one that does
                # not is not recognised, though its window could be hashed.
                why = (f"its file where code scanning saw it ({seen}) is not UTF-8, or holds "
                       "a line break other than LF or CRLF")
            for name in searched if why is None else ():
                copies = head_copies(name)
                if copies is None:
                    continue             # gone at the head: no copy there
                if copies == ("unreadable",):
                    why = f"{name} at the batch head could not be read (seen at {seen})"
                    break
                text, index, lines = copies
                for first in index.get(wanted, []):
                    last = first + end - start
                    at = (f"seen at {seen}, its line is at {name}:{first} at the batch head "
                          f"{plan.head[:12]}")
                    if last > lines:
                        why = f"{at}, and the alert's lines run past the end of that file"
                    elif text is None:
                        why = (f"{at}, which cannot be judged: {name} is not UTF-8, or holds a "
                               "line break other than LF or CRLF")
                    elif not all(reader.test_code_reason(globs, name, first, last, text)
                                 for globs in definitions):
                        unchanged = name == path and (
                            git("cat-file", "-e", f"{plan.base_sha}:{path}",
                                check=False).returncode == 0
                            and _out("rev-parse", f"{plan.base_sha}:{path}")
                            == _out("rev-parse", f"{plan.head}:{path}"))
                        why = (f"{at}, which is not test code"
                               + ("; the batch leaves that file unchanged, so it was not "
                                  "test code before either" if unchanged else ""))
                    if why:
                        break
                if why:
                    break
        if why:
            judged, unread = judged or not read_failed, unread or read_failed
            rule = alert.get("rule")
            rule = (rule.get("id") if isinstance(rule, dict) else None) or "?"
            found.setdefault(number, []).append(f"#{number} {rule} ({why})")
    lines = [line for lines in found.values() for line in dict.fromkeys(lines)]
    return lines, ("none" if not unread else "some" if judged else "all")


def _refuse_outlived_test_dismissals(plan: Plan, proposed: list[dict] = (),
                                     done: str = "nothing was dismissed or merged") -> None:
    """Refuse, changing no alert, while any dismissal as "used in tests" (or
    one `merge` proposes) has a line at the batch head that is not test code
    or cannot be judged (_outlived_test_dismissals). `done` says what this
    run has done so far."""
    found, unread = _outlived_test_dismissals(plan, proposed, done)
    if not found:
        return
    triage = ("a real finding is fixed, or the member that moved it dropped (a dismissed one "
              "reopened first); one that is still not a concern is reopened and dismissed "
              f"again under a reason other than \"{CODE_SCANNING_REASON}\"")
    text = (f"these alerts, dismissed as \"{CODE_SCANNING_REASON}\" or about to be, have a line "
            f"at #{plan.pr}'s head that is not test code, or that cannot be judged: "
            f"{'; '.join(found)}. {_sentence(done)}.")
    if unread == "all":
        text += (" A read from GitHub failed for each, which a rerun may get past: rerun "
                 "`merge`. If it fails the same way again, GitHub no longer serves that file, "
                 "and the maintainer triages the alert on GitHub (Security, Code scanning): "
                 f"{triage}")
    else:
        text += (" The maintainer triages each on GitHub (Security, Code scanning): "
                 f"{triage}. Then rerun `merge`"
                 + ("; where a read from GitHub failed, a rerun may get past it"
                    if unread == "some" else ""))
    raise Refusal(text)


def _after_drop_generated(path: str) -> bool:
    return path in AFTER_DROP_GENERATED or path.startswith(AFTER_DROP_GENERATED_PREFIXES)


def _after_drop_shared(path: str) -> bool:
    """Code or data every test, build or job shares, so a change to it can
    break what a remaining member's passing runs never saw."""
    name = path.rsplit("/", 1)[-1]
    return (
        (path.startswith("tests/") and not re.fullmatch(r"tests/test_[^/]*\.py", path))
        or name == "conftest.py"
        or (path.startswith("rust/") and path.endswith(".py") and not name.startswith("test_"))
        # A Rust crate's tests/<folder>/ holds modules its test binaries
        # share (tests/common/mod.rs); a top-level tests/*.rs is one binary.
        or (path.startswith("rust/") and "/tests/" in path
            and "/" in path.split("/tests/", 1)[1])
        or path.startswith(".github/")
        or "/.cargo/" in f"/{path}" or "/.config/" in f"/{path}"
        or name in AFTER_DROP_TOOL_CONFIG or bool(AFTER_DROP_TOOL_CONFIG_RE.fullmatch(name))
        or path == "ops/integrate.py"
        or name in AFTER_DROP_MANIFESTS
        or bool(AFTER_DROP_REQUIREMENTS_RE.fullmatch(name))
        or (path.startswith("rust/ci/") and path.endswith(".json")))


def _after_drop_workflow_text(rev: str) -> str:
    """Every string value of every workflow file at `rev`, joined: a path a
    workflow names in a step, an input or a filter (a CI script, a
    Dockerfile) is an input of the jobs that run it. Comments are not
    values, so a path a comment mentions does not count. A file that does
    not parse counts whole."""
    names = _out("ls-tree", "-r", "--name-only", rev, "--", ".github/workflows").splitlines()
    texts = []

    def strings(value) -> None:
        if isinstance(value, str):
            texts.append(value)
        elif isinstance(value, dict):
            for k, v in value.items():
                strings(k)
                strings(v)
        elif isinstance(value, list):
            for v in value:
                strings(v)

    for name in names:
        raw = git("show", f"{rev}:{name}", check=False).stdout
        try:
            strings(_yaml().safe_load(raw))
        except Exception:        # unparseable, or no YAML module: the whole text
            texts.append(raw)
    return "\n".join(texts)


def _after_drop_rust_module(path: str, rev: str) -> bool:
    """A top-level Rust test file another test binary of its crate compiles
    in with `mod name;` (tests/auth_fixture.rs): shared, though it sits
    where a test binary of its own would."""
    folder, _, name = path.rpartition("/")
    if not (path.startswith("rust/") and folder.endswith("/tests") and name.endswith(".rs")):
        return False
    declares = re.compile(rf"^\s*(pub(\([^)]*\))?\s+)?mod\s+{re.escape(name[:-3])}\s*;", re.M)
    for other in _out("ls-tree", "--name-only", rev, "--", f"{folder}/").splitlines():
        if other != path and other.endswith(".rs") and declares.search(
                git("show", f"{rev}:{other}", check=False).stdout):
            return True
    return False


def _after_drop_imported(path: str, rev: str) -> bool:
    """A test module another Python file imports (a shared fixture such as
    `from .test_seed import throwaway_pg`): shared, though test-named."""
    if path.endswith(".rs"):
        return _after_drop_rust_module(path, rev)
    name = path.rsplit("/", 1)[-1]
    if not (name.startswith("test_") and name.endswith(".py")):
        return False
    stem = name[:-3]
    name_re = re.escape(stem)
    importing = re.compile(
        rf"^\s*(from\s+[\w.]*\b{name_re}\s+import\b"          # from pkg.test_x import a
        rf"|import\s+([\w.]*\.)?{name_re}\b"                     # import pkg.test_x
        rf"|from\s+[\w.]+\s+import\s+(\([^)]*|[^\n]*)\b{name_re}\b)",  # from pkg import test_x
        re.M)
    # Candidates by plain text, then the import itself (git grep's regex
    # dialect differs between builds).
    hits = git("grep", "-l", "-F", stem, rev, "--", "*.py", check=False).stdout.splitlines()
    for hit in hits:
        other = hit.split(":", 1)[-1]
        if other == path:
            continue
        text = git("show", f"{rev}:{other}", check=False).stdout
        if importing.search(text):
            return True
    return False


def _after_drop_rebuilds(number: int) -> list[int]:
    """The pull requests of batches this checkout built `--after-drop number`
    and opened: a later rebuild's checks supersede the closed batch's."""
    root = Plan.path(f"{PREFIX}x").parent
    found = []
    for path in sorted(root.glob("*.json")) if root.is_dir() else []:
        try:
            raw = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        if (raw.get("after_drop") or {}).get("batch") == number and raw.get("pr"):
            found.append(raw["pr"])
    return sorted(found, reverse=True)


def _after_drop_closed(number: int, base_sha: str) -> Plan:
    """The closed batch `build --after-drop <number>` repeats: its plan, here,
    checked against GitHub. Refuses, naming the condition, otherwise."""
    why = f"`build --after-drop {number}` refused ({AFTER_DROP_DOC})"
    view = json.loads(gh("pr", "view", str(number), "--json",
                         "state,headRefName,headRefOid,baseRefName,isCrossRepository"))
    state, branch = view.get("state"), view.get("headRefName", "")
    if state != "CLOSED":
        fix = ("close it first, once its hosted CI went red" if state == "OPEN" else
               "nothing to repeat: build the next batch as usual")
        raise Refusal(f"{why}: #{number} is {str(state).lower()}, not closed unmerged; {fix}")
    if (not BATCH_RE.match(branch) or view.get("baseRefName") != BASE
            or view.get("isCrossRepository")):
        raise Refusal(f"{why}: #{number} comes from {branch or 'an unknown branch'} into "
                      f"{view.get('baseRefName')}, not an {PREFIX} batch into {BASE}; "
                      "name the batch pull request that went red")
    old = Plan.load(branch)
    if old is None:
        raise Refusal(f"{why}: this checkout holds no plan for {branch}; run it in the "
                      f"checkout that built and opened #{number}, which kept its plan. A "
                      "batch that went red before it opened has no hosted results to "
                      "carry: build it again the ordinary way")
    if old.pr != number or old.head != view.get("headRefOid"):
        raise Refusal(f"{why}: the plan for {branch} records #{old.pr or '?'} at "
                      f"{old.head[:12] or '?'}, but #{number} is at "
                      f"{str(view.get('headRefOid'))[:12]}; its hosted results are not the "
                      "plan's head's. Build it again the ordinary way")
    later = _after_drop_rebuilds(number)
    if later:
        raise Refusal(f"{why}: #{number} was already built again after a drop and opened "
                      f"as #{later[0]}, whose own hosted results are newer; name #{later[0]} "
                      f"(`build --after-drop {later[0]}`) once it is closed, so its checks "
                      "are the ones carried")
    if old.base_sha != base_sha:
        raise Refusal(f"{why}: {REMOTE}/{BASE} is {base_sha[:12]}, not the closed batch's "
                      f"base {old.base_sha[:12]}, so its hosted results tested another "
                      "master. Build it again the ordinary way")
    return old


def _after_drop_record(plan: Plan, old: Plan) -> dict:
    """The conditions on the batch `build` just merged, checked against the
    closed batch `old`; the record `open` and `merge` rely on and print."""
    why = f"`build --after-drop {old.pr}` refused ({AFTER_DROP_DOC})"
    again = f"{why}; nothing was kept, so build it again the ordinary way"
    if plan.dropped:
        raise Refusal(f"{again}: this build itself left out "
                      + ", ".join(f"#{d.member.number} ({d.reason})" for d in plan.dropped))
    before = {m.number: m for m in old.merged}
    now = {m.number: m for m in plan.merged}
    joined = sorted(set(now) - set(before))
    if joined:
        raise Refusal(f"{again}: " + ", ".join(f"#{n}" for n in joined)
                      + f" joined since #{old.pr}, whose hosted results never saw "
                      + ("it" if len(joined) == 1 else "them"))
    gone = sorted(set(before) - set(now))
    if not gone:
        raise Refusal(f"{again}: every member of #{old.pr} is in it again, so nothing was "
                      f"dropped; drop the culprit first (its `{plan.label}` label removed)")
    moved = [n for n in sorted(now) if now[n].sha != before[n].sha]
    if moved:
        raise Refusal(f"{again}: " + ", ".join(
            f"#{n} moved from {before[n].sha[:12]} to {now[n].sha[:12]}" for n in moved)
            + f" since #{old.pr}, whose hosted results tested the old head")
    files = {}
    for n in [*gone, *sorted(now)]:
        sha = before[n].sha
        if git("cat-file", "-e", f"{sha}^{{commit}}", check=False).returncode != 0:
            raise Refusal(f"{again}: #{n}'s head {sha[:12]} from #{old.pr} is not in this "
                          "checkout, so its files cannot be compared")
        files[n] = sorted(p for p in _changed(sha, plan.base_sha) if not _after_drop_generated(p))
    # The carried jobs ran on the closed head's tree: the new head may differ
    # from it only by the dropped members' files and the generated metadata.
    dropped_files = {p for n in gone for p in files[n]}
    if git("cat-file", "-e", f"{old.head}^{{commit}}", check=False).returncode != 0:
        raise Refusal(f"{again}: the closed batch's head {old.head[:12]} is not in this "
                      "checkout, so the two heads cannot be compared")
    other = sorted(p for p in _out("diff", "--name-only", "--no-renames", old.head,
                                   plan.head).splitlines()
                   if p not in dropped_files and not _after_drop_generated(p))
    if other:
        raise Refusal(f"{again}: the new head differs from #{old.pr}'s head "
                      f"{old.head[:12]} in " + ", ".join(other[:8])
                      + (", ..." if len(other) > 8 else "")
                      + ", beyond the dropped members' files and the generated metadata")
    workflows = _after_drop_workflow_text(old.head)
    for n in gone:
        shared = [p for p in files[n]
                  if _after_drop_shared(p) or p in workflows or _after_drop_imported(p, old.head)]
        if shared:
            raise Refusal(f"{again}: dropped #{n} changes code every test or job shares ("
                          + ", ".join(shared[:8]) + (", ..." if len(shared) > 8 else "")
                          + "), so the closed batch's passes may rest on it")
        for m in sorted(now):
            common = sorted(set(files[n]) & set(files[m]))
            if common:
                raise Refusal(f"{again}: dropped #{n} and #{m} both change "
                              + ", ".join(common[:8]) + (", ..." if len(common) > 8 else ""))
    return {"batch": old.pr, "branch": old.branch, "head": old.head, "base": old.base_sha,
            "dropped": [{"number": n, "sha": before[n].sha, "files": files[n]} for n in gone],
            "remaining": [{"number": n, "sha": now[n].sha, "files": len(files[n])}
                          for n in sorted(now)]}


def _after_drop_lines(record: dict) -> list[str]:
    """What the fast path relied on, in words: printed by `build` and `open`
    and kept in the batch body."""
    dropped = record["dropped"]
    return [
        f"- Closed batch: #{record['batch']} ({record['branch']}) at `{record['head']}`, "
        f"built on `{record['base']}`, which is this batch's base too.",
        *(f"- Dropped: #{d['number']} at `{d['sha']}`, changing {len(d['files'])} file(s): "
          + ", ".join(f"`{p}`" for p in d["files"][:20])
          + (", ..." if len(d["files"]) > 20 else "") for d in dropped),
        "- Remaining, each at the head the closed batch merged: "
        + ", ".join(f"#{r['number']} at `{r['sha'][:12]}` ({r['files']} file(s))"
                    for r in record["remaining"]) + ".",
        "- No file of the dropped pull request(s) is changed by a remaining member, and none "
        "is code every test or job shares (tests/ outside tests/test_*.py, any conftest.py, "
        "Python under rust/ outside test_*.py, .github/, ops/integrate.py, dependency "
        "manifests and lock files, JSON under rust/ci/); the batch's generated metadata is "
        "not compared, and the two heads differ only in the dropped files and that metadata.",
    ]


AFTER_DROP_SCOPE = AFTER_DROP_SCOPE_KEY[-1]
# Whether a job that failed on the closed head passes on the new one by a
# skip its workflow's scope job made (scope skips a lane once the dropped
# change that triggered it is gone), and whether one skipped or neutral
# there carries when absent here (condition 2 of the conductor's plan).
# False demands a success on the new head for both. The conductor ruled
# True on 17 November 2026, as for `test` on a Rust-only rebuild, after
# Codex asked for False; it is the maintainer's to flip.
AFTER_DROP_SKIP_PASSES = True
# The scope job of each workflow whose skips can count (`_after_drop_skipped`).
AFTER_DROP_WORKFLOW_SCOPES = {"CI": AFTER_DROP_SCOPE_KEY, "Rust shim": ("check", "Rust shim", "Scope")}


def _after_drop_standing(rollup: list[dict] | None) -> list[dict]:
    """Runs on the new head that finished with anything but a pass (red,
    cancelled, stale, timed out) and no later run of the same check
    succeeded since: a rerun still going does not replace them, since the
    fast path would carry it."""
    runs = rollup or []
    bad = [c for c in runs if not _unfinished(c) and _check_state(c) not in PASSING]

    def replaced(failure: dict) -> bool:
        # Only a later success clears it: a skipped rerun passed nothing.
        return any(other is not failure and _check_key(other) == _check_key(failure)
                   and not _unfinished(other) and _check_state(other) == "SUCCESS"
                   and _when(other)[0] > _when(failure)[0] for other in runs)

    return [c for c in bad if not replaced(c)]


def _after_drop_rulings(test: str | None, scope: str | None, summaries: list[tuple[str, list[str]]],
                        plan: Plan) -> tuple[str | None, list[str], list[str]]:
    """The maintainer's rulings the fast path rests on, in one place:
    (refusal, waiting, notes).

    `test` on the new head, finished as `test` ("" while it runs or is
    missing, which the caller waits for), given the `scope` job's state
    there (None missing, "" unfinished), must succeed there, or be skipped
    because `scope` succeeded and judged the head Rust-only (17 November
    2026): then only the compile check and the quick lanes ran fresh on it.

    A summary job (`summaries`: its name and the carried jobs it needs) that
    did not pass on the closed head is a job like any other: it must pass
    on the new head, so it waits for the carried jobs it needs, and the fast
    path saves no time while they run. Whether it may be judged by its
    inputs instead is the maintainer's call (asked 17 November 2026)."""
    # None requests the pre-open local-gate ruling. The compile verdict is
    # always required; the whole remaining off-PC gate is waived after a drop.
    if test is None:
        note = (f"not run: a batch built after a drop skips the suite and harness ({AFTER_DROP_DOC})"
                if plan.after_drop else "")
        return None, [], [note] if note else []
    notes = [f"{name} did not pass on #{plan.after_drop.get('batch')}'s head, so it must pass "
             f"on this one; it needs {', '.join(inputs)}, which {'is' if len(inputs) == 1 else 'are'} "
             "carried but still running, so it cannot finish before "
             f"{'it' if len(inputs) == 1 else 'them'} and the fast path saves no time here"
             for name, inputs in summaries]
    if test in ("", "SUCCESS"):
        return None, [], notes
    if test == "SKIPPED" and scope == "SUCCESS":
        return None, [], notes
    if test == "SKIPPED" and scope == "":
        return None, [AFTER_DROP_SCOPE], notes
    why = (f"`{AFTER_DROP_TEST}` was skipped on #{plan.pr} at {plan.head[:12]}, but "
           f"`{AFTER_DROP_SCOPE}` did not succeed there ({(scope or 'missing').lower()}), so "
           "nothing says the head is Rust-only") if test == "SKIPPED" else (
           f"`{AFTER_DROP_TEST}` was {test.lower()} on #{plan.pr} at {plan.head[:12]}")
    return (f"{why}; a batch built after a drop merges only once `{AFTER_DROP_TEST}` passed "
            f"on its new head, or was skipped by a successful `{AFTER_DROP_SCOPE}` "
            f"({AFTER_DROP_DOC}). Rerun the job, or close #{plan.pr}, switch back with "
            f"`git switch --detach {REMOTE}/{BASE}`, remove the local branch and build it "
            "again without --after-drop"), [], notes


def _after_drop_needs_guards(plan: Plan, test: str) -> bool:
    """Whether `guards` must pass on this head itself because `test` was
    skipped and the new or the closed head changes only Rust and
    documentation (its `guards` stood in for the suite, so its pass says
    nothing about a head without the dropped member, whatever kind that one
    is). By master's classifier; a head it cannot judge counts unless CI's
    scope step calls it Rust-only."""
    if test != "SKIPPED":
        return False
    closed = replace(plan, base_sha=plan.after_drop["base"], head=plan.after_drop["head"])
    for head in (plan, closed):
        mixed, _, _ = _rust_docs(head, select=False)
        if mixed or mixed is None and _rust_only(head)[0] is not True:
            return True
    return False


def _after_drop_skipped(check: dict, new: dict, plan: Plan) -> str | None:
    """The refusal, or None, for a job that failed (or never finished) on
    the closed head and finished other than SUCCESS on the new one. Only a
    skip can stand for a pass there (AFTER_DROP_SKIP_PASSES), and only one
    its workflow's scope job made: that scope job succeeded on the new head,
    and nothing in that workflow's run there failed, was cancelled or timed
    out, so GitHub did not skip it because a job it needs failed. A neutral
    conclusion is never a pass for such a job."""
    name, state = _check_name(check), _check_state(check)
    batch = plan.after_drop.get("batch")
    why = (f"{name} did not pass on #{batch}'s head and was {state.lower()} on "
           f"#{plan.pr}'s head {plan.head[:12]}")
    fix = (f"; a batch built after a drop needs it to succeed on the new head, or to be "
           f"skipped by its workflow's successful scope in a clean run ({AFTER_DROP_DOC}). "
           f"Rerun it, or close #{plan.pr} and build again without --after-drop")
    if state != "SKIPPED" or not AFTER_DROP_SKIP_PASSES:
        return f"{why}, which is not a pass for a job that failed before{fix}"
    workflow = check.get("workflowName") or ""
    scope_key = AFTER_DROP_WORKFLOW_SCOPES.get(workflow)
    scope = new.get(scope_key) if scope_key else None
    if scope is None or _unfinished(scope) or _check_state(scope) != "SUCCESS":
        seen = ("no scope job" if scope_key is None else "missing" if scope is None
                else "unfinished" if _unfinished(scope) else _check_state(scope).lower())
        return f"{why}, and its workflow {workflow or '?'}'s scope job did not succeed ({seen}){fix}"
    red = sorted(_check_name(c) for c in new.values()
                 if c.get("workflowName") == workflow and not _unfinished(c)
                 and (_check_state(c) in FAILED or _check_state(c) == CANCELLED))
    if red:
        return (f"{why}, and {workflow}'s run there has " + ", ".join(red)
                + " red or cancelled, so the skip may be GitHub's for a failed need" + fix)
    return None


def _after_drop_summaries(new: dict, eligible: set) -> list[tuple[str, list[str]]]:
    """(name, carried inputs) of each unfinished check on the new head that
    is not carried itself but needs, in its workflow, a job whose run is
    (a summary job such as `Parity / <os>` over the parity shards)."""
    try:
        workflows = _local_workflows()
    except Refusal:
        return []
    found = []
    for key, check in sorted(new.items(), key=lambda kv: _check_name(kv[1])):
        if key in eligible or not _unfinished(check) or key[0] != "check":
            continue
        jobs = (workflows.get(check.get("workflowName") or "") or {}).get("jobs", {})
        job = next((j for jid, j in jobs.items()
                    if _job_pattern(jid, j).fullmatch(_check_name(check))), None)
        if job is None:
            continue
        patterns = [_job_pattern(n, jobs[n]) for n in _needs(job) if n in jobs]
        inputs = sorted({_check_name(new[k]) for k in eligible
                         if k[0] == "check" and k[1] == check.get("workflowName")
                         and any(pat.fullmatch(_check_name(new[k])) for pat in patterns)})
        if inputs:
            found.append((_check_name(check), inputs))
    return found


def _after_drop_merge(plan: Plan, view: dict, *,
                     defer_scanning: bool = False) -> tuple[list[str], list[str], list[str]]:
    """For a batch built `--after-drop`: (waiting, report, notes) on the new
    head. A job still running there is excused only when it concluded
    SUCCESS on the closed batch's head; `test`, CodeQL's checks
    (`_code_scanning`) and, where a head of only Rust and documentation is
    involved (`_after_drop_needs_guards`), `guards` must pass on the new head
    itself. Finished failures
    are refused before this (_merge_checks), except a red `CodeQL` result
    with `defer_scanning`, which `merge` judges last."""
    record = plan.after_drop
    old_view = json.loads(gh("pr", "view", str(record["batch"]), "--json",
                             "state,headRefOid,statusCheckRollup"))
    if old_view.get("state") != "CLOSED":
        raise Refusal(f"closed batch #{record['batch']} now reads "
                      f"{str(old_view.get('state')).lower()}, not closed; its results are "
                      "not a closed batch's. Wait for every check on this head and merge the "
                      "ordinary way")
    if old_view.get("headRefOid") != record["head"]:
        raise Refusal(f"closed batch #{record['batch']} now reads head "
                      f"{str(old_view.get('headRefOid'))[:12]}, not {record['head'][:12]} "
                      "the record names; its results are not the ones checked. Wait for "
                      "every check on this head and merge the ordinary way")
    old = {_check_key(c): c for c in _latest_checks(old_view.get("statusCheckRollup"))}
    new = {_check_key(c): c for c in _latest_checks(view.get("statusCheckRollup"))}
    runs = json.loads(gh("run", "list", "--commit", plan.head, "--limit", "200", "--json",
                         "status,name,databaseId") or "[]")
    settled = bool(runs) and all((r.get("status") or "").upper() == "COMPLETED" for r in runs)

    def url(check: dict | None) -> str:
        return (check or {}).get("detailsUrl") or (check or {}).get("targetUrl") or "no link"

    def failed_old(key: tuple) -> bool:
        """Did it fail, or never finish, on the closed head? (A job neutral
        or skipped there, or not there at all, did not fail before.)"""
        check = old.get(key)
        return check is not None and (_unfinished(check) or _check_state(check) not in PASSING)

    def passed_old(key: tuple) -> dict | None:
        check = old.get(key)
        if check is None or _unfinished(check):
            return None
        state = (check.get("conclusion") or check.get("state") or "").upper()
        return check if state == "SUCCESS" else None

    test = new.get(AFTER_DROP_TEST_KEY)
    test_state = "" if test is None or _unfinished(test) else _check_state(test)
    scope = new.get(AFTER_DROP_SCOPE_KEY)
    scope_state = None if scope is None else "" if _unfinished(scope) else _check_state(scope)
    fresh = {AFTER_DROP_TEST_KEY}
    if _after_drop_needs_guards(plan, test_state):
        fresh.add(AFTER_DROP_GUARDS_KEY)
    eligible = {k for k, c in new.items()
                if _unfinished(c) and k not in fresh and not _code_scanning(k)
                and passed_old(k)}
    refusal, waiting, notes = _after_drop_rulings(test_state, scope_state,
                                                  _after_drop_summaries(new, eligible), plan)
    if refusal:
        raise Refusal(refusal)
    if AFTER_DROP_GUARDS_KEY in fresh:
        guards = new.get(AFTER_DROP_GUARDS_KEY)
        if guards is None:
            waiting.append(f"{AFTER_DROP_GUARDS} (not reported yet)")
        elif not _unfinished(guards) and _check_state(guards) != "SUCCESS":
            raise Refusal(f"`{AFTER_DROP_GUARDS}` was {_check_state(guards).lower()} on #{plan.pr} at "
                          f"{plan.head[:12]}, so nothing ran the tests that stand in for the skipped suite "
                          f"there; it must succeed on the new head ({AFTER_DROP_DOC}). Rerun "
                          f"it, or close #{plan.pr} and build again without --after-drop")
        notes.append(f"this head or the closed one changes only Rust and documentation, so {AFTER_DROP_GUARDS}, "
                     "which runs the documents' tests in place of the skipped suite, must pass on this head and "
                     "is never carried")
    carried, anew = [], []
    for key, check in sorted(new.items(), key=lambda kv: _check_name(kv[1])):
        name = _check_name(check)
        if not _unfinished(check):
            if (_check_state(check) != "SUCCESS" and key != AFTER_DROP_TEST_KEY
                    and failed_old(key)
                    and not (defer_scanning and _code_scanning_result(key))):
                refusal = _after_drop_skipped(check, new, plan)
                if refusal:
                    raise Refusal(refusal)
            anew.append(f"{name}: {(check.get('conclusion') or check.get('state') or '').lower()} "
                        f"on this head ({url(check)})")
            continue
        source = passed_old(key)
        if name in waiting:
            continue          # judged above (`scope` behind a skipped `test`)
        if name == AFTER_DROP_TEST or key in fresh or source is None or _code_scanning(key):
            waiting.append(name)
        else:
            carried.append(f"{name}: carried, success on #{record['batch']}'s head "
                           f"{record['head'][:12]} ({url(source)})")
    reported = {_check_name(c) for c in new.values()}
    for name in REQUIRED_CHECKS:
        if name == AFTER_DROP_TEST:
            if AFTER_DROP_TEST_KEY not in new:      # CI's own `test`, not a namesake
                waiting.append(f"{name} (not reported yet)")
            continue
        if name in reported:
            continue
        key = next((k for k in old if k[-1] == name), None)
        source = passed_old(key) if key else None
        if name == AFTER_DROP_TEST or source is None or not settled:
            waiting.append(f"{name} (not reported yet)")
        else:
            carried.append(f"{name}: carried (absent here once every run on this head "
                           f"finished), success on #{record['batch']}'s head "
                           f"{record['head'][:12]} ({url(source)})")
    # A job that did not pass on the closed head must pass on this one, even
    # one not reported here yet.
    for key, check in sorted(old.items(), key=lambda kv: _check_name(kv[1])):
        name = _check_name(check)
        if key in new or name in REQUIRED_CHECKS:
            continue
        if _code_scanning(key):
            if settled and not _code_scanning_result(key):
                raise Refusal(f"{name} ran on #{record['batch']}'s head but never on "
                              f"#{plan.pr}'s head {plan.head[:12]}, whose runs have all "
                              "finished, so the CodeQL workflow did not run here, and "
                              "CodeQL's checks are never carried after a drop "
                              f"({AFTER_DROP_DOC}). Close #{plan.pr} and build again "
                              "without --after-drop")
            # Code scanning posts its result after the analysis runs end, so
            # its absence is no verdict even once every run here finished.
            waiting.append(f"{name} (not reported here yet; "
                           f"{CODE_SCANNING_WAIT.format(pr=plan.pr)})")
            continue
        state = "" if _unfinished(check) else _check_state(check)
        if state == "SUCCESS" or (AFTER_DROP_SKIP_PASSES and state in PASSING):
            continue
        if not settled:
            waiting.append(f"{name} (not reported here yet; it did not pass on "
                           f"#{record['batch']})")
        else:
            raise Refusal(f"{name} did not pass on #{record['batch']}'s head "
                          f"({(state or 'unfinished').lower()}) and never ran on #{plan.pr}'s "
                          f"head {plan.head[:12]}, whose runs have all finished, so nothing "
                          "shows it passing; a batch built after a drop needs it to pass on "
                          f"its new head ({AFTER_DROP_DOC}). Rerun it on #{plan.pr}, or close "
                          "it and build again without --after-drop")
    # Code scanning's result must come from this head even when the closed
    # batch closed before its own result was posted.
    if (any(_code_scanning(k) for k in (*new, *old))
            and not any(_code_scanning_result(k) for k in (*new, *old))):
        waiting.append(f"{CODE_SCANNING_RESULT_KEY[2]} (not reported here yet; "
                       f"{CODE_SCANNING_WAIT.format(pr=plan.pr)})")
    report = [f"Fast path after a drop ({AFTER_DROP_DOC}): #{record['batch']} closed red at "
              f"{record['head'][:12]}; this batch, at {plan.head[:12]}, leaves out "
              + ", ".join(f"#{d['number']}" for d in record["dropped"]) + "."]
    report += ["Carried from the closed batch:", *(f"- {c}" for c in carried or ["none"])]
    report += ["Passed or finished on this head:", *(f"- {a}" for a in anew or ["none"])]
    report += ["Every check on this head now:",
               *(f"- {_check_name(c)}: {_check_state(c).lower() or 'running'}"
                 for c in sorted(new.values(), key=_check_name))]
    return waiting, report, notes


def body(plan: Plan, suite: str | None = None, harness: str | None = None) -> str:
    lines = [
        f"Integration batch of {len(plan.merged)} reviewed pull requests, built by "
        f"`python ops/integrate.py build` from `{BASE}` at `{plan.base_sha}`. "
        f"Merge it with a merge commit, never squash, so every member becomes "
        f"reachable from `{BASE}` and GitHub marks it merged.",
        "",
        "## Members",
        "",
        "| PR | Head merged | Review evidence | CI on its head |",
        "| --- | --- | --- | --- |",
    ]
    for m in plan.merged:
        lines.append(f"| #{m.number} {_cell(m.title)} | `{m.sha}` | {m.url} "
                     f"({m.review.lower().replace('_', ' ')}) | {m.checks} |")
    if plan.dropped:
        lines += ["", "## Dropped", ""]
        lines += [f"- #{d.member.number}: {d.reason}" for d in plan.dropped]
    if plan.census_commit or plan.census_drift or plan.census_conflicts:
        lines += ["", "## Generated CI metadata", ""]
        if plan.census_commit:
            lines += [f"`{plan.census_commit}` refreshes derived producer-census/CI-budget metadata "
                      "for this head in the batch's one generated commit. Authored budgets and "
                      "reviewed acceptance reasons are preserved; no member code was edited."]
        for number in plan.census_conflicts:
            lines += [f"Regenerated census conflict for #{number} on the batch head."]
        if plan.census_drift:
            lines += [""] * bool(plan.census_commit) + [
                      "Trusted manual shapes withdrawn because a member changed "
                      "their source: " + ", ".join(f"`{p}`" for p in plan.census_drift)
                      + ". Review each construction and refresh its `MANUAL_SHA256` "
                      "fingerprint in a follow-up pull request (`rust/producer-census.md`)."]
    if plan.after_drop:
        lines += ["", "## After a drop", "",
                  f"Built with `build --after-drop {plan.after_drop['batch']}` "
                  f"({AFTER_DROP_DOC}): no local suite or harness run, and `merge` waits "
                  "for `test` on this head, carrying the closed batch's other passes. "
                  "What it relied on, checked by the tool:", "",
                  *_after_drop_lines(plan.after_drop)]
    if plan.stacked_source:
        source = plan.stacked_source
        lines += ["", "## Stacked build", "",
                  f"Rebuilt from current master. Stacked source `{source.head}` has the "
                  f"same tree `{source.tree}` as this batch."]
    if plan.markers:
        lines += ["", "## Warning: conflict markers", "",
                  "These files carry conflict markers that master does not; "
                  "check them before merging: "
                  + ", ".join(f"`{f}`" for f in plan.markers)]
    lines += [
        "", "## Validation", "",
        f"- Local full suite: {suite or '<filled in by `open`>'}",
        f"- Rust harness Python tests (`{_harness_recipe(plan.head).display()}`, which the full "
        f"suite does not collect): {harness or '<filled in by `open`>'}",
        f"- Rust compile check (`{RUST_CHECK_COMMAND}` in `{RUST_CHECK_DIR}/`, which "
        f"checks all workspace targets): {_rust_check_cell(plan)}",
        "- CI: this pull request's run is the combined check of its members, "
        "and their first full one: a pull request from any branch but "
        "`integrate/*` runs only the fast lanes.",
        "- A red batch is bisected locally (master plus half the members); the "
        f"culprit is dropped with a comment and loses `{plan.label}`, and nothing "
        "is fixed inside the batch (the generated census commit is not a fix).",
    ]
    return "\n".join(lines) + "\n"


def _switch_back(restore: str, base_sha: str) -> None:
    git("switch", "-q", *([restore] if restore != base_sha else ["--detach", base_sha]))


def _worktree_plan_dirs() -> list[tuple[Path, Path]]:
    entries = git("worktree", "list", "--porcelain", "-z").stdout.split("\0")
    directories = []
    for entry in entries:
        if not entry.startswith("worktree "):
            continue
        checkout = Path(entry.removeprefix("worktree ")).resolve()
        result = git("-C", str(checkout), "rev-parse", "--path-format=absolute",
                     "--git-path", "integrate-plans", check=False)
        if result.returncode == 0:
            directories.append((checkout, Path(result.stdout.strip())))
    return directories


def _worktree_plan(branch: str) -> tuple[Plan, Path]:
    matches = [(checkout, path) for checkout, directory in _worktree_plan_dirs()
               if (path := directory / Plan.filename(branch)).is_file()]
    if not matches:
        raise Refusal(f"expected one local plan for {branch}, found 0; keep the "
                      "original build worktree and its plan, or build without stacked reuse")
    if len(matches) > 1:
        raise Refusal(f"found duplicate local plans for {branch}; remove the stale duplicate "
                      "and retry, keeping the original build plan")
    checkout, path = matches[0]
    try:
        plan = Plan.load(branch, path)
    except (OSError, ValueError, TypeError, KeyError, AttributeError):
        plan = None
    if plan is None or plan.branch != branch or not _has_commit(plan.head):
        raise Refusal(f"the local plan for {branch} is invalid; build without stacked reuse")
    return plan, checkout


def _branch_head(branch: str) -> str:
    result = git("show-ref", "--verify", "--hash", f"refs/heads/{branch}", check=False)
    return result.stdout.strip() if result.returncode == 0 else ""


def _require_clean_stack(checkout: Path) -> None:
    if _out("-C", str(checkout), "status", "--porcelain", "--untracked-files=normal"):
        raise Refusal(f"{checkout} has uncommitted changes; clean the checkout or build without stacked reuse")


def _stack_parent_view(number: int) -> dict:
    return json.loads(gh("pr", "view", str(number), "--json",
                         "state,headRefName,headRefOid,baseRefName,isCrossRepository,mergeCommit"))


def _check_stack_parent_view(number: int, branch: str, head: str, view: dict) -> None:
    if view.get("headRefName") != branch or view.get("headRefOid") != head:
        raise Refusal(f"parent batch #{number}'s branch or head moved; build without stacked reuse")
    if view.get("baseRefName") != BASE or view.get("isCrossRepository") is not False:
        raise Refusal(f"parent batch #{number} is not from this repository into {BASE}; "
                      "build without stacked reuse")


def _open_stack_parent(open_prs: list[tuple[int, str, str, str]], master: str) -> Plan:
    if len(open_prs) != 1:
        raise Refusal(f"--stacked needs exactly one open batch, found {len(open_prs)}; "
                      "use ordinary build if none is open, or resolve the extra open batches first")
    number, branch, _, head = open_prs[0]
    if not BATCH_RE.fullmatch(branch):
        raise Refusal(f"#{number} has an unexpected batch branch {branch}; use the original published batch")
    plan, checkout = _worktree_plan(branch)
    if checkout == Path(_out("rev-parse", "--show-toplevel")).resolve():
        raise Refusal(f"#{number}'s plan is in this checkout; run --stacked from a second worktree at {REMOTE}/{BASE}")
    if plan.pr != number or plan.head != head or _branch_head(branch) != head:
        raise Refusal(f"#{number}'s head moved or its plan names another PR; restore the verified "
                      "parent checkout or build after the parent merges")
    _require_clean_stack(checkout)
    if _out("ls-remote", "--heads", REMOTE, f"refs/heads/{branch}") != f"{head}\trefs/heads/{branch}":
        raise Refusal(f"#{number}'s branch on origin does not match its plan; restore the verified "
                      "parent head or build after the parent merges")
    view = _stack_parent_view(number)
    _check_stack_parent_view(number, branch, head, view)
    if view.get("state") != "OPEN":
        raise Refusal(f"#{number} is no longer open; fetch master and build again")
    if not _is_ancestor(master, head):
        raise Refusal(f"#{number} does not contain current {REMOTE}/{BASE}; wait for it to merge "
                      "and build from the new master")
    if frozen := _batch_freeze_refusal(plan):
        raise Refusal(f"parent batch #{number}: {frozen}")
    return plan


def _load_stack_source(branch: str) -> Plan:
    if not STACKED_RE.fullmatch(branch):
        raise Refusal("--from-stacked needs a local stacked/<date>-batch-N branch from build --stacked")
    source, checkout = _worktree_plan(branch)
    if _branch_head(branch) != source.head:
        raise Refusal(f"{branch}'s head moved or its branch was deleted; restore the built source "
                      "branch or build and gate normally")
    _require_clean_stack(checkout)
    if not source.stacked_parent or not _is_ancestor(source.base_sha, source.head):
        raise Refusal(f"{branch} has no valid parent in its plan; build and gate normally")
    return source


def _require_merged_stack_parent(source: Plan, master: str, view: dict) -> None:
    parent = source.stacked_parent
    if view.get("state") == "CLOSED":
        raise Refusal(f"parent batch #{parent.number} closed without merging; build and gate normally")
    _check_stack_parent_view(parent.number, parent.branch, source.base_sha, view)
    if view.get("state") != "MERGED":
        raise Refusal(f"parent batch #{parent.number} is still open; wait for it to merge, then retry")
    local = _branch_head(parent.branch)
    if local and local != source.base_sha:
        raise Refusal(f"parent batch #{parent.number}'s local head moved; restore that head or build and gate normally")
    merged = (view.get("mergeCommit") or {}).get("oid", "")
    parents = git("rev-list", "--parents", "-n", "1", merged, check=False).stdout.split()
    if len(parents) != 3 or parents[2] != source.base_sha:
        raise Refusal(f"the recorded merge of parent batch #{parent.number} does not have the verified "
                      "parent head as its second parent; build and gate normally")
    if not _is_ancestor(merged, master):
        raise Refusal(f"{REMOTE}/{BASE} does not contain the recorded merge of parent batch "
                      f"#{parent.number}; fetch master and build and gate normally if it still differs")


def _tree(head: str) -> str:
    return _out("rev-parse", f"{head}^{{tree}}")


def _same_stack_tree(source: Plan, head: str) -> str:
    tree = _tree(source.head)
    rebuilt = _tree(head)
    if rebuilt != tree:
        raise Refusal(f"{source.branch} has a different tree ({tree}) from the rebuilt batch "
                      f"({rebuilt}); build normally and run fresh gates")
    return tree


def _check_stack_reuse(plan: Plan) -> StackSource | None:
    record = plan.stacked_source
    if record is None:
        return None
    source = _load_stack_source(record.branch)
    if source.head != record.head:
        raise Refusal(f"{record.branch}'s source head moved since the rebuild; build and gate normally")
    parent = source.stacked_parent
    _require_merged_stack_parent(source, plan.base_sha, _stack_parent_view(parent.number))
    if _same_stack_tree(source, plan.head) != record.tree:
        raise Refusal("the stacked reuse plan records another tree; build and gate normally")
    if record.compile_carried and (source.rust_check != "passed"
                                    or source.rust_check_recipe != _rust_check_recipe()
                                    or source.rust_check_where != plan.rust_check_where):
        raise Refusal("the stacked compile check is missing or ran another recipe; build and gate normally")
    return record


def _expect_refusal(expected: frozenset[int], admitted: set[int], why: dict[int, str],
                    label: str, carried: dict[int, list[int]] | None = None) -> str | None:
    """Why the members `build --expect` named differ from those admitted, or
    None; `carried` maps an unnamed open pull request whose head the batch
    holds to the members that carry it."""
    carried = {n: by for n, by in (carried or {}).items() if n not in expected}
    missing, extra = sorted(expected - admitted), sorted(admitted - expected)
    if not missing and not extra and not carried:
        return None
    lines = [f"#{n} is left out: " + (why.get(n) or f"it is not an open pull request on {BASE} "
                                      f"carrying `{label}`") for n in missing]
    lines += [f"#{n} would be admitted, but --expect does not name it" for n in extra]
    lines += [f"#{n}'s head is carried into the batch by "
              + (", ".join(f"#{m}" for m in by) or "the batch head")
              + f", so its change would land without #{n} being a member; make #{n} ready and "
              f"labelled and name it, or take it off {'that branch' if len(by) < 2 else 'those branches'}"
              for n, by in sorted(carried.items())]
    named = ",".join(str(n) for n in sorted(expected))
    return (f"the batch differs from --expect {named}, so nothing was built:\n  "
            + "\n  ".join(lines)
            + "\nfix what leaves a named member out, or name the members you mean, and build again")


def _carried_open_prs(plan: Plan, base_sha: str) -> dict[int, list[int]]:
    """Open pull requests other than the members whose head the batch head
    holds and its base does not, each with the members that carry it: their
    change is in the batch although they were not merged as members."""
    merged = {m.number for m in plan.merged}
    head = _out("rev-parse", "HEAD")
    carried = {}
    for row in _open_rows():
        sha = row.get("headRefOid") or ""
        if (row.get("number") in merged or not re.fullmatch(r"[0-9a-f]{40}", sha)
                or not _has_commit(sha) or _is_ancestor(sha, base_sha) or not _is_ancestor(sha, head)):
            continue
        carried[row["number"]] = [m.number for m in plan.merged if _is_ancestor(sha, m.sha)]
    return carried


def _expected_members(text: str) -> frozenset[int]:
    """`--expect 2012,2009`: the pull request numbers a build must admit."""
    parts = [part.strip().removeprefix("#") for part in text.split(",")]
    if not all(re.fullmatch(r"[1-9][0-9]*", part) for part in parts):
        raise argparse.ArgumentTypeError(
            f"expected comma-separated pull request numbers such as 2012,2009, not {text!r}")
    return frozenset(int(part) for part in parts)


def build(args: argparse.Namespace) -> int:
    if args.stacked or args.from_stacked:
        _require_clean_stack(Path.cwd())
    restore, base_sha = _preflight(require_master=not args.stacked)
    master = base_sha
    _hygiene()   # this checkout's checks, loaded before any member's code is checked out
    # First, so a closed batch that is in fact still open is named as such.
    closed = _after_drop_closed(args.after_drop, base_sha) if args.after_drop else None
    source = _load_stack_source(args.from_stacked) if args.from_stacked else None
    if source:
        _require_merged_stack_parent(source, master, _stack_parent_view(source.stacked_parent.number))
    open_prs = _open_batches()
    parent = _open_stack_parent(open_prs, master) if args.stacked else None
    if parent:
        if _out("rev-parse", "HEAD") != master:
            raise Refusal(f"HEAD is not {REMOTE}/{BASE}; switch the second worktree to "
                          f"`git switch --detach {REMOTE}/{BASE}` and retry --stacked")
        base_sha = parent.head
    elif open_prs:
        raise Refusal("a batch is already open: " + ", ".join(
            f"#{n} ({name})" for n, name, _, _ in open_prs)
            + "; merge or close it before building the next one")
    members = (ready(args.label, base_sha, exclude={m.number for m in parent.merged})
               if parent else ready(args.label, base_sha))
    if source:
        previous = {m.number: m.sha for m in source.merged}
        for m in members:
            if m.number in previous and m.sha != previous[m.number]:
                raise Refusal(f"#{m.number}'s head moved since the stacked build; build and gate normally")
    waiting = [(m, _not_ready(m)) for m in members if _not_ready(m)]
    if args.expect is not None:
        # A named member that sits out stops the build before any merge; an
        # unnamed one counts only once it merges (a conflict may drop it).
        ready_now = {m.number for m in members} - {m.number for m, _ in waiting}
        expect_why = {m.number: f"the open batch {parent.branch} it stacks on already holds it"
                      for m in parent.merged} if parent else {}
        expect_why.update((m.number, reason) for m, reason in waiting)
        if refusal := _expect_refusal(args.expect, ready_now & args.expect, expect_why, args.label):
            raise Refusal(refusal)
    if len(members) - len(waiting) < MIN_MEMBERS:
        print(f"{len(members) - len(waiting)} of {len(members)} pull request(s) "
              f"carrying `{args.label}` are ready (not a draft, CI on the head not "
              f"failing); a batch needs {MIN_MEMBERS}.")
        for m, reason in waiting:
            print(f"  #{m.number} {reason}")
        if waiting:
            # Report only: what cannot be judged is said, and this still
            # returns 0 as it did before the report existed.
            try:
                _fetch_listed(members)
                freeze = _freeze_module(base_sha, members)
                stub = Plan(branch=f"{PREFIX}{args.date}-batch-0", base_sha=base_sha, label=args.label)
                prepass = _freeze_prepass(stub, freeze, members)
            except Refusal as error:
                print(f"  (what would refuse them once ready could not be judged: {error})")
            else:
                _report_once_ready(base_sha, waiting, freeze, prepass)
        return 0
    n = max(_used_numbers(args.date, stacked=bool(parent)), default=0) + 1
    prefix = STACKED_PREFIX if parent else PREFIX
    plan = Plan(branch=f"{prefix}{args.date}-batch-{n}", base_sha=base_sha, label=args.label)
    if parent:
        plan.stacked_parent = StackParent(parent.pr, parent.branch, master)
    print(f"{'[dry run] ' if args.dry_run else ''}building {plan.branch} "
          f"from {parent.branch if parent else f'{REMOTE}/{BASE}'} {base_sha[:12]}")
    if args.dry_run:
        git("switch", "-q", "--detach", base_sha)
    else:
        git("switch", "-q", "-c", plan.branch, base_sha)
    done = False
    judged = None
    try:
        judged = _merge_batch(plan, members)
        if args.expect is not None:
            # Before anything is saved, commented or checked: the finally
            # below removes the branch this run made.
            expect_why.update((d.member.number, d.reason) for d in plan.dropped)
            if refusal := _expect_refusal(args.expect, {m.number for m in plan.merged}, expect_why,
                                          args.label, _carried_open_prs(plan, base_sha)):
                raise Refusal(refusal)
        plan.markers = _new_markers(base_sha)
        plan.head = _out("rev-parse", "HEAD")
        _harness_recipe(plan.head)  # Recheck after the generated metadata commit.
        if closed is not None:
            plan.after_drop = _after_drop_record(plan, closed)
        if source is not None:
            if _branch_head(source.branch) != source.head:
                raise Refusal(f"{source.branch}'s head moved during the rebuild; build and gate normally")
            tree = _same_stack_tree(source, plan.head)
            carry = (source.rust_check == "passed" and source.rust_check_recipe == _rust_check_recipe()
                     and _touches_rust(base_sha, plan.head))
            plan.stacked_source = StackSource(source.branch, source.head, tree, carry)
        done = True
    finally:
        if git("rev-parse", "-q", "--verify", "MERGE_HEAD", check=False).returncode == 0:
            git("merge", "--abort", check=False)
        # Stay on the branch only when `open` will publish it; otherwise it
        # was created by this run, never pushed, and goes.
        if not (done and not args.dry_run and len(plan.merged) >= MIN_MEMBERS):
            _switch_back(restore, master)
            if not args.dry_run:
                git("branch", "-q", "-D", plan.branch)

    for d in plan.dropped:
        print(f"  left out #{d.member.number}: {d.reason}")
    if waiting and judged:
        _report_once_ready(base_sha, waiting, *judged)
    if len(plan.merged) < MIN_MEMBERS:
        merged = ", ".join(f"#{m.number}" for m in plan.merged) or "none"
        print(f"{merged} merged cleanly; no batch built.")
        # No `open` follows, so the collisions are reported now.
        if not parent and not source:
            _report_drops(plan, None, args.dry_run)
        return 0
    if args.dry_run:
        cfg, cause = _rust_check_remote()
        on = (f", on the {cfg['role']}" if cfg else
              f", but it would not run: {cause}" if cause else "")
        rust = (f"would run `{RUST_CHECK_COMMAND}` in {RUST_CHECK_DIR}/ on the batch head{on}"
                if _touches_rust(base_sha, plan.head) else
                f"no Rust compile check: the batch changes nothing under {RUST_CHECK_DIR}/ "
                "but the census")
        if plan.stacked_source and plan.stacked_source.compile_carried:
            rust = f"would carry the Rust compile check from {source.head[:12]}"
        # The checkout has left the batch head by now, so the documents' tests
        # are not selected, only named.
        scope = SuiteScope() if plan.after_drop else _suite_scope(plan, select=False)
        suite_gate = (f"no local suite or harness: built after a drop ({AFTER_DROP_DOC})"
                      if plan.after_drop else
                      f"would need only the local {scope.tests} (`{SUITE_COMMAND}`, "
                      f"{scope.count}): {scope.kind} batch ({scope.why})" if scope.selection else
                      f"would need the local suite (`{SUITE_COMMAND}`)"
                      + (f": {scope.kind} batch, but cannot select its {scope.tests} ({scope.cannot})"
                         if scope.kind else
                         f": cannot tell whether it is {scope.unsure} ({scope.why})" if scope.unsure else ""))
        next_step = ("for local gates" if parent else "then open" if plan.after_drop else
                     "then after the suite open")
        print(f"\n{rust}\n{suite_gate}\nwould build {plan.branch}, {next_step}:\n"
              f"  {plan.title}\n\n{body(plan)}")
        _report_drops(plan, None, True)
        return 0
    # After the census, on the branch it leaves: a failure drops nothing and
    # keeps the branch for bisecting, and `open` refuses the plan. Saved
    # first, so a check that is interrupted still leaves a plan to refuse.
    plan.rust_check = "not run: `build` stopped during the check"
    if parent:
        plan.rust_check_recipe = _rust_check_recipe()
    plan.save()
    if plan.stacked_source and plan.stacked_source.compile_carried:
        plan.rust_check, plan.rust_check_where = "passed", source.rust_check_where
        errors = ""
    else:
        plan.rust_check, errors = _rust_check(plan)
    plan.save()
    if plan.rust_check not in RUST_CHECK_OK:
        if errors:
            print(errors, file=sys.stderr)
        print(f"\nbuilt {plan.branch} at {plan.head[:12]}, and nothing is pushed.\n"
              f"integrate: {_rust_check_refusal(plan)}. Skip the suite on this head.",
              file=sys.stderr)
        return 1
    checked = source.head if plan.stacked_source and plan.stacked_source.compile_carried else plan.head
    rust = (f"passed at {checked[:8]}"
            + (f" on the {plan.rust_check_where}" if plan.rust_check_where not in ("", "local")
               else "") if plan.rust_check == "passed" else
            f"not needed, nothing under {RUST_CHECK_DIR}/ but the census changed")
    print(f"\nRust compile check (`{RUST_CHECK_COMMAND}` in {RUST_CHECK_DIR}/): {rust}.")
    if plan.stacked_source:
        print(f"verified stacked head {source.head} has the same tree {plan.stacked_source.tree}")
    if plan.after_drop:
        print(f"built {plan.branch} at {plan.head[:12]} after a drop, relying on:\n"
              + "\n".join(_after_drop_lines(plan.after_drop))
              + f"\nNo local suite or harness run is needed ({AFTER_DROP_DOC}). Next, on "
              "this checkout: python ops/integrate.py open; then `merge` once `test` "
              "passes on the new head.")
        return 0
    scope = _suite_scope(plan)
    if scope.unsure:
        print(f"integrate: cannot tell whether this batch is {scope.unsure} ({scope.why}), so the full "
              "suite runs", flush=True)
    if scope.kind and scope.selection is None:
        print(f"integrate: {scope.kind} batch, but its {scope.tests} cannot be selected "
              f"({scope.cannot}), so the full suite runs", flush=True)
    if parent:
        gates = (f"`suite` (only its {scope.tests}: {scope.kind} batch) and `harness`" if scope.selection
                 else "`suite` and `harness`")
        print(f"built {plan.branch} at {plan.head[:12]} for local gates only. Run {gates} here. "
              f"After #{parent.pr} merges, switch a clean worktree to "
              f"{REMOTE}/{BASE} and run `build --from-stacked {plan.branch}`.")
        return 0
    harness_step = (f"python ops/integrate.py harness   ({_harness_recipe(plan.head).display()} "
                    "on the Windows dev VM)")
    if scope.selection:
        print(f"built {plan.branch} at {plan.head[:12]}; nothing is pushed, so no CI "
              "has started. Next, on this checkout:\n"
              f"  1. {SUITE_COMMAND}   ({scope.kind} batch: "
              f"{scope.why}; so only {scope.what}, on the remote "
              f"machine with the client built from this head; maintainer ruling, {scope.ruled})\n"
              f"  2. {harness_step}\n"
              "  3. python ops/integrate.py open --suite <suite.json> --harness <harness.json>\n"
              "A red run: bisect locally, drop the culprit, switch back with "
              f"`git switch --detach {REMOTE}/{BASE}`, remove the local branch and build "
              "again.")
        return 0
    print(f"built {plan.branch} at {plan.head[:12]}; nothing is pushed, so no CI "
          "has started. Next, on this checkout:\n"
          f"  1. {SUITE_COMMAND}   (the full suite on the remote machine, the batch "
          "head carried as a bundle; writes ~/.pseudolife-mcp/suite-results/*.json;\n"
          f"     {REAL_CLIENT_NOTE}; {SUITE_LOCAL_NOTE})\n"
          f"  2. {harness_step}\n"
          "  3. python ops/integrate.py open --suite <suite.json> --harness <harness.json>\n"
          "A red suite: bisect locally, drop the culprit, switch back with "
          f"`git switch --detach {REMOTE}/{BASE}`, remove the local branch and build "
          "again.")
    return 0


# The local gate runs the tests that need the real native client, as the
# hosted `test` lane does: a batch whose local suite used their stand-in
# passed and then failed 18 of them hosted (#1634), and "this batch cannot
# break them" is not something a tool can judge, so there is no escape
# (conductor ruling, 16 November 2026). ops/remote-suite.ps1 turns the
# build on by itself on an integrate/* or stacked/* branch and records it.
SUITE_COMMAND = "python ops/integrate.py suite"
REAL_CLIENT_NOTE = ("on this batch branch it also builds the native client there "
                    "(cargo build --locked -p pseudolife-stdio, the dev profile, as the "
                    "hosted test lane does; needs 8 GB free there) and runs the "
                    "real-client tests, which `open` requires")
SUITE_LOCAL_NOTE = ("only while this PC is declared available may it run here instead: "
                    "PSEUDOLIFE_SUITE_WHERE=local pwsh ops/remote-suite.ps1")
# The batch head is not on origin before `open`, so ops/remote-suite.ps1
# carries it to the remote machine as a git bundle: nothing is pushed for
# the suite.
REAL_CLIENT_SAID = "real client: yes"


# A batch whose diff CI calls Rust-only skips the hosted Python suite lanes
# (`test` and the lite lanes) on its pull request and on its master push, and
# the next nightly runs them on master's tip, so its local suite runs only
# the real-client tests no hosted lane runs for it (maintainer ruling, 3
# December 2026); the harness gate, the compile check and the hosted batch
# run stay. The decision is CI's own: ci.yml's
# scope step, read from master (never the batch head, whose members could
# rewrite it) and run under bash on the batch's diff with a stand-in for its
# one `git diff`, as it runs on the batch pull request. Anything it cannot
# decide needs the suite.
CI_WORKFLOW = ".github/workflows/ci.yml"
RUST_ONLY_SUITE = "not required, Rust-only batch"
RUST_DOCS_SUITE = "not required, Rust and documentation batch"
_SCOPE_DIFF = "diff --no-renames --name-only HEAD^1 HEAD"
_SCOPE_STUB = r'''
git() {
  if [ "$*" != "$PL_SCOPE_DIFF" ]; then printf 'git %s\n' "$*" >> "$PL_UNEXPECTED"; return 97; fi
  if [ -n "$PL_FILES" ]; then printf '%s\n' "$PL_FILES"; fi
}
python3() { printf 'python3 %s\n' "$*" >> "$PL_UNEXPECTED"; return 97; }
python() { printf 'python %s\n' "$*" >> "$PL_UNEXPECTED"; return 97; }
'''


def _scope_bash() -> str | None:
    """A bash to run the scope step with, never one inside the batch checkout,
    whose members choose its files: on Windows, Git for Windows' own (never
    System32's, which starts WSL, and never a PATH search, which tries the
    current folder first); elsewhere the PATH's, outside the checkout."""
    if os.name == "nt":
        try:
            # <git>/mingw64/libexec/git-core (or <git>/libexec/git-core) -> <git>/bin/bash.exe
            core = Path(_out("--exec-path"))
            roots = [core.parents[2], core.parents[1]]
        except (Refusal, IndexError):
            roots = []
        roots += [Path(r"C:\Program Files\Git")]
        candidates = [root / "bin" / "bash.exe" for root in roots]
    else:
        found = shutil.which("bash")
        candidates = [Path(found)] if found else []
    for candidate in candidates:
        if candidate.is_absolute() and candidate.is_file() and _outside_checkout(candidate) \
                and "system32" not in str(candidate.resolve()).lower():
            return str(candidate.resolve())
    return None


def _outside_checkout(path: Path) -> bool:
    try:
        checkouts = {Path.cwd().resolve(), Path(_out("rev-parse", "--show-toplevel")).resolve()}
    except Refusal:
        checkouts = {Path.cwd().resolve()}
    resolved = path.resolve()
    return not any(c == resolved or c in resolved.parents for c in checkouts)


def _scope_tool_path(bash: str) -> list[str]:
    """The PATH the scope step runs with: the tools beside its bash (Git for
    Windows' usr/bin and bin), or the system's, never the caller's PATH."""
    where = Path(bash).parent
    dirs = ([where.parent / "usr" / "bin", where] if os.name == "nt"
            else [where, Path("/usr/bin"), Path("/bin")])
    return list(dict.fromkeys(str(d) for d in dirs if d.is_dir() and _outside_checkout(d)))


def _rust_only(plan: Plan) -> tuple[bool | None, str]:
    """(True, how) when CI's scope step says `rust_only=true` for this batch's
    diff, (False, "") when it says the Python lanes run, and (None, why) when
    it cannot be run as CI runs it, which needs the suite like False."""
    master = plan.bundle_base
    try:
        # Git's defaults, as on the hosted runner: a non-ASCII path stays quoted
        # (and so outside CI's rust/ allowlist) whatever this checkout's config says.
        files = _out("-c", "core.quotePath=true", "-c", "diff.relative=false",
                     "diff", "--no-renames", "--name-only", plan.base_sha, plan.head)
        jobs = _workflow(_out("show", f"{master}:{CI_WORKFLOW}"), f"{CI_WORKFLOW} at {master[:12]}")["jobs"]
        steps = (jobs.get("scope") or {}).get("steps") or []
        step = next((s for s in steps if isinstance(s, dict) and s.get("id") == "scope"), None)
        if step is None or step.get("shell") != "bash" or not isinstance(step.get("run"), str):
            raise ValueError(f"{CI_WORKFLOW} at {master[:12]} has no bash scope step")
        bash = _scope_bash()
        if bash is None:
            raise ValueError("no bash to run its scope step (Git Bash on Windows)")
        with tempfile.TemporaryDirectory(prefix="integrate-scope-") as tmp:
            output, unexpected = Path(tmp) / "github_output", Path(tmp) / "unexpected"
            output.write_text("", encoding="utf-8")
            # The batch pull request's head ref: a stacked batch opens as integrate/*.
            head_ref = PREFIX + plan.branch.split("/", 1)[-1]
            # Only what the step reads, and a PATH of bash's own tools: nothing
            # from this shell (BASH_ENV, exported functions, a PATH entry inside
            # the batch checkout) can reach the verdict.
            env = {key: os.environ[key] for key in ("SYSTEMROOT", "WINDIR", "TEMP", "TMP")
                   if key in os.environ}
            env.update({"PATH": os.pathsep.join(_scope_tool_path(bash)), "EVENT_NAME": "pull_request",
                        "MERGE_GROUP_BASE_REF": "", "HEAD_REF": head_ref, "BEFORE": "",
                        "GITHUB_OUTPUT": output.as_posix(), "PL_UNEXPECTED": unexpected.as_posix(),
                        "PL_FILES": files, "PL_SCOPE_DIFF": _SCOPE_DIFF})
            # Actions runs a bash step as `bash --noprofile --norc -eo pipefail {0}`.
            script = Path(tmp) / "scope.sh"
            script.write_text("set -eo pipefail\n" + _SCOPE_STUB + step["run"], encoding="utf-8", newline="\n")
            proc = _run([bash, "--noprofile", "--norc", script.as_posix()], check=False, env=env,
                        cwd=tmp, timeout=60)
            said = [line for line in output.read_text(encoding="utf-8").splitlines() if line.strip()]
            if unexpected.exists():
                raise ValueError("its scope step made a call other than the batch's diff: "
                                 + unexpected.read_text(encoding="utf-8").strip().replace("\n", "; "))
        if proc.returncode:
            raise ValueError(f"its scope step exited {proc.returncode}: "
                             + ((proc.stderr or "").strip().splitlines() or ["no output"])[-1])
    except (Refusal, OSError, ValueError, subprocess.SubprocessError) as exc:
        return None, str(exc)
    # One `name=value` per line, as GitHub reads the file, so
    # `python=false rust_only=true` on one line is a `python` that is not
    # `false`. Other outputs the step may add (an older one wrote
    # include_frozen) do not bear on the lanes; two values for one name, or
    # neither verdict, decide nothing.
    values = dict(line.partition("=")[::2] for line in said)
    if len(values) == len(said):
        if values.get("python") == "false" and values.get("rust_only") == "true":
            return True, (f"CI's scope step ({CI_WORKFLOW} at {master[:12]}) says `rust_only=true` for "
                          f"`{plan.base_sha[:12]}..{plan.head[:12]}`, so hosted CI skips the Python "
                          "suite lanes for it too")
        if values.get("python") == "true" and "rust_only" not in values:
            return False, ""
    return None, f"its scope step said {'; '.join(said) or 'nothing'}"


# A batch of only Rust and documentation skips the same hosted lanes, whose
# `guards` job runs the documents' reader tests instead (maintainer ruling,
# 22 December 2026), so its local suite runs the real-client tests and those
# reader tests. The decision and the selection are CI's own: master's
# rust/ci/docs_scope.py, never the batch head's, judging the batch's diff and
# reading its checkout's tests as text. A master without the rule, or
# anything it cannot decide, needs the suite.
_RUST_DOCS_RUNNER = """import json, pathlib, sys
sys.path.insert(0, sys.argv[1])
from rust.ci import docs_scope
docs_scope.ROOT = pathlib.Path.cwd()
judge = getattr(docs_scope, 'rust_docs_paths', None)
documents = judge(*docs_scope.changed_paths(sys.argv[2], sys.argv[3])) if judge else []
print(json.dumps([documents, docs_scope.doc_tests(documents) if documents and sys.argv[4] == 'select' else []]))
"""
# The selected run's workers: the launcher adds none to a chosen selection,
# and in one process the two sets take longer than the full suite does. Two,
# as ops/wsl-suite.sh sizes a full run under a dispatch's 16 GB (one per
# 6 GB), and as the hosted `guards` and `test` jobs run them.
RUST_DOCS_WORKERS = ("-n", "2", "--dist", "loadfile")


def _rust_docs(plan: Plan, *, select: bool = True) -> tuple[bool | None, str, list[str]]:
    """(True, how, the documents' tests) when master's CI classifier says this
    batch changes only Rust and documentation, (False, "", []) when it does
    not, and (None, why, []) when it cannot say, which needs the suite. With
    `select` off the tests are not chosen (that needs the checkout on the
    batch head)."""
    master = plan.bundle_base
    try:
        if not _out("ls-tree", master, "--", DOCS_SCOPE):
            return False, "", []        # no hosted run can have taken a rule master lacks
        with tempfile.TemporaryDirectory(prefix="integrate-rust-docs-") as tmp:
            for path in DOCS_SCOPE_FILES:
                target = Path(tmp) / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(_out("show", f"{master}:{path}") + "\n", encoding="utf-8")
            top = _out("rev-parse", "--show-toplevel")
            if select and _out("rev-parse", "HEAD") != plan.head:
                raise ValueError(f"this checkout is not on the batch head {plan.head[:12]}")
            proc = _run([sys.executable, "-I", "-S", "-c", _RUST_DOCS_RUNNER, tmp, plan.base_sha, plan.head,
                         "select" if select else "judge"], check=False, cwd=top, timeout=120)
        if proc.returncode:
            raise ValueError(f"{DOCS_SCOPE} at {master[:12]} exited {proc.returncode}: "
                             + ((proc.stderr or "").strip().splitlines() or ["no output"])[-1])
        documents, tests = json.loads(proc.stdout)
        if not all(isinstance(found, list) and all(isinstance(item, str) for item in found)
                   for found in (documents, tests)) or select and bool(documents) != bool(tests):
            raise ValueError(f"{DOCS_SCOPE} at {master[:12]} gave no usable answer")
    except (Refusal, OSError, TypeError, ValueError, subprocess.SubprocessError) as exc:
        return None, str(exc), []
    if not documents:
        return False, "", []
    return True, (f"CI's documentation classifier ({DOCS_SCOPE} at {master[:12]}) finds only Rust and "
                  f"documentation in `{plan.base_sha[:12]}..{plan.head[:12]}`, so hosted CI skips the "
                  "Python suite lanes for it too"), tests


@dataclass
class SuiteScope:
    """What a batch's local suite must run. No `selection`: the full suite."""
    kind: str = ""                      # "Rust-only", "Rust and documentation" or neither
    why: str = ""                       # the classifier's words, or why it could not decide
    unsure: str = ""                    # what the classifier could not decide
    selection: list[str] | None = None  # the exact pytest arguments
    cannot: str = ""                    # why its tests could not be selected
    clients: int = 0                    # test files the real native client reaches
    readers: int = 0                    # the documents' tests (0: not selected)

    @property
    def tests(self) -> str:
        return "real-client and document reader tests" if self.kind == RUST_DOCS else "real-client tests"

    @property
    def count(self) -> str:
        return f"{self.clients} test files" + (
            "" if self.kind != RUST_DOCS else f" and {self.readers} document test targets" if self.readers
            else " and its documents' tests")

    @property
    def what(self) -> str:
        """The selection in words."""
        return (f"the {self.clients} test files the real native client reaches ({REAL_CLIENT_CHANNEL})"
                + (f" and the {self.readers} test targets that guard or read its documents"
                   if self.kind == RUST_DOCS else ""))

    @property
    def ruled(self) -> str:
        return "22 December 2026" if self.kind == RUST_DOCS else "3 December 2026"

    @property
    def note(self) -> str:
        return RUST_DOCS_SUITE if self.kind == RUST_DOCS else RUST_ONLY_SUITE


RUST_ONLY, RUST_DOCS = "Rust-only", "Rust and documentation"


def _suite_scope(plan: Plan, head: str | None = None, *, select: bool = True) -> SuiteScope:
    """What the local suite must run for this batch, by CI's classifiers on
    master; `head` is the commit the run tests (the batch head unless given).
    With `select` off a Rust and documentation batch's `selection` holds only
    its real-client tests, for a message: never run or compare it."""
    verdict, why = _rust_only(plan)
    if verdict:
        selection, cannot = _real_client_selection(head or plan.head)
        return SuiteScope(RUST_ONLY, why, selection=selection, cannot=cannot, clients=len(selection or ()))
    if verdict is None:
        return SuiteScope(why=why, unsure=RUST_ONLY)
    verdict, why, readers = _rust_docs(plan, select=select)
    if not verdict:
        return SuiteScope(why=why, unsure=RUST_DOCS if verdict is None else "")
    clients, cannot = _real_client_selection(head or plan.head)
    if clients is None:
        return SuiteScope(RUST_DOCS, why, cannot=cannot)
    # One argument for a file both sets name, whole or by test.
    files = {test for test in (*clients, *readers) if "::" not in test}
    chosen = files | {test for test in readers if test.split("::", 1)[0] not in files}
    return SuiteScope(RUST_DOCS, why, selection=[*RUST_DOCS_WORKERS, *sorted(chosen)],
                      clients=len(clients), readers=len(readers))


# A Rust-only batch's local run keeps the tests the real native client
# reaches, since no hosted lane on its pull request or master push runs them
# (#1634). The client reaches a test only through this variable, which
# ops/wsl-suite.sh exports once it built the client, so the selection is every
# test file at the batch head that names it or imports, directly or through
# other modules under tests/, one that does. Over-selecting costs minutes;
# anything it cannot decide runs the full suite.
REAL_CLIENT_CHANNEL = "PSEUDOLIFE_NATIVE_TEST_BINARY"
_TEST_FILE_RE = re.compile(r"tests/(?:.+/)?test_[^/]*\.py")


def _module_names(text: str) -> set[str]:
    """Every module a Python source may load: each component of what it
    imports, and each helper (not a test_ file) a string names as a module
    or a .py file, as runpy, importlib or a subprocess would take it."""
    found = set()
    for node in ast.walk(ast.parse(text)):
        if isinstance(node, ast.Import):
            found |= {part for a in node.names for part in a.name.split(".")}
        elif isinstance(node, ast.ImportFrom):
            found |= set((node.module or "").split(".")) | {a.name for a in node.names}
        elif isinstance(node, ast.Constant) and isinstance(node.value, str):
            value = node.value.strip()
            last = value.replace("\\", "/").rsplit("/", 1)[-1]
            name = (last[:-3] if last.endswith(".py") else value.rsplit(".", 1)[-1]
                    if re.fullmatch(r"[A-Za-z_][\w.]*", value) else "")
            if name and not name.startswith("test_"):
                found.add(name)
    return found - {""}


def _module_stem(path: str) -> str:
    """The name a file under tests/ is loaded by (a package by its folder)."""
    folder, _, name = path.rpartition("/")
    return folder.rsplit("/", 1)[-1] if name == "__init__.py" else name[:-3]


def _real_client_selection(rev: str) -> tuple[list[str] | None, str]:
    """(the test files the real native client reaches at `rev`, "") or
    (None, why it cannot tell), which needs the full suite."""
    try:
        # -z: a quoted name would otherwise fail the .py filter and vanish.
        names = [n for n in git("ls-tree", "-r", "-z", "--name-only", rev, "--", "tests/")
                 .stdout.split("\0") if n.endswith(".py")]
        blobs = subprocess.run(["git", "cat-file", "--batch"], capture_output=True, check=True,
                               input="".join(f"{rev}:{n}\n" for n in names).encode("utf-8")).stdout
        texts, at = {}, 0
        for name in names:
            end = blobs.index(b"\n", at)
            _, kind, size = blobs[at:end].decode("ascii").split()
            if kind != "blob":
                raise ValueError(f"{name} is a {kind}")
            texts[name] = blobs[end + 1:end + 1 + int(size)].decode("utf-8")
            at = end + 1 + int(size) + 1
        imports = {n: _module_names(t) for n, t in texts.items()}
        # A module elsewhere that names it could hand the client to a test
        # the walk below never sees (this file only reads it).
        found = git("grep", "-l", "-F", REAL_CLIENT_CHANNEL, rev, "--", "*.py", ":!tests/",
                    ":!ops/integrate.py", check=False)
        if found.returncode not in (0, 1):
            raise ValueError(f"git grep exited {found.returncode}")
        outside = [hit.split(":", 1)[-1] for hit in found.stdout.splitlines()]
    except (Refusal, OSError, ValueError, SyntaxError, subprocess.SubprocessError) as exc:
        return None, f"cannot read the tests at {rev[:12]}: {exc}"
    if outside:
        return None, f"{', '.join(outside)} outside tests/ names {REAL_CLIENT_CHANNEL}"
    reached = {n for n, t in texts.items() if REAL_CLIENT_CHANNEL in t}
    while True:
        stems = {_module_stem(n) for n in reached}
        more = {n for n in names if n not in reached and imports[n] & stems}
        if not more:
            break
        reached |= more
    shared = sorted(n for n in reached if n.rsplit("/", 1)[-1] == "conftest.py")
    if shared:
        return None, f"{', '.join(shared)} reaches {REAL_CLIENT_CHANNEL}, so any test may"
    selection = sorted(n for n in reached if _TEST_FILE_RE.fullmatch(n))
    if not selection:
        return None, f"no test file at {rev[:12]} reaches {REAL_CLIENT_CHANNEL}"
    return selection, ""


def _real_client_refusal(why: str, head: str) -> Refusal:
    return Refusal(f"{why}. The suite needs the native client built from its tested head "
                   f"(#1634); rerun on this checkout at {head[:8]} with `{SUITE_COMMAND}`, "
                   "then pass its new result to `open --suite`. The command sets "
                   "PSEUDOLIFE_SUITE_NATIVE_CLIENT=1 and needs at least 8 GB free on the build machine")


def _suite_results_dir() -> Path:
    return Path.home() / ".pseudolife-mcp" / "suite-results"


def _run_remote_suite(head: str, selection: list[str] | None = None) -> int:
    """The batch's full suite (or only `selection`, a Rust-only or Rust and
    documentation batch's, `_suite_scope`) on the remote machine (ops/remote-suite.ps1, this
    checkout's own), with the real native client; its output streams."""
    env = {**os.environ, "PSEUDOLIFE_SUITE_WHERE": "remote",
           "PSEUDOLIFE_SUITE_NATIVE_CLIENT": "1"}
    script = Path(_out("rev-parse", "--show-toplevel")) / "ops" / "remote-suite.ps1"
    try:
        return subprocess.run(["pwsh", "-NoProfile", "-File", str(script), *(selection or [])],
                              env=env).returncode
    except FileNotFoundError:
        raise Refusal("pwsh is not on PATH; ops/remote-suite.ps1 needs PowerShell 7") from None


def suite(args: argparse.Namespace) -> int:
    """Run the built batch's full suite on the remote machine (its head
    travels there as a bundle; nothing is pushed) and name the result for
    `open --suite`."""
    branch, plan, head = _built_batch()
    # A head that did not pass the compile check never opens, so a full suite
    # on it would only spend the remote machine's half hour.
    if plan.rust_check not in RUST_CHECK_OK:
        raise Refusal(f"{_rust_check_refusal(plan)}. The full suite does not run on a "
                      "head that did not pass the Rust compile check")
    scope = _suite_scope(plan)
    if scope.kind and scope.selection is None:
        print(f"integrate: {scope.kind} batch ({scope.why}), but its {scope.tests} cannot be "
              f"selected ({scope.cannot}), so the full suite runs", flush=True)
    elif scope.unsure:
        print(f"integrate: cannot tell whether this batch is {scope.unsure} ({scope.why}), so the full "
              "suite runs", flush=True)
    started = time.time()
    if scope.selection:
        print(f"integrate: {scope.kind} batch; {scope.why}, and the next nightly runs them on master's "
              f"tip. Running only {scope.what} at {head[:12]} on the remote machine, with the "
              "client built from it; the batch head travels as a bundle, nothing is pushed",
              flush=True)
        code = _run_remote_suite(head, scope.selection)
    else:
        print(f"integrate: running {head[:12]}'s full suite on the remote machine, with the "
              "real native client; the batch head travels as a bundle, nothing is pushed",
              flush=True)
        code = _run_remote_suite(head)
    results = sorted((p for p in _suite_results_dir().glob(f"*-remote-{head[:8]}.json")
                      if p.stat().st_mtime >= started - 1), key=lambda p: p.stat().st_mtime)
    if not results:
        print(f"integrate: the suite wrote no result for {head[:12]} (exit {code}); "
              "nothing to give `open`", file=sys.stderr)
        return code or 1
    print(f"integrate: suite exit {code}; its result is {results[-1]}")
    if code == 0:
        if plan.stacked_parent:
            print(f"keep the result for `build --from-stacked {branch}` after the parent merges")
        else:
            print(f"next: python ops/integrate.py open --suite {results[-1]} "
                  "--harness <harness.json>")
    return code


def _same_tree_note(note: str, head: str, source: StackSource | None) -> str:
    if source and head == source.head:
        return f"{note} (same tree `{source.tree}`)"
    return note


def _suite_line(args: argparse.Namespace, head: str, source: StackSource | None = None,
                plan: Plan | None = None) -> str:
    """The "Local full suite" line, from a passing result for exactly `head`
    that ran the real native client built from it: the full suite, or, for a
    Rust-only batch (`plan`), exactly its real-client tests, or, for one of
    Rust and documentation, exactly those and its documents' tests."""
    if args.suite_note:
        if head[:8] not in args.suite_note:
            raise Refusal(f"a --suite-note must name the batch head it ran on "
                          f"(at least `{head[:8]}`) with its machine and result")
        said = args.suite_note.lower()
        if REAL_CLIENT_SAID not in said or "given by the caller" in said:
            raise _real_client_refusal(
                f"a --suite-note must say `{REAL_CLIENT_SAID}` for a client the run "
                "built (the run's own `wsl-suite: real client:` line), and this one "
                "does not", head)
        return f"{args.suite_note} (stated by the operator, not checked)"
    if not args.suite:
        raise Refusal("give the local full suite's result for this head: run "
                      f"`{SUITE_COMMAND}` (it runs `ops/remote-suite.ps1`) and give "
                      "`--suite <~/.pseudolife-mcp/suite-results/*.json>`, or "
                      "`--suite-note \"<machine role, commit, result>\"` for a run "
                      "that wrote no JSON")
    try:
        # utf-8-sig: Windows PowerShell 5 writes the result with a BOM.
        result = json.loads(Path(args.suite).read_text(encoding="utf-8-sig"))
    except (OSError, ValueError) as exc:
        raise Refusal(f"cannot read the suite result {args.suite}: {exc}") from None
    if not isinstance(result, dict):
        raise Refusal("the suite result is not a JSON object; give the result `suite` wrote")
    batch_head = head
    if source and result.get("commit") == source.head:
        head = source.head
    if result.get("commit") != head:
        alternative = f" or the verified stacked head {source.head[:12]}" if source else ""
        raise Refusal(f"the suite result tested {str(result.get('commit'))[:12]}, "
                      f"not this batch head {head[:12]}{alternative}; run the suite on this checkout")
    if "args" not in result:
        raise Refusal("the suite result does not record its pytest arguments "
                      "(written by an older ops/remote-suite.ps1), so it cannot "
                      "show a full run; rerun it, or give `--suite-note`")
    scope = None
    if result["args"]:
        scope = _suite_scope(plan, head) if plan else SuiteScope()
        if scope.selection is None or result["args"] != scope.selection:
            nor = (f" nor exactly this Rust-only batch's {scope.clients} real-client test files"
                   if scope.kind == RUST_ONLY else
                   f" nor exactly this {scope.kind} batch's {scope.count}") if scope.selection else ""
            raise Refusal(f"the suite result is a selected run ({result['args']}), not "
                          f"the full suite{nor}"
                          f"; run `{SUITE_COMMAND}` on this checkout, which picks the run")
    if result.get("exit_code") != 0:
        raise Refusal(f"the suite failed on this head (exit {result.get('exit_code')}: "
                      f"{result.get('summary')}); bisect locally and drop the culprit")
    real = result.get("real_client")
    if real is not True:
        raise _real_client_refusal(
            "the suite result does not record the real native client"
            if real is None else "the suite result ran without the real native client", batch_head)
    if result.get("real_client_commit") != head:
        raise _real_client_refusal(
            f"the suite result's native client was built from "
            f"{str(result.get('real_client_commit'))[:12]}; expected the suite's tested head "
            f"{head[:12]}", batch_head)
    note = (f"passed at `{head}` on {result.get('machine', 'an unnamed machine')}, "
            f"with the real native client built from it: {result.get('summary', '')}")
    if scope:
        note = (f"{scope.note}: {scope.why}; its {scope.clients} real-client test files"
                + (f" and {scope.readers} document test targets" if scope.kind == RUST_DOCS else "")
                + f" {note}")
    return _same_tree_note(note, head, source)


def _gate_result_line(path: str | None, head: str, source: StackSource | None = None) -> str:
    """Accept a completed harness run of the entire required selection at this head."""
    kind, name, role = HARNESS_RESULT_KIND, "harness", HARNESS_ROLE
    recipe = _harness_recipe(head)
    command, selection = recipe.display(), recipe.record()
    again = f"run `python ops/integrate.py {name}` and give `open --{name} <result.json>` for {head[:8]}"
    if not path:
        raise Refusal(f"give the {name} result: {again}")
    try:
        result = json.loads(Path(path).read_text(encoding="utf-8-sig"))
    except (OSError, ValueError) as exc:
        raise Refusal(f"cannot read the {name} result: {exc}; {again}") from None
    if not isinstance(result, dict) or result.get("kind") != kind:
        raise Refusal(f"this is not a result `{name}` wrote; {again}")
    if source and result.get("commit") == source.head:
        head = source.head
    if result.get("commit") != head:
        raise Refusal(f"the {name} result tested {result.get('commit')}, not this batch head; {again}")
    if result.get("command") != command or result.get("selection") != selection:
        raise Refusal(f"the {name} result ran another selection; {again}")
    if result.get("machine") != role:
        raise Refusal(f"the {name} result names no known dev machine role for this gate; expected {role}; {again}")
    try:
        started, ended = [dt.datetime.fromisoformat(result[key]) for key in ("started", "ended")]
        if started.tzinfo is None or ended.tzinfo is None or ended < started:
            raise ValueError("invalid order or missing timezone")
    except (KeyError, TypeError, ValueError):
        raise Refusal(f"the {name} result lacks valid run timestamps; {again}") from None
    if result.get("exit_code") is None:
        raise Refusal(f"the {name} did not run ({result.get('not_run')}); {again}")
    summary = result.get("summary")
    passed = re.search(r"\b([1-9]\d*) passed\b", summary) if isinstance(summary, str) else None
    failed = isinstance(summary, str) and re.search(r"\b0*[1-9]\d*\s+(failed|errors?)\b", summary)
    skipped = isinstance(summary, str) and re.search(r"\b[1-9]\d* skipped\b", summary)
    if (type(result.get("exit_code")) is int and result["exit_code"] == 0 and skipped
            and not passed and not failed and not result.get("not_run")):
        # A clean exit whose summary shows only skips is a selection or
        # prerequisite problem, not a culprit to bisect. Anything else
        # without a pass count is malformed evidence and refused below.
        raise Refusal(f"the {name} passed no case at {head[:12]}: every case skipped ({summary}); "
                      f"inspect its selection and prerequisites, then {again}")
    if (type(result.get("exit_code")) is int and result["exit_code"] == 0
            and not passed and not failed and not result.get("not_run")):
        # A clean exit without a recognisable count is incomplete evidence,
        # not a member to drop.
        raise Refusal(f"the {name} result at {head[:12]} records no pass count "
                      f"({summary or 'no summary'}); {again}")
    if (type(result.get("exit_code")) is not int or result["exit_code"] != 0 or not passed
            or result.get("not_run") or failed):
        raise Refusal(f"the {name} failed at {head[:12]} (exit {result.get('exit_code')}: {summary}); bisect and drop the culprit")
    return _same_tree_note(f"passed at `{head}` on the {role}: {summary}", head, source)


def _refuse_red_members(plan: Plan) -> None:
    """Refuse when a merged member's own CI turned red after `build`: a
    known failure the batch would carry, and recheck snapshot admission.
    A moved head with required snapshot evidence needs a fresh build."""
    for m in plan.merged:
        if m.snapshot_required is None and _has_snapshot_selector(plan.base_sha):
            if _base_has_snapshot_admission(plan.base_sha):
                raise Refusal("the plan lacks the base builder's snapshot admission; rebuild the batch")
        view = json.loads(gh("pr", "view", str(m.number), "--json",
                             "headRefOid,statusCheckRollup"))
        if m.snapshot_required is None and _has_snapshot_selector(plan.base_sha):
            # The batch can carry the first admission-aware opener while
            # its master's builder still writes plans without these fields.
            m.snapshot_required, why = _snapshot_requirement(m, plan.base_sha,
                                                             view.get("statusCheckRollup"))
            if m.snapshot_required is None:
                raise Refusal(f"#{m.number}: {why}; nothing was opened, fix the cause and retry open")
        if view["headRefOid"] != m.sha:
            if plan.stacked_source:
                raise Refusal(f"#{m.number}'s head moved since the stacked rebuild; build and gate normally")
            if m.snapshot_required or m.snapshot_ci_skip:
                raise Refusal(f"#{m.number}'s head moved since snapshot admission; rebuild the batch")
            continue
        checks, why = _checks_why(view.get("statusCheckRollup"))
        if checks == "unverified":
            raise Refusal(f"#{m.number} on {m.sha[:12]}: {why}, so a timeout or a "
                          "failure is not ruled out; nothing was opened: run `open` "
                          "again once that read succeeds")
        if checks == "failing":
            raise Refusal(f"#{m.number}'s own CI is now failing on {m.sha[:12]}, a known "
                          "failure this batch would carry. Drop it: switch back with "
                          f"`git switch --detach {REMOTE}/{BASE}`, remove the local "
                          "branch and build again (it sits out while its head is red)")
        if m.snapshot_ci_skip and m.snapshot_required is False:
            # A rerun since `build` may have run the Rust lanes after all.
            skip, why = _scope_skip(m.sha, view.get("statusCheckRollup"))
            if skip == "ran":
                m.snapshot_required, m.snapshot_ci_skip = True, False
            elif skip != "skipped":
                raise Refusal(f"#{m.number}: {why}; nothing was opened")
        state, why = _snapshot_state(m.sha, view.get("statusCheckRollup"),
                                     m.snapshot_required if m.snapshot_required is not None else False)
        m.snapshot, m.snapshot_why = state, why
        if state in ("failing", "pending", "unverified"):
            raise Refusal(f"#{m.number}: {why}; nothing was opened, retry once the exact replay passes")


def _built_batch() -> tuple[str, Plan, str]:
    """The batch `build` left on this checkout: (branch, plan, head), or a
    refusal naming what to do."""
    if _out("status", "--porcelain", "--untracked-files=no"):
        raise Refusal("the checkout has uncommitted changes to tracked files; "
                      "nothing is fixed inside a batch")
    branch = git("symbolic-ref", "-q", "--short", "HEAD", check=False).stdout.strip()
    stacked = STACKED_RE.fullmatch(branch)
    plan = Plan.load(branch) if BATCH_RE.fullmatch(branch) or stacked else None
    if plan is None:
        raise Refusal(f"this checkout is not on a batch `build` left here "
                      f"({branch or 'detached HEAD'}); run `python ops/integrate.py "
                      "build` first")
    head = _out("rev-parse", "HEAD")
    if head != plan.head:
        raise Refusal(f"{branch} moved from {plan.head[:12]} to {head[:12]} after "
                      "build; nothing is fixed inside a batch, so rebuild it")
    if stacked:
        _require_clean_stack(Path.cwd())
        if not plan.stacked_parent or not _is_ancestor(plan.bundle_base, plan.base_sha):
            raise Refusal(f"{branch}'s plan lacks its published bundle base; rebuild with --stacked")
    return branch, plan, head

def harness(args: argparse.Namespace) -> int:
    branch, plan, head = _built_batch()
    if plan.rust_check not in RUST_CHECK_OK:
        raise Refusal(_rust_check_refusal(plan))
    kind, name, config, role = HARNESS_RESULT_KIND, "harness", RUST_CHECK_REMOTE, HARNESS_ROLE
    recipe = _harness_recipe(head)
    command, selection = recipe.display(), recipe.record()
    cfg, cause = _remote_config(config, (role,), role)
    if not cfg:
        raise Refusal(f"{cause or 'no dev machine configured'}; configure {config.name} (docs/dev/dev-machines.md); no local fallback")
    script = RUST_HARNESS_REMOTE_SCRIPT
    if not script or not DATABASE_LOCK_SCRIPT:
        raise Refusal(f"the {name} far half or its lock helper is missing from this checkout")
    # Ship the helper already read by this controller, not one loaded
    # from the remote checkout after it changes to the batch head.
    helper = base64.b64encode(DATABASE_LOCK_SCRIPT.encode("utf-8")).decode("ascii")
    script = script.replace('# LOAD_DATABASE_LOCK',
        f". ([scriptblock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{helper}'))))")
    params = " -PytestArgs @(" + ", ".join(_ps_literal(p) for p in recipe.commands[0].paths) + ")"
    unit_commands = base64.b64encode(json.dumps(selection[1:]).encode("utf-8")).decode("ascii")
    params += " -UnitCommands " + _ps_literal(unit_commands)
    requirements = base64.b64encode(json.dumps(recipe.requirements).encode("utf-8")).decode("ascii")
    params += " -ExtraRequirements " + _ps_literal(requirements)
    params += f" -LockWaitSeconds {args.lock_wait_seconds}"
    params += f" -DatabaseTurnWaitSeconds {args.database_turn_wait_seconds}"
    started = dt.datetime.now().astimezone()
    SUITE_RESULTS.mkdir(parents=True, exist_ok=True)
    stem = SUITE_RESULTS / f"{started:%Y%m%d-%H%M%S-%f}-{name}-{head[:8]}"
    log = stem.with_suffix(".log")
    print(f"integrate: {name} at {head[:12]} on the {role}; bundle only, nothing pushed", flush=True)
    print(f"log {log}", flush=True)
    code, cause, lines = _remote_far(plan, cfg, script, kind, params,
                                   RUST_HARNESS_REMOTE_TIMEOUT, log_path=log)
    summary = "; ".join(m.group(1) for m in map(PYTEST_SUMMARY_RE.match, lines) if m)
    log.write_text("\n".join(lines) + "\n", encoding="utf-8")
    result = {"kind": kind, "machine": role, "commit": head, "branch": branch,
              "command": command, "selection": selection, "exit_code": code,
              "not_run": cause or None, "summary": summary, "started": started.isoformat(),
              "ended": dt.datetime.now().astimezone().isoformat(), "log": str(log)}
    out = stem.with_suffix(".json")
    out.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(f"{name}: {summary or cause or 'no summary'}\nresult {out}\nlog {log}", flush=True)
    return code if code is not None else 3


def open_(args: argparse.Namespace) -> int:
    if _out("status", "--porcelain", "--untracked-files=no"):
        raise Refusal("the checkout has uncommitted changes to tracked files; "
                      "nothing is fixed inside a batch")
    branch = git("symbolic-ref", "-q", "--short", "HEAD", check=False).stdout.strip()
    if branch.startswith(STACKED_PREFIX):
        raise Refusal(f"{branch} is for local gates only; after its parent merges, run "
                      f"`build --from-stacked {branch}` from current master")
    plan = Plan.load(branch) if BATCH_RE.match(branch) else None
    if plan is None:
        raise Refusal(f"this checkout is not on a batch `build` left here "
                      f"({branch or 'detached HEAD'}); run `python ops/integrate.py "
                      "build` first")
    if plan.branch != branch:
        raise Refusal(f"the plan for {branch} names {plan.branch}; rebuild from {REMOTE}/{BASE}")
    head = _out("rev-parse", "HEAD")
    if head != plan.head:
        raise Refusal(f"{branch} moved from {plan.head[:12]} to {head[:12]} after "
                      "build; nothing is fixed inside a batch, so rebuild it")
    frozen = _batch_freeze_refusal(plan)
    if frozen:
        raise Refusal(frozen)
    open_prs = _open_batches()
    others = [(n, name) for n, name, _, _ in open_prs if name != plan.branch]
    if others:
        raise Refusal("a batch is already open: " + ", ".join(
            f"#{n} ({name})" for n, name in others))
    # A rerun after a failure past the push resumes: this branch's own pull
    # request is the one to finish, not a second batch, but only while it
    # still points at the head the suite passed on. Once it is open, a moved
    # master is its CI's concern, so the base check applies only before then.
    own = [(n, u, sha) for n, name, u, sha in open_prs if name == plan.branch]
    # The compile check is judged before the suite result, so a batch that
    # did not pass it is refused for that (`suite` does not run on it), not
    # for a missing suite result. Before the push only: a batch already open
    # resumes, as one opened from a plan that predates the check must.
    if not own and plan.rust_check not in RUST_CHECK_OK:
        raise Refusal(_rust_check_refusal(plan))
    if plan.stacked_source:
        _require_clean_stack(Path.cwd())
    source = _check_stack_reuse(plan)
    _, _, after_drop = _after_drop_rulings(None, None, [], plan)
    skipped = after_drop[0] if after_drop else ""
    # The fast path waives absent suite evidence, never evidence of a known
    # failure; a Rust-only batch gives its real-client run's result.
    absent = args.suite is None and args.suite_note is None
    waived = skipped if absent else None
    suite = waived or _suite_line(args, head, source, plan)
    harness = (skipped if skipped and args.harness is None
               else _gate_result_line(args.harness, head, source))
    if plan.after_drop:
        print(f"integrate: opening {plan.branch} after a drop, relying on:\n"
              + "\n".join(_after_drop_lines(plan.after_drop)))
    text = body(plan, suite, harness)
    url = None
    if own:
        number, url, sha = own[0]
        if sha != plan.head:
            raise Refusal(f"#{number} is open from {plan.branch} at {sha[:12]}, not "
                          f"the built head {plan.head[:12]}; check it by hand")
    else:
        git("fetch", "-q", REMOTE, BASE)
        if _out("rev-parse", f"{REMOTE}/{BASE}") != plan.base_sha:
            raise Refusal(f"{REMOTE}/{BASE} moved since {branch} was built; switch "
                          f"back with `git switch --detach {REMOTE}/{BASE}`, remove "
                          "the local branch and build again")
        # `build` regenerates the census; this catches a plan built without it.
        if (_census_inputs(plan.base_sha) is not None
                and _census_ci_fails(Path(_out("rev-parse", "--show-toplevel")), plan)):
            raise Refusal(f"CI's producer census check would fail on {plan.head[:12]}: "
                          "the census is stale on the batch head. Switch back with "
                          f"`git switch --detach {REMOTE}/{BASE}`, remove the local "
                          "branch and build again, which regenerates it")
        _refuse_red_members(plan)
    if url is None:
        try:
            git("push", "-q", "-u", REMOTE, plan.branch)
        except Refusal as exc:
            raise Refusal(f"{exc}\nNothing was pushed or commented on; fix the push "
                          "and rerun `open`.") from None
        try:
            url = gh("pr", "create", "--base", BASE, "--head", plan.branch,
                     "--title", plan.title, "--body-file", "-", input=text).strip()
        except Refusal as exc:
            raise Refusal(
                f"{exc}\n{plan.branch} is pushed, and no dropped member was "
                "commented on; rerun `open` with the same arguments once gh "
                "works (it finds the pull request if this one was opened).") from None
        print(f"opened {url}: {plan.title}")
    else:
        print(f"resuming {url}: {plan.title}")
    # `merge` reads the plan to know which pull request is the batch.
    plan.pr = int(url.rstrip("/").rsplit("/", 1)[-1])
    plan.save()
    try:
        _report_drops(plan, url, False, persist=True)
    except Refusal as exc:
        raise Refusal(f"{exc}\nThe batch pull request is open at {url}; rerun "
                      "`open` with the same arguments to finish reporting the "
                      "dropped members.") from None
    print(f"Once its CI is green and it has its review: python ops/integrate.py "
          f"merge   (on this checkout; it merges #{plan.pr} and nothing else)")
    return 0


def _report_drops(plan: Plan, url: str | None, dry_run: bool, *,
                  persist: bool = False) -> None:
    """Comment on each conflicting member and remove its label. With
    `persist`, each step done is saved to the plan, so a rerun of `open`
    after a failure here repeats nothing."""
    for d in plan.dropped:
        if not d.comment or (d.commented and d.unlabelled):
            continue
        if url or dry_run:
            where = f"Left out of integration batch `{plan.branch}`" + (
                f" ({url})" if url else "")
        else:
            where = "Could not join an integration batch"
        text = (f"{where}: merging this head (`{d.member.sha}`) "
                f"{d.reason}. `ops/integrate.py` removed the `{plan.label}` label; "
                "nothing was changed on this branch.")
        if dry_run:
            print(f"would comment on #{d.member.number} and remove `{plan.label}`:"
                  f"\n  {text}")
            continue
        # An author may push a fix and relabel while the batch suite runs;
        # the drop is about the head that collided, so a moved head keeps
        # its label and gets no comment.
        current = json.loads(gh("pr", "view", str(d.member.number), "--json",
                                "headRefOid"))["headRefOid"]
        if current != d.member.sha:
            print(f"#{d.member.number} moved to {current[:12]} since the build; "
                  f"left its `{plan.label}` label and posted nothing")
            d.commented = d.unlabelled = True
            if persist:
                plan.save()
            continue
        if not d.commented:
            gh("pr", "comment", str(d.member.number), "--body-file", "-", input=text)
            d.commented = True
            if persist:
                plan.save()
        gh("pr", "edit", str(d.member.number), "--remove-label", plan.label)
        d.unlabelled = True
        if persist:
            plan.save()


def _merge_plan() -> Plan:
    """The plan of the batch `open` published from this checkout."""
    branch = git("symbolic-ref", "-q", "--short", "HEAD", check=False).stdout.strip()
    plan = Plan.load(branch) if branch else None
    if plan is None:
        raise Refusal(f"this checkout holds no batch plan ({branch or 'detached HEAD'}); "
                      "run `merge` on the checkout where `build` and `open` ran, which "
                      "stays on the batch branch. A batch opened before `open` kept its "
                      "plan has none: the maintainer merges it by hand after the checks "
                      "in docs/dev/merge-batches.md (\"Merging it\"), or close it and "
                      "build again. For an independent docs-only pull request, use `merge-docs`")
    if not branch.startswith(PREFIX) or not plan.branch.startswith(PREFIX):
        raise Refusal(f"{branch} is not an `{PREFIX}` batch branch; run `merge` from the "
                      "batch checkout, or use `merge-docs` for an independent docs-only PR")
    if plan.branch != branch:
        raise Refusal(f"the plan found for {branch} is for {plan.branch}; nothing was "
                      "merged. Run `merge` on the checkout where that batch was built "
                      "and opened")
    if not plan.pr:
        raise Refusal(f"{plan.branch} was built but not published; run `python "
                      "ops/integrate.py open` first, then wait for its CI")
    return plan


def _check_key(check: dict) -> tuple:
    """What makes two rollup entries runs of the same check: a CheckRun's
    workflow and name, a StatusContext's context."""
    if check.get("__typename") == "StatusContext" or "context" in check:
        return ("status", check.get("context", ""))
    return ("check", check.get("workflowName", ""), check.get("name", ""))


def _standing_failures(rollup: list[dict] | None) -> list[dict]:
    """The failed runs no later verdict of the same check has replaced: a
    run that started after the failure and finished passing or failing.
    An unfinished run replaces nothing (it may yet fail, and admission
    admits a pending head), nor does a cancelled or skipped one (no
    verdict), nor one that started at the same time, nor any run when
    either start time is missing or the check has no name."""
    runs = rollup or []

    def replaces(other: dict, failure: dict) -> bool:
        key = _check_key(failure)
        return (other is not failure and _check_key(other) == key and bool(key[-1])
                and not _unfinished(other) and _check_state(other) not in (CANCELLED, "SKIPPED")
                and bool(_when(failure)[0]) and bool(_when(other)[0])
                and _when(other)[0] > _when(failure)[0])

    return [check for check in runs if _check_state(check) in FAILED
            and not any(replaces(other, check) for other in runs)]


def _latest_checks(rollup: list[dict] | None) -> list[dict]:
    """The latest result of each check, so a rerun that superseded a failure
    counts: a CheckRun is keyed by workflow and name, a StatusContext by its
    context. An unfinished run always wins, since a queued rerun may carry
    no start time yet and must not lose to the older result it replaces;
    among finished runs the later start (then completion) wins, list order
    on a tie."""
    latest: dict[tuple, dict] = {}
    for check in rollup or []:
        key = _check_key(check)
        held = latest.get(key)
        if held is None or _unfinished(check) or (
                not _unfinished(held) and _when(check) >= _when(held)):
            latest[key] = check
    return list(latest.values())


def _unfinished(check: dict) -> bool:
    if check.get("__typename") == "StatusContext" or "context" in check or (
            "status" not in check):
        return (check.get("state") or "").upper() in ("", "PENDING", "EXPECTED")
    return ((check.get("status") or "").upper() != "COMPLETED"
            or not check.get("conclusion"))


def _when(check: dict) -> tuple[str, str]:
    return (check.get("startedAt") or "", check.get("completedAt") or "")


def _merge_checks(rollup: list[dict] | None,
                  ignore=lambda key: False) -> tuple[list[str], list[str]]:
    """(red, waiting) for a batch head: every latest check must have finished
    as SUCCESS, SKIPPED or NEUTRAL, and each required lane must be among
    them. Any other conclusion (STALE and TIMED_OUT included) is red. A
    check whose key `ignore` accepts is left out."""
    red, waiting, names = [], [], set()
    for check in _latest_checks(rollup):
        if ignore(_check_key(check)):
            continue
        name = _check_name(check)
        names.add(name)
        if check.get("__typename") == "StatusContext" or "context" in check or (
                "status" not in check):
            state = (check.get("state") or "").upper()
            if state in ("", "PENDING", "EXPECTED"):
                waiting.append(name)
            elif state != "SUCCESS":
                red.append(f"{name} ({state})")
            continue
        conclusion = (check.get("conclusion") or "").upper()
        if (check.get("status") or "").upper() != "COMPLETED" or not conclusion:
            waiting.append(name)
        elif conclusion not in PASSING:
            red.append(f"{name} ({conclusion})")
    waiting += [f"{name} (not reported yet)" for name in REQUIRED_CHECKS
                if name not in names]
    return red, waiting


def _refuse_unmergeable(plan: Plan, view: dict, *,
                        defer_scanning: bool = False) -> list[str] | None:
    """Refuse unless the pull request is this plan's batch at the built head,
    with every check finished and none failed, and master not past it. A
    batch built after a drop waits only for what it cannot carry, and its
    report (what was carried, what passed here) is returned.

    With `defer_scanning`, a red `CodeQL` result from code scanning is judged
    last: when every other gate passes, CodeScanningRed is raised instead of
    an ordinary refusal, so `merge` may dismiss alerts in test code."""
    n = plan.pr
    head_ref = view.get("headRefName", "")
    if (head_ref != plan.branch or not head_ref.startswith(PREFIX)
            or view.get("isCrossRepository")):
        raise Refusal(f"#{n} comes from {head_ref or 'an unknown branch'}"
                      f"{' in a fork' if view.get('isCrossRepository') else ''}, not "
                      f"this batch's {plan.branch}; nothing was merged. Find the batch's "
                      f"pull request with `gh pr list --head {plan.branch}`, and rerun "
                      "`open` with the same arguments to record it")
    if view.get("baseRefName") != BASE:
        raise Refusal(f"#{n} targets {view.get('baseRefName')}, not {BASE}; a batch "
                      f"merges into {BASE} only. Close it and build again")
    if view.get("state") != "OPEN":
        raise Refusal(f"#{n} is {str(view.get('state')).lower()}, not open; nothing "
                      "to merge. Switch back with `git switch --detach "
                      f"{REMOTE}/{BASE}`, remove the local branch and build again")
    if view.get("headRefOid") != plan.head:
        raise Refusal(f"#{n}'s head is {str(view.get('headRefOid'))[:12]}, not the head "
                      f"`build` made and the suite passed on ({plan.head[:12]}); nothing "
                      f"is fixed inside a batch. Close #{n}, switch back with `git switch "
                      f"--detach {REMOTE}/{BASE}`, remove the local branch and build "
                      "again (a batch forwarded under the `merge-forward` skill is the "
                      "maintainer's to merge)")
    scanning = _code_scanning_red(view.get("statusCheckRollup")) if defer_scanning else []
    red, waiting = _merge_checks(view.get("statusCheckRollup"))
    others = (_merge_checks(view.get("statusCheckRollup"), _code_scanning_result)[0]
              if scanning else red)
    if others:
        raise Refusal(f"CI failed on #{n} at {plan.head[:12]}: {', '.join(red)}. Nothing "
                      "is fixed inside a batch: a Windows-only failure with a "
                      "non-deterministic signature gets one rerun on the current merge "
                      "ref naming the test and its flake issue (open one if none exists); "
                      "a second or deterministic Windows-only failure goes to the Windows "
                      "dev VM (CLAUDE.md \"Dev machines\"); otherwise drop the member the "
                      "failing job covers, or bisect, then close the batch and build "
                      "again (docs/dev/merge-batches.md, \"Validating it\")")
    report = None
    if plan.after_drop:
        # A failure whose rerun is still running stays a failure here: the
        # latest run alone would read as pending, and pending can be carried.
        standing = sorted({_check_name(c) for c in
                           _after_drop_standing(view.get("statusCheckRollup"))
                           if not (scanning and _code_scanning_result(_check_key(c)))})
        if standing:
            raise Refusal(f"CI failed on #{n} at {plan.head[:12]} ({', '.join(standing)}) "
                          "and no finished rerun has replaced the failure; a batch built "
                          "after a drop never carries past a failure on its own head. Wait "
                          "for the rerun to finish, then rerun `python ops/integrate.py "
                          "merge`")
        waiting, report, notes = _after_drop_merge(plan, view, defer_scanning=bool(scanning))
        if waiting:
            raise Refusal(f"CI on #{n} has not finished what a batch after a drop cannot "
                          f"carry ({', '.join(waiting)}): `{AFTER_DROP_TEST}` and CodeQL's "
                          "checks must pass on this head, and only another job that succeeded "
                          f"on the closed batch's head (#{plan.after_drop['batch']}) is "
                          f"carried ({AFTER_DROP_DOC}); "
                          "rerun `python ops/integrate.py merge` once they finish"
                          + "".join(f". {note}" for note in notes))
    if waiting:
        raise Refusal(f"CI on #{n} has not finished ({', '.join(waiting)}); wait for "
                      "every check, the required lanes included, to complete, then rerun "
                      "`python ops/integrate.py merge`")
    git("fetch", "-q", REMOTE, BASE)
    master = _out("rev-parse", f"{REMOTE}/{BASE}")
    if (master != plan.base_sha and git("merge-base", "--is-ancestor", master,
                                        plan.head, check=False).returncode != 0):
        raise Refusal(f"{REMOTE}/{BASE} moved since {plan.branch} was built "
                      f"({plan.base_sha[:12]} -> {master[:12]}) and #{n}'s head does not "
                      f"contain it, so its CI did not test what {BASE} would get. Close "
                      f"#{n}, switch back with `git switch --detach {REMOTE}/{BASE}`, "
                      "remove the local branch and build the next batch; only the "
                      "`merge-forward` skill's exceptions let it merge instead, and that "
                      "merge is the maintainer's")
    if scanning:
        raise CodeScanningRed(
            f"code scanning's CodeQL result is {_check_state(scanning[0]).lower()} on #{n} at "
            f"{plan.head[:12]}, and every other check passed")
    return report


def _on_master(sha: str, number: int, commit: str) -> bool:
    """Is `sha` reachable from the merge commit or master? Fetches the
    member's head first when this checkout lacks it (a push after `build`)."""
    if git("cat-file", "-e", f"{sha}^{{commit}}", check=False).returncode != 0:
        git("fetch", "-q", REMOTE, f"pull/{number}/head", check=False)
    tips = [t for t in (commit, f"{REMOTE}/{BASE}") if t
            and git("cat-file", "-e", f"{t}^{{commit}}", check=False).returncode == 0]
    return any(git("merge-base", "--is-ancestor", sha, tip, check=False).returncode == 0
               for tip in tips)


def _confirm_members(plan: Plan, commit: str) -> list[tuple[Member, str, str]]:
    """Report each member against its current head, asking GitHub again for
    up to MEMBER_WAIT_SECONDS while one sits on master unmarked. Returns the
    members not confirmed: (member, state, head) whose head is the one the
    batch carried and yet is not on master."""
    deadline = _clock() + MEMBER_WAIT_SECONDS
    pending = list(plan.merged)
    unconfirmed = []
    while pending:
        git("fetch", "-q", REMOTE, BASE, check=False)
        last = _clock() >= deadline
        waiting = []
        for m in pending:
            view = json.loads(gh("pr", "view", str(m.number), "--json",
                                 "state,headRefOid"))
            state, head = view.get("state", ""), view.get("headRefOid", "")
            if state == "MERGED":
                print(f"  #{m.number} MERGED {m.title}")
            elif _on_master(head, m.number, commit):
                if state == "OPEN" and not last:
                    waiting.append(m)   # GitHub marks it merged shortly
                else:
                    print(f"  #{m.number} {state.lower()}: its head {head[:12]} is in "
                          f"{BASE}; GitHub has not marked it merged - {m.title}")
            elif head != m.sha:
                print(f"  #{m.number} {state.lower()}: has commits after the batch "
                      f"({head[:12]}, the batch carried {m.sha[:12]}); it keeps its "
                      "label and joins a later batch")
            elif last:
                unconfirmed.append((m, state, head))
            else:
                waiting.append(m)
        pending = waiting
        if pending:
            _sleep(MEMBER_POLL_SECONDS)
    return unconfirmed


def _merge_checked(plan: Plan, view: dict, report: list[str] | None, reread: bool,
                   dismissed: list[str]) -> None:
    """The last checks before the click, and the click: `report` is
    _refuse_unmergeable's reading of `view`, which `reread` says to take
    again (on the code-scanning path); `dismissed` what this run dismissed."""
    n = plan.pr
    if reread:
        report = _refuse_unmergeable(plan, view)
    frozen = _batch_freeze_refusal(plan)
    if frozen:
        raise Refusal(frozen)
    # Every alert dismissed as used in tests, by `merge` or by hand, must
    # still be test code at the batch head (issue #2201).
    _refuse_outlived_test_dismissals(
        plan, done="nothing was merged" if dismissed else "nothing was dismissed or merged")
    if not report:
        # The audit took several calls: every check read again before the
        # click (the report path below reads them again itself).
        view = json.loads(gh("pr", "view", str(n), "--json",
                             "headRefName,headRefOid,baseRefName,state,"
                             "isCrossRepository,statusCheckRollup"))
        _refuse_unmergeable(plan, view)
    if report:
        # Every check read again just before the comment and the click,
        # which pins the head; the comment says what this read found.
        view = json.loads(gh("pr", "view", str(n), "--json",
                             "headRefName,headRefOid,baseRefName,state,"
                             "isCrossRepository,statusCheckRollup"))
        report = _refuse_unmergeable(plan, view)
        text = "\n".join(report)
        print(text)
        gh("pr", "comment", str(n), "--body-file", "-", input=text + "\n")
        # And once more after the comment, just before the click: a check
        # that turned red while it was posted refuses the merge.
        view = json.loads(gh("pr", "view", str(n), "--json",
                             "headRefName,headRefOid,baseRefName,state,"
                             "isCrossRepository,statusCheckRollup"))
        _refuse_unmergeable(plan, view)
    try:
        gh("pr", "merge", str(n), "--merge", "--admin",
           "--match-head-commit", plan.head)
    except Refusal as exc:
        raise Refusal(f"{exc}\nIf #{n} still reads open, nothing was merged: fix the "
                      "cause and rerun `merge`; if it merged, rerun `merge` to "
                      "confirm its members") from None


def merge(args: argparse.Namespace) -> int:
    plan = _merge_plan()
    n = plan.pr
    view = json.loads(gh("pr", "view", str(n), "--json",
                         "headRefName,headRefOid,baseRefName,state,"
                         "isCrossRepository,statusCheckRollup"))
    if view.get("state") == "MERGED" and view.get("headRefName") == plan.branch:
        # A rerun after the merge went through: only the confirmation is left.
        print(f"#{n} is already merged; confirming its members")
    else:
        dismissed: list[str] = []
        reread = False
        try:
            report = _refuse_unmergeable(plan, view, defer_scanning=True)
        except CodeScanningRed as red:
            # Only code scanning's result stands between the batch and its
            # merge: dismiss its alerts when every one is test code.
            frozen = _batch_freeze_refusal(plan)
            if frozen:
                raise Refusal(frozen) from None
            print(f"{red}; judging its open alerts")
            view, dismissed = _dismiss_test_alerts(plan)
            report, reread = None, True
        try:
            _merge_checked(plan, view, report, reread, dismissed)
        except Exception as exc:
            if not dismissed:
                raise
            # Every exit after a dismissal names what was dismissed: those
            # alerts stay dismissed, and the batch's comment lists them.
            raise _named_dismissals(exc, n, dismissed, True) from (
                None if isinstance(exc, Refusal) else exc)
    after = json.loads(gh("pr", "view", str(n), "--json", "state,mergeCommit"))
    if after.get("state") != "MERGED":
        print(f"integrate: `gh pr merge` returned, but #{n} reads "
              f"{after.get('state')}; check it on GitHub, then rerun `merge`",
              file=sys.stderr)
        return 1
    commit = (after.get("mergeCommit") or {}).get("oid", "")
    print(f"merged #{n} into {BASE} as {commit or '<merge commit unknown>'}")
    unconfirmed = _confirm_members(plan, commit)
    for m, state, head in unconfirmed:
        print(f"integrate: #{m.number} reads {state.lower()} and its head {head[:12]}, "
              f"the one this batch carried, is not on {REMOTE}/{BASE} yet; check #{n}'s "
              f"merge commit on GitHub, then rerun `merge` to confirm again",
              file=sys.stderr)
    if unconfirmed:
        return 1
    Plan.path(plan.branch).unlink(missing_ok=True)
    print("Next:\n"
          f"  1. Watch CI on master at {commit[:12] or 'the merge commit'}: `gh run list "
          f"--branch {BASE} --commit {commit or '<merge commit>'}`. A red run gets a "
          "revert or fix pull request, landed as a batch of one.\n"
          f"  2. Free this checkout: `git switch --detach {REMOTE}/{BASE}` after a "
          f"`git fetch`, then `git branch -D {plan.branch}`.")
    return 0


DOCS_SCOPE = "rust/ci/docs_scope.py"
DOCS_SCOPE_FILES = (DOCS_SCOPE, CI_SCOPE_CODE, "ops/ci_batch_passed.py", CENSUS)


def _docs_pr_view(number: int) -> dict:
    view = json.loads(gh("pr", "view", str(number), "--json",
                         "state,isDraft,baseRefName,baseRefOid,headRefName,headRefOid,"
                         "mergeable,mergeStateStatus,statusCheckRollup"))
    if view.get("state") != "OPEN":
        raise Refusal(f"#{number} is {str(view.get('state')).lower()}; name an open docs PR")
    if view.get("isDraft") is not False:
        raise Refusal(f"#{number} is a draft; mark it ready for review first")
    if view.get("baseRefName") != BASE:
        raise Refusal(f"#{number} targets {view.get('baseRefName')}; retarget it to {BASE} first")
    if (view.get("headRefName") or "").startswith(PREFIX):
        raise Refusal(f"#{number} has an integration branch name; use `merge` for a batch, "
                      "or move an ordinary pull request to a docs branch")
    if view.get("mergeable") == "CONFLICTING":
        raise Refusal(f"#{number} conflicts with {BASE}; resolve the conflict in the PR first")
    if view.get("mergeable") != "MERGEABLE":
        raise Refusal(f"GitHub has not reported mergeability for #{number}; wait for it and retry")
    red, waiting = _merge_checks(view.get("statusCheckRollup"))
    if red:
        raise Refusal(f"CI failed on #{number}: {', '.join(red)}; fix the failing checks and retry")
    if waiting:
        raise Refusal(f"CI on #{number} has not finished ({', '.join(waiting)}); wait for all checks and retry")
    if view.get("mergeStateStatus") not in ("CLEAN", "UNSTABLE"):
        raise Refusal(f"GitHub reports #{number} as {view.get('mergeStateStatus')}; resolve the "
                      "merge requirement shown on the pull request and retry")
    return view


def _refuse_docs_during_batch(master: str) -> None:
    remedy = "wait for it to finish, or add this pull request to the next batch"
    if batches := _open_batches(complete=True):
        number, branch, _, _ = batches[0]
        raise Refusal(f"batch #{number} ({branch}) is open; {remedy}")
    for _, directory in _worktree_plan_dirs():
        for prefix in (PREFIX, STACKED_PREFIX):
            plans = directory if prefix == PREFIX else directory / prefix
            for path in sorted(plans.glob("*.json")):
                branch = prefix + path.stem
                head = _branch_head(branch)
                if not head or _is_ancestor(head, master):
                    continue
                try:
                    plan = Plan.load(branch, path)
                except (OSError, ValueError, TypeError, KeyError, AttributeError):
                    raise Refusal(f"cannot read the local plan for {branch}; resolve the batch plan first") from None
                if not plan or plan.branch != branch or plan.head != head or plan.pr:
                    continue
                if prefix == PREFIX and plan.base_sha != master:
                    continue  # `open` already refuses this plan.
                if prefix == STACKED_PREFIX and (
                        not plan.stacked_parent
                        or all(_is_ancestor(member.sha, master) for member in plan.merged)
                        or _stack_parent_view(plan.stacked_parent.number).get("state") == "CLOSED"):
                    continue
                raise Refusal(f"batch {branch} is built locally; {remedy}")


# The identity of the local preview commit, which is never pushed: fixed, so
# the preview does not depend on the operator's Git configuration.
DOCS_PREVIEW_IDENTITY = ("-c", "user.name=ops/integrate.py merge-docs",
                         "-c", "user.email=merge-docs@example.com")
# Git's default rename handling, whatever the operator's configuration says,
# so a merge GitHub can make is not refused as a local conflict.
DOCS_PREVIEW_MERGE = ("-c", "merge.renames=true", "-c", "merge.directoryRenames=conflict")


def _docs_preview(number: int, master: str, head: str) -> str:
    """The merge commit of `head` into `master` that the doc guards test.

    It is computed here rather than fetched as GitHub's test merge
    (refs/pull/N/merge), which GitHub can leave on an older base long after
    master moves (#1992). The merge `merge_docs` lands has these parents, and
    its tree is compared with this one after landing."""
    merged = git(*DOCS_PREVIEW_MERGE, "merge-tree", "--write-tree", "--no-messages",
                 master, head, check=False)
    # A conflict still prints the tree first; exit 1 with no tree is an
    # unreadable revision, which git reports with the same exit code.
    tree = (merged.stdout or "").splitlines()[0] if (merged.stdout or "").strip() else ""
    if merged.returncode == 1 and re.fullmatch(r"[0-9a-f]{40}", tree):
        raise Refusal(f"#{number} conflicts with {BASE} at {master[:12]}; merge {BASE} into the PR "
                      "and resolve the conflict, then retry")
    if merged.returncode != 0 or not re.fullmatch(r"[0-9a-f]{40}", tree):
        cause = (merged.stderr or "").strip() or "no tree printed"
        raise Refusal(f"cannot compute the merge of #{number} into {BASE}: `git merge-tree` exited "
                      f"{merged.returncode} ({cause}); fix what it names (an unreadable commit, or a "
                      "git older than 2.38) and retry")
    if tree == _tree(master):
        raise Refusal(f"#{number} changes nothing {BASE} does not already carry, so there is "
                      "nothing to merge; close it, or push the change it still needs")
    return _out(*DOCS_PREVIEW_IDENTITY, "commit-tree", tree, "-p", master, "-p", head,
                "-m", f"Merge #{number} into {BASE} (merge-docs preview, never pushed)")


_DOCS_SCOPE_RUNNER = """import json, pathlib, sys
sys.path.insert(0, sys.argv[1])
from rust.ci import docs_scope
docs_scope.ROOT = pathlib.Path.cwd()
fork, head, master, preview = sys.argv[2:]
def docs_only(old, new):
    paths, regular = docs_scope.changed_paths(old, new)
    return regular and bool(paths) and all(map(docs_scope.is_documentation_path, paths))
print(json.dumps([docs_only(fork, head), docs_only(master, preview)]))
"""

# The classified preview can only change regular documentation paths, so
# the selector and tests in this disposable checkout are master's code.
_DOCS_TEST_RUNNER = """import os, subprocess, sys
sys.path.insert(0, os.getcwd())
from rust.ci import docs_scope
paths, _ = docs_scope.changed_paths(sys.argv[1])
tests = docs_scope.doc_tests(paths)
sys.exit(subprocess.call([sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", *tests]))
"""


def _docs_scope(master: str, head: str, preview: str) -> tuple[bool, bool]:
    """Judge the whole PR diff and the proposed master push with master's CI reader."""
    if not _out("ls-tree", master, "--", DOCS_SCOPE):
        raise Refusal(f"{BASE} has no shared CI docs scope yet; use an integration batch")
    forks = git("merge-base", "--all", master, head, check=False).stdout.splitlines()
    if len(forks) != 1:
        raise Refusal(f"the PR and {BASE} do not have a single merge base; merge {BASE} into the PR and retry")
    with tempfile.TemporaryDirectory(prefix="integrate-docs-scope-") as tmp:
        for path in DOCS_SCOPE_FILES:
            target = Path(tmp) / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(_out("show", f"{master}:{path}") + "\n", encoding="utf-8")
        result = _run([sys.executable, "-I", "-S", "-c", _DOCS_SCOPE_RUNNER,
                       tmp, forks[0], head, master, preview], check=False,
                      cwd=_out("rev-parse", "--show-toplevel"))
    try:
        if result.returncode:
            raise ValueError(result.stderr.strip())
        pull, merged = json.loads(result.stdout)
        if type(pull) is not bool or type(merged) is not bool:
            raise ValueError("expected two Boolean verdicts")
    except (TypeError, ValueError) as exc:
        raise Refusal(f"cannot read the shared CI docs scope: {exc}; fix the scope on {BASE} "
                      "before using merge-docs") from None
    return pull, merged


# Windows describes the process's architecture in these (W6432 only in a
# 32-bit process on 64-bit Windows), and a guard's child that asks which
# build this host runs (the PowerShell installer's Get-NativeTarget) finds
# none without them. They carry no credential.
DOCS_GUARD_ENV = CENSUS_ENV + ("PROCESSOR_ARCHITECTURE", "PROCESSOR_ARCHITEW6432")


def _docs_guard_env(home: Path, parent_env: Mapping[str, str]) -> dict[str, str]:
    env = {key: value for key, value in parent_env.items() if key.upper() in DOCS_GUARD_ENV}
    env.update({name: str(home) for name in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA")})
    # Torch uses getpass.getuser() for its cache path. Windows has no pwd fallback.
    env.update(USERNAME="docs-guard", USER="docs-guard", LOGNAME="docs-guard")
    env["PSEUDOLIFE_TEST_PG_HOST_PORT"] = "127.0.0.1:1"
    return env


def _docs_guards(number: int, master: str, preview: str) -> bool:
    with tempfile.TemporaryDirectory(prefix="integrate-docs-") as temporary:
        root = Path(temporary) / "tree"
        git("-c", f"core.hooksPath={Path(temporary) / 'no-hooks'}", "worktree", "add",
            "-q", "--detach", str(root), preview)
        try:
            home = Path(temporary) / "home"
            home.mkdir()
            result = _run([sys.executable, "-I", "-S", "-c", _DOCS_TEST_RUNNER, master],
                          cwd=root, env=_docs_guard_env(home, os.environ), check=False)
            if result.returncode:
                raise Refusal(f"doc guards failed on the test merge of #{number} (pytest exit "
                              f"{result.returncode}); fix the failure below and retry\n"
                              f"{result.stdout}{result.stderr}")
            census = _census_run(root, "--ci-check", event={"before": master})
            if census.returncode:
                raise Refusal(f"the producer census check failed on the test merge of #{number}; "
                              f"use a batch to regenerate the census\n{census.stdout}{census.stderr}")
            return any(line.startswith("producer census is stale (report only)")
                       for line in census.stdout.splitlines())
        finally:
            git("worktree", "remove", "--force", str(root))


def merge_docs(args: argparse.Namespace) -> int:
    number = args.pr
    view = _docs_pr_view(number)
    _, master = _preflight(require_master=False)
    recorded_base = view.get("baseRefOid")
    # GitHub can report an older baseRefOid after master advances. The
    # preview below is the merge of this master and the fetched head.
    if recorded_base != master and not (
        isinstance(recorded_base, str)
        and re.fullmatch(r"[0-9a-f]{40}", recorded_base)
        and _is_ancestor(recorded_base, master)
    ):
        raise Refusal(f"#{number}'s recorded base is not an ancestor of {BASE}; update the branch "
                      f"with `gh pr update-branch {number}` and retry")
    _refuse_docs_during_batch(master)
    head = _fetch_head(number)
    if view.get("headRefOid") != head:
        raise Refusal(f"#{number}'s head changed while it was fetched; retry on the new head")
    preview = _docs_preview(number, master, head)
    pull_is_docs, merge_is_docs = _docs_scope(master, head, preview)
    if not pull_is_docs:
        raise Refusal(f"#{number}'s whole diff is not docs-only; use an integration batch")
    if not merge_is_docs:
        raise Refusal(f"#{number}'s test merge into {BASE} is not docs-only; use an integration batch")
    print(f"Merge only after confirming #{number} is independent of other open pull requests.")
    census_drift = _docs_guards(number, master, preview)
    _refuse_docs_during_batch(master)
    current = _docs_pr_view(number)
    # GitHub's metadata may catch up to the base we tested while the guards run.
    if (current.get("baseRefOid") not in (recorded_base, master)
            or current.get("headRefOid") != head):
        raise Refusal(f"the base or head of #{number} changed during the doc guards; retry on the new tree")
    master_ref = f"refs/heads/{BASE}"
    if _out("ls-remote", "--exit-code", REMOTE, master_ref) != f"{master}\t{master_ref}":
        raise Refusal(f"{BASE} changed after the doc guards for #{number}; retry on the new tree")
    # GitHub can pin the PR head, but not the base. Only the operator of
    # the serialized master merge flow runs this command. The direct REST
    # endpoint performs one regular merge or fails, without queuing it.
    try:
        result = json.loads(gh("api", "--method", "PUT", f"repos/{{owner}}/{{repo}}/pulls/{number}/merge",
                               "-f", "merge_method=merge", "-f", f"sha={head}"))
    except (Refusal, ValueError) as exc:
        raise Refusal(f"could not confirm the regular merge of #{number}: {exc}; check its state on "
                      "GitHub before retrying") from None
    commit = result.get("sha") if isinstance(result, dict) else None
    if (not isinstance(commit, str) or not re.fullmatch("[0-9a-f]{40}", commit)
            or result.get("merged") is not True):
        raise Refusal(f"GitHub did not confirm the merge of #{number}; check its state on GitHub before retrying")
    print(f"merged #{number} into {BASE} as {commit}")
    try:
        git("fetch", "-q", REMOTE, BASE)
        if not _is_ancestor(commit, f"{REMOTE}/{BASE}"):
            raise Refusal(f"the merge is missing from fetched {REMOTE}/{BASE}")
        parents = _out("rev-list", "--parents", "-n", "1", commit).split()
        if parents != [commit, master, head] or _tree(commit) != _tree(preview):
            raise Refusal("the merge landed on a different tree from the one the doc guards tested")
    except Refusal as exc:
        print(f"integrate: {exc}. Check master CI at {commit} immediately.", file=sys.stderr)
        return 1
    if census_drift:
        print("This merge leaves the producer census stale. The next integration batch regenerates it.")
    return 0


def _stacked_status(master: str) -> None:
    prefix = f"refs/heads/{STACKED_PREFIX}"
    branches = {ref.removeprefix("refs/heads/") for ref in
                _out("for-each-ref", "--format=%(refname)", prefix).splitlines()}
    for _, directory in _worktree_plan_dirs():
        branches.update(STACKED_PREFIX + path.stem
                        for path in (directory / STACKED_PREFIX).glob("*.json"))
    for branch in sorted(branches):
        try:
            source = _load_stack_source(branch)
            parent = source.stacked_parent
            view = _stack_parent_view(parent.number)
            if view.get("state") == "OPEN":
                _check_stack_parent_view(parent.number, parent.branch, source.base_sha, view)
                verdict = f"waiting for parent #{parent.number} to merge"
            else:
                _require_merged_stack_parent(source, master, view)
                verdict = f"parent #{parent.number} merged, try build --from-stacked {branch}"
            print(f"stacked plan {branch} at {source.head[:12]}: {verdict}; compile {source.rust_check}")
        except Refusal as error:
            print(f"invalid stacked plan {branch}: {error}")


def status(args: argparse.Namespace) -> int:
    branch = git("symbolic-ref", "-q", "--short", "HEAD", check=False).stdout.strip()
    plan = Plan.load(branch) if branch.startswith(PREFIX) else None
    if plan and plan.head == _out("rev-parse", "HEAD"):
        for number in plan.census_conflicts:
            print(f"Regenerated census conflict for #{number} on {plan.head[:12]}")
    git("fetch", "-q", REMOTE, BASE)
    base_sha = _out("rev-parse", f"{REMOTE}/{BASE}")
    _stacked_status(base_sha)
    members = ready(args.label)
    if not members:
        print(f"no open pull request carries `{args.label}`")
        return 0
    print(f"{len(members)} labelled `{args.label}`, against {REMOTE}/{BASE} "
          f"{base_sha[:12]}, in batch order:")
    for m in members:
        head = _fetch_head(m.number)
        moved = "" if head == m.sha else f" (fetched head {head[:12]} differs)"
        clean, files = _merge_tree(base_sha, head)
        merge = "merges cleanly" if clean else f"conflicts with master in {', '.join(files)}"
        if files == [CENSUS_JSON] and _census_inputs(base_sha) is not None:
            merge = "census-only conflict with master; the batch will regenerate it"
        draft = " draft," if m.draft else ""
        shown = (f" (report-only red, not counted: {', '.join(m.report_only_red)})"
                 if m.report_only_red else "")
        print(f"#{m.number} {m.sha[:12]}{moved}:{draft} {merge}; CI {m.checks}{shown}; "
              f"review {m.review}; labelled {m.labeled_at or 'at an unknown time'} "
              f"- {m.title}")
        print(f"  {m.rust_jobs}; snapshot {m.snapshot}")
        reason = _not_ready(m)
        if head != m.sha:
            reason = "head moved while status was read; retry status"
        if reason:
            print(f"  would leave out: {reason}")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    for name, helptext in (("status", "list labelled pull requests"),
                           ("build", "merge the next batch onto a local branch")):
        p = sub.add_parser(name, help=helptext)
        p.add_argument("--label", default=LABEL)
    b = sub.choices["build"]
    b.add_argument("--dry-run", action="store_true",
                   help="merge on a detached HEAD, print the plan and switch back; "
                        "creates, pushes and comments on nothing")
    b.add_argument("--date", default=dt.date.today().isoformat(),
                   help="batch date (default: today)")
    b.add_argument("--expect", type=_expected_members, metavar="PR[,PR...]",
                   help="the pull requests the batch must hold: exit non-zero and build "
                        "nothing when one is left out or another is admitted")
    modes = b.add_mutually_exclusive_group()
    modes.add_argument("--stacked", action="store_true",
                       help="build a local-only batch on the sole open batch in a second worktree")
    modes.add_argument("--from-stacked", metavar="BRANCH",
                       help="rebuild on current master after the parent merges and verify the stacked tree")
    modes.add_argument("--after-drop", type=int, metavar="PR",
                   help="build the closed red batch PR again without its dropped "
                        "culprit, skipping the local suite and carrying its passes "
                        f"({AFTER_DROP_DOC})")
    o = sub.add_parser("open", help="push the built batch and open its pull request")
    evidence = o.add_mutually_exclusive_group()
    evidence.add_argument("--suite", help="the passing suite result JSON for this head")
    evidence.add_argument("--suite-note",
                          help="the suite result in words, for a run without a JSON")
    o.add_argument("--harness", help="the matching successful harness result JSON")
    gate = sub.add_parser("harness", help="run the built batch's harness gate on its dev machine")
    gate.add_argument("--lock-wait-seconds", type=int, default=1200,
                      help="maximum wait for the machine's locks (default 1200)")
    gate.add_argument("--database-turn-wait-seconds", type=int, default=0,
                      help="explicit bounded wait for a held database turn (default: refuse immediately)")
    sub.add_parser("suite", help="run the built batch's full suite on the remote "
                                 "machine (its head travels as a bundle)")
    sub.add_parser("merge", help="merge the published batch pull request once its checks passed")
    docs = sub.add_parser("merge-docs", help="merge an independent docs-only pull request between batches")
    docs.add_argument("pr", type=int, metavar="PR", help="pull request number")
    args = parser.parse_args(argv)
    if hasattr(args, "lock_wait_seconds") and args.lock_wait_seconds < 0:
        parser.error("--lock-wait-seconds must be nonnegative")
    if hasattr(args, "database_turn_wait_seconds") and not 0 <= args.database_turn_wait_seconds <= 86400:
        parser.error("--database-turn-wait-seconds must be between 0 and 86400")
    if args.command == "merge-docs" and args.pr < 1:
        parser.error("PR must be a positive pull request number")
    commands = {"status": status, "build": build, "suite": suite, "open": open_, "merge": merge,
                "merge-docs": merge_docs, "harness": harness}
    try:
        return commands[args.command](args)
    except Refusal as exc:
        print(f"integrate: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
