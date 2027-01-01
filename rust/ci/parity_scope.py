"""Which Rust parity shards a run needs: the scope job's parity matrix.

rust.yml's parity-checks and parity-selfhosted jobs take their suite list and
include entries from this module, through the scope job's ``parity`` output.
For the nightly, manual CI and merge groups this module selects every suite,
and for a master push too, less what its merged batch passed (below). A pull
request runs the suites its diff reaches, never fewer than FLOOR; anything
this module cannot place runs everything. A divergence in a suite a pull request skipped
surfaces on the master push that merges it, since that suite never passed on
the batch.

A weekday nightly that reuses a passed master push on the same SHA
(ops/ci_push_passed.py) runs no suite, so a suite this module wrongly leaves
out of a batch is never replayed on that path. The Sunday weekly run never
reuses a push and replays every suite on master's tip, so such a miss
surfaces within a week (maintainer decision, 5 December 2026).

A master push leaves out each (os, suite) pair its merged batch already
passed on the same tree (ops/ci_batch_passed.py names them). Since the Python
freeze (14 November 2026) no suite compares against a live Python oracle, so
none is bound to its event, and a push whose batch passed every pair runs
none (the scope job's ``parity_any`` output says so). When that batch also
passed all six artifact builds, the push builds none of them either (the
``builds`` output), since only the parity jobs read them.

Before 2026-10-20 every pull request push queued 24 parity jobs behind the
account's 20-job cap (32 Rust jobs in all), and cancel-on-push threw away most
of them: 190 of 400 rust.yml runs from 2026-10-11 to 10-19 were cancelled.

Standard library only: the scope job runs it with the runner's own python3.
"""

from __future__ import annotations

import argparse
import functools
import json
import re
import subprocess
import sys
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parents[2]

# Every parity suite, in matrix order. Since the Python freeze (14 November
# 2026, maintainer ruling) each shard replays committed goldens and runs the
# harnesses' own tests; the live comparisons against a Python oracle left CI.
# The suites that held nothing else left with them: cli-live (live arms,
# body and security live passes, MCP live parity; its golden replays moved
# to cli-store), judges (the differential judges) and the H5 suites (every
# H5 replay read a recording the same run made from the Python oracle, and
# their controls ran live).
SUITES = ["eval", "cli", "cli-store", "cli-startup", "updater-1", "updater-2",
          "w1c-doctor", "w1c-pairing", "w1c-connection", "w1c-connect"]

# Per-suite matrix values (the include list). eval has none and keeps the
# job's 210-minute fallback.
SHARDS = [
    # Hosted Windows cli was one serial job: 70.4 and 61.5 min on master
    # runs 39205533092 and 39236836263 (2026-10-19; Linux 40.3 and 42.7).
    # Split three ways so no shard runs past about half an hour, then on
    # 2026-10-24 the cli and cli-daemon shards in two again: under the
    # account's 20-job cap a 23-26 minute shard that starts in the second
    # wave set the batch's critical path (batch run 40047950017: Windows
    # cli 23.2 min, cli-daemon 25.9, started 9.6 min late). Windows step
    # times from that run, plus about 3.5 min setup per shard:
    # cli keeps the sent-YAML check and the CLI rows' self-tests and goldens,
    # lease and lease operator steps, 10.0 min. 35 -> 44 on 2026-11-26:
    # hosted Windows cli took 31.3 min on run 43476090949 (job 132069304158,
    # 2026-11-13) and 29.4 on batch run 45533353153 (job 138938739556), 84% of
    # 35 (every attempt of rust.yml runs created 2026-11-12..26); 44 is about
    # 40% over 31.3. One entry serves both OSes: Ubuntu's slowest was 17.1.
    # Since 2026-12-27 hosted Windows runs the updater transaction tests in
    # updater-1 below; the limit stays until batches have measured the rest.
    {"suite": "cli", "job_timeout": 44},
    # cli-store: dream cursor, static, graph store, background and
    # principal steps, 9.6 min; since the freeze also the body and security
    # golden replays from cli-live (whose live passes took most of their
    # Windows 2.5 and 8.6 minutes); since 2026-11-30 also the second half of
    # the updater transaction tests from cli (6.8 and 8.8 min on Windows in
    # batch runs 46272789572 and 46313166477); since 2026-12-27 hosted
    # Windows runs those in updater-2 below, and the limit stays for the same
    # reason as cli's.
    {"suite": "cli-store", "job_timeout": 35},
    # Both existing logical parts share checkout, downloads and Python setup.
    # Batch 2 (2026-11-05): the old jobs totaled about 12.2 minutes on Ubuntu
    # and 22.6 on Windows. Retain each part's own step budget and receipt.
    {"suite": "cli-startup", "startup_part": 1, "job_timeout": 75},
    # Hosted Windows only (STATIC_EXCLUDE, HOSTED_ONLY): the two files of the
    # updater transaction tests, 9.8 and 10.2 min at their slowest in the 34
    # batches of 14 to 27 December 2026, plus about 1.2 min of setup. 20 holds
    # the step's 15 and a slow checkout. Everywhere else the files run in cli
    # and cli-store.
    {"suite": "updater-1", "job_timeout": 20},
    {"suite": "updater-2", "job_timeout": 20},
    # W1-C row sums: master run 38076979343, 2026-10-10, Windows.
    # Live + golden: doctor 15.3m; pairing 17.6m; connection 20.1m.
    # Add ~2.5m checkout/dependency/PostgreSQL setup, then allow twice the
    # total. Connection also keeps the existing 20m record budget.
    {"suite": "w1c-doctor", "w1c_rows": "'doctor'", "w1c_timeout": 32, "job_timeout": 36},
    {"suite": "w1c-pairing", "w1c_rows": "'transfer', 'invite', 'pair'", "w1c_timeout": 36,
     "job_timeout": 40},
    # Connection's five rows ran 20.2 min on Windows in batch run
    # 40047950017 (2026-10-24; live + golden: test_login 7.3, connect 6.3,
    # maintainer 3.5, tunnel 1.9, move 1.2), so they split in two: 10.4 and
    # 9.8 min. test_login stays here with its container image and record.
    {"suite": "w1c-connection", "w1c_rows": "'test_login', 'move', 'tunnel', 'console', 'expose', 'restore', 'conductor_watch'",
     "w1c_timeout": 26, "job_timeout": 50},
    {"suite": "w1c-connect", "w1c_rows": "'connect', 'maintainer', 'coordination_recovery', 'maintainer_setup'", "w1c_timeout": 25,
     "job_timeout": 29},
]

# The hosted matrix's systems, and the pairs it always leaves out: the updater
# jobs on Linux, where cli and cli-store run their tests in about 4 minutes
# each: two more jobs would take two of the account's 20 slots for less.
SYSTEMS = ("ubuntu-latest", "windows-latest")
LINUX = "ubuntu-latest"
STATIC_EXCLUDE: tuple[dict, ...] = ({"os": LINUX, "suite": "updater-1"},
                                    {"os": LINUX, "suite": "updater-2"})

# Every pull request that runs parity at all runs these: the CLI rows most
# changes touch (mail, hook, episode, lease), the daemon store and startup
# goldens, and the CI tooling tests in eval. The two startup parts always ran
# together; cli-startup keeps both in one physical shard per OS. The updater
# jobs hold what cli and cli-store run on Linux, so they always run with them.
FLOOR = ("eval", "cli", "cli-store", "cli-startup", "updater-1", "updater-2")
ALL = tuple(SUITES)

# The rust/cli_harness rows outside the floor, by the suite that runs them
# (the W1-C rows match their shard's w1c_rows; tests pin both).
ROW_SUITES = {
    "mail": "cli", "hook": "cli", "episode": "cli", "lease": "cli", "lease_operator": "cli",
    "update": "cli",
    "doctor": "w1c-doctor",
    "transfer": "w1c-pairing", "invite": "w1c-pairing", "pair": "w1c-pairing",
    "test_login": "w1c-connection", "connect": "w1c-connect", "maintainer": "w1c-connect",
    "coordination_recovery": "w1c-connect", "maintainer_setup": "w1c-connect",
    "move": "w1c-connection", "tunnel": "w1c-connection", "console": "w1c-connection",
    "expose": "w1c-connection",
    "restore": "w1c-connection",
    "conductor_watch": "w1c-connection",
    "migrate_flat": "cli",
}
# Rows only the Linux leg of their suite replays, and only on a run that
# reaches them (linux_rows; the scope job writes one true/false output per
# row, false also when a master push leaves out the row's Linux shard:
# rows_replayed). Windows skips them: their Windows goldens are recorded on the Windows
# dev VM when the code changes (maintainer, 30 November and 4 December 2026,
# #2115). A master push skips the pairs its batch passed, and the nightly a
# push that passed, so a commit whose batch did not reach the row gets no
# replay of its own; the last batch that reached it stands for it.
# migrate_flat runs the sibling native daemon and pg_dump against the shard's
# disposable PostgreSQL: 23-24 s for its 35 cases on a Linux dev box
# (2026-12-04, the parity step's own script).
LINUX_ONLY_ROWS = ("migrate_flat",)
# The LINUX_ONLY_ROWS a daemon crate change reaches: the row runs the
# sibling pseudolife-daemon to migrate the bank.
DAEMON_ROWS = ("migrate_flat",)
# Row modules another row imports (migrate_flat's file rule calls backup's).
ROW_IMPORTS = {"migrate_flat": ("backup",)}
# Rows no shard replays since the freeze: their only CI goldens were
# recordings the H5 suites made from the Python oracle in the same run
# (backup has no committed golden; audit's committed one was never replayed
# in CI). rust/cli_harness/test_kept_cases.py runs audit's cases and the
# backup cases that guard a user's data.
UNREPLAYED_ROWS = ("audit", "backup")
# The shard whose test_kept_cases.py runs cases of those rows, so
# a change to their row files or recordings reaches it.
KEPT_CASES_SUITE = "w1c-connect"
# The pseudolife-stdio binary: every CLI row and the updater's transactions.
SHIM = ("cli", "updater-1", "updater-2", "w1c-doctor", "w1c-pairing", "w1c-connection", "w1c-connect")
# The pseudolife-daemon crate (and its graph and dream contract binaries).
DAEMON = ("cli", "cli-store", "cli-startup", "eval")
# rust/shim/src/cli entries whose users are covered by the listed rows;
# any other shim file reaches the whole binary. Shared
# helpers (lease, pairing, hook_http, hook_json, doorbell_*) are left out:
# other commands import them. test_parity_scope.py scans the shim source and
# fails if another command starts using a mapped entry.
# update, backup, restore_cli and connect import one another in a cycle:
# update imports its private backup module, backup's Docker tier is
# restore_cli's docker_backup, restore_cli reads connect's stdin check, and
# connect re-creates an unattended-update schedule through update's schedule
# code. A user's rows must cover what it imports, so around a cycle the four
# entries carry one row set: each one's rows and its other users' (doctor
# shares update's Codex hook checks; console reads doctor's registration
# search; expose, move and conductor_watch read connect's helpers).
UPDATE_CYCLE = ("update", "doctor", "console", "connect", "expose", "move", "conductor_watch",
                "restore", "backup", "migrate_flat")
SHIM_COMMANDS = {
    # The conservative import scan also sees update's private backup module,
    # and restore_cli (move's native module among them) imports backup
    # (UPDATE_CYCLE).
    "backup": UPDATE_CYCLE,
    "backup_help.txt": UPDATE_CYCLE,
    "board_audit": ("audit", "coordination_recovery"),
    "migrate_flat.rs": ("migrate_flat",),
    "update": UPDATE_CYCLE,
    # console and conductor_watch also read move's argv and stream helpers;
    # expose reads them too, and connect's stdin check (UPDATE_CYCLE).
    "connect": UPDATE_CYCLE, "doctor": ("doctor", "console"), "console": ("console",),
    # The apps' entries, which connect and the installer's steps read and
    # change; it reads connect's file helpers.
    "entries": UPDATE_CYCLE,
    "conductor_watch": ("conductor_watch",),
    # update asks expose whether an address is one it set up, and expose reads
    # move's argv and stream helpers.
    "expose": UPDATE_CYCLE,
    # maintainer imports update's code, so it reaches the cycle's rows.
    "maintainer": ("maintainer", "maintainer_setup") + UPDATE_CYCLE,
    "coordination_recovery": ("coordination_recovery",),
    "move_cli.rs": UPDATE_CYCLE,
    # No test_login entry: every cli and W1-C shard prepares its PostgreSQL
    # with rust/cli_harness/lease_ci.py, which runs the native `test-login
    # create`, so that command's code reaches the whole binary's rows.
    "transfer": ("transfer",), "transfer.rs": ("transfer",),
    # The retired tunnel's refusal; doctor and update name a leftover store
    # through its helpers, so its rows include theirs.
    "tunnel.rs": ("tunnel",) + UPDATE_CYCLE,
    # backup's Docker tier is restore_cli's docker_backup (UPDATE_CYCLE); its
    # move_native answers the move row through the cli.rs dispatcher, which
    # the import scan skips.
    "restore_cli": UPDATE_CYCLE,
    # update's step for the local extractor's model, which the installer runs
    # too; it uses update's Docker calls.
    "extractor_model.rs": UPDATE_CYCLE, "extractor_model_tests.rs": UPDATE_CYCLE,
    # No harness row runs `pseudolife-mcp installer` (its goldens and contract
    # binaries test it), and nothing outside it imports it; it imports connect
    # and update, so its rows must stay among theirs.
    "installer": (),
    # The same holds for `pseudolife-mcp uninstall`: its own cargo tests run it
    # whole, and nothing outside it imports it; it imports the installer.
    "uninstall": (),
    "episode.rs": ("episode",), "episode_input.rs": ("episode",),
    "briefing_hook.rs": ("hook",), "briefing_help.txt": ("hook",),
}
# The documentation-only rule shared by workflow scope and parity selection.
CODE_DIRS = re.compile(r"(?i)(rust|evals|pseudolife_memory|plugin|ops|tests|\.github)/")
DOCS_SUFFIXES = frozenset({
    ".adoc", ".gif", ".html", ".jpeg", ".jpg", ".json", ".md", ".pdf", ".png", ".rst", ".svg", ".txt", ".webp",
})
# The installer copies this checkout file into users' AGENTS.md.
DOCUMENT_EXCLUSIONS = frozenset({"examples/claude.memory.md"})
DOCUMENT_DIRECTORY_EXCLUSIONS = ("tests/", "ops/", "plugin/", "pseudolife_memory/", "evals/prompts/",
                                 ".github/workflows/", ".github/actions/", "frontend/public/", "frontend/dist/")
# The port's plan pages under rust/ that no Rust or parity job reads; the
# scope job names them too. A page a job reads (PARITY.md) or one an evidence
# file hashes (PORTING.md, PORT-STATE.md, PHASE3-READ-PATH.md) stays code.
RUST_PLAN_DOCS = frozenset({"rust/CUTOVER.md", "rust/DEV.md", "rust/SEMANTICS-CHECKLIST.md"})


def plain_path(path: str) -> bool:
    return path.isascii() and all(c not in '"\\' and 32 <= ord(c) < 127 for c in path)


def is_documentation_excluded(path: str) -> bool:
    lower = path.lower()
    return lower in DOCUMENT_EXCLUSIONS or lower.startswith(DOCUMENT_DIRECTORY_EXCLUSIONS)


def is_documentation_path(path: str) -> bool:
    """Recognize a path eligible for docs-only CI with its reader tests."""
    lower = path.lower()
    if not plain_path(path) or is_documentation_excluded(path):
        return False
    suffix = PurePosixPath(path).suffix.lower()
    if lower.startswith("docs/"):
        return path.startswith("docs/") and suffix in DOCS_SUFFIXES
    return path in ("llms.txt", "llms-full.txt") or suffix == ".md"


def is_docs(path: str) -> bool:
    """Classify paths for legacy Rust job, parity and golden-replay selection."""
    if not plain_path(path):
        return False
    if path in RUST_PLAN_DOCS:
        return True
    if path.lower().startswith("docs/"):
        return path.startswith("docs/") and PurePosixPath(path).suffix.lower() in DOCS_SUFFIXES
    if CODE_DIRS.match(path):
        return False
    return bool(re.fullmatch(r'[^/"].*\.md|llms(?:-full)?\.txt', path))


def reached(path: str) -> tuple[str, ...]:
    """The suites one changed file reaches, beyond the floor; ALL if unknown."""
    parts = PurePosixPath(path).parts
    if not parts:
        return ALL
    if is_docs(path):
        return ()
    top = parts[0]
    if top == "rust":
        rest = parts[1:]
        if not rest:
            return ALL
        area = rest[0]
        if path.endswith(".md") and area != "cli_harness":
            return ()  # documents the port; no harness reads it
        if len(rest) == 1:
            # Cargo files, the toolchain pin and the evidence JSON.
            return ALL
        if area == "cli_harness":
            if rest[1] in ("rows", "goldens", "specs"):
                row = row_of(rest[1], rest[-1])
                if row in ROW_SUITES:
                    return (ROW_SUITES[row],)
                if row in UNREPLAYED_ROWS:
                    return (KEPT_CASES_SUITE,)
            # Shared harness code: the daemon harness's disposable banks and
            # every shard's PostgreSQL prep import it too.
            return ALL
        if area == "shim":
            if rest[1:3] == ("src", "cli") and len(rest) > 3 and rest[3] in SHIM_COMMANDS:
                return tuple(ROW_SUITES[row] for row in SHIM_COMMANDS[rest[3]] if row in ROW_SUITES)
            return SHIM
        if area == "daemon":
            # The harness is shared with the CLI rows; the crate is not.
            return ALL if rest[1] == "harness" else DAEMON
        return ALL  # rust/ci, rust/shared and anything new
    if top == "evals" and len(parts) > 1:
        if parts[1] == "rust_port":
            # The harnesses import some of its modules (fixtures, seeders);
            # the package's __init__ runs for all. No shard runs its own
            # differential tests since the freeze.
            if parts[-1] == "__init__.py" or module_of(parts[2:]) in harness_imports("evals.rust_port"):
                return ALL
            return ()
        if parts[1] == "rust_baseline":
            return ()
    if top == ".github":
        return ALL if path == ".github/workflows/rust.yml" else ()
    if top == "tests":
        # A test module the harness imports (rows read the suite's database
        # defaults, judges start fake embedders) reaches every
        # suite; any other Python test only the floor's MCP catalogue step.
        if parts[-1] == "__init__.py" or module_of(parts[1:]) in harness_imports("tests"):
            return ALL
        return ()
    # The Console bundle: the floor's static-serving rows.
    if top == "frontend":
        return ()
    # The Python oracle, the plugin, ops, packaging and anything else.
    return ALL


def module_of(parts: tuple[str, ...]) -> str:
    """The top-level module a file under a package belongs to."""
    return parts[0].removesuffix(".py") if parts else ""


# The evals.rust_port modules every parity shard ran to bind its oracle
# before the freeze; no shard binds one now, so none seeds the import scan.
ORACLE_MODULES: tuple[str, ...] = ()
# Scope tests quote package names; ordinary-PR prechecks are not batch harnesses.
SCAN_EXCLUDES = ("rust/ci/test_parity_scope.py", "rust/ci/pr_precheck.py", "rust/ci/pr_precheck_run.py",
                 "rust/ci/test_pr_precheck.py", "rust/ci/test_pr_precheck_run.py")


def _scanned(sources: list[Path]) -> list[Path]:
    """The Python files under ``sources`` that git does not ignore (tracked,
    or new and not yet added), as the other scans list them
    (`git ls-files --exclude-standard`): never ignored build output, where a
    leftover rust/target/mutant-src/ copy of the tree once made every eval
    module look imported by a harness. Without git (a bare directory), the
    ignored cargo output rust/target/ is left out by name."""
    if not sources:
        return []   # git ls-files with no pathspec would list the whole tree
    relative = [str(source.relative_to(ROOT)) for source in sources]
    try:
        listed = subprocess.run(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--",
                                 *relative], cwd=ROOT, capture_output=True, timeout=60)
    except (OSError, subprocess.SubprocessError):
        listed = None
    if listed is not None and listed.returncode == 0:
        return [ROOT / name for name in listed.stdout.decode("utf-8", "surrogateescape").split("\0")
                if name.endswith(".py") and (ROOT / name).is_file()]
    build = ROOT / "rust/target"
    return [path for source in sources for path in source.rglob("*.py") if build not in path.parents]


@functools.lru_cache(maxsize=None)
def harness_imports(package: str) -> frozenset[str]:
    """The top-level modules of ``package`` (tests or evals.rust_port) that
    the parity harnesses import, directly or through each other, absolute or
    relative imports alike."""
    sources = [ROOT / "rust"] + ([ROOT / "evals/rust_port"] if package == "tests" else [])
    directory = ROOT / package.replace(".", "/")
    escaped = re.escape(package)
    absolute = re.compile(rf"\b(?:from|import)\s+{escaped}\.(\w+)|"
                          rf"\bfrom\s+{escaped}\s+import\s+(\([^)]*\)|[\w ,]+)")
    # Inside the package: from .x import y, from . import (x, y).
    relative = re.compile(r"\bfrom\s+\.(\w+)|\bfrom\s+\.\s+import\s+(\([^)]*\)|[\w ,]+)")

    def names(pattern, text: str) -> set[str]:
        found = set()
        for dotted, listed in pattern.findall(text):
            found.update([dotted] if dotted else
                         (name.strip() for name in listed.strip("()").replace("\n", " ").split(",")
                          if name.strip() and name.strip() != "as"))
        return {name.split()[0] for name in found}

    excluded = {ROOT / path for path in SCAN_EXCLUDES}
    seen: set[str] = set()
    pending = set(ORACLE_MODULES) if package == "evals.rust_port" else set()
    for path in _scanned([source for source in sources if source.is_dir()]):
        if path not in excluded:
            pending |= names(absolute, path.read_text(encoding="utf-8", errors="replace"))
    while pending:
        name = pending.pop()
        if name in seen:
            continue
        seen.add(name)
        for path in [directory / f"{name}.py", *(directory / name).rglob("*.py")]:
            if path.is_file():
                text = path.read_text(encoding="utf-8", errors="replace")
                pending |= names(absolute, text) | names(relative, text)
    return frozenset(seen)


def row_of(kind: str, name: str) -> str:
    """The row a rows/, goldens/ or specs/ file belongs to."""
    if kind == "specs":
        # CLI-LEASE-core.md -> lease
        match = re.match(r"CLI-([A-Z_]+)", name)
        return match.group(1).lower() if match else ""
    return name.split(".", 1)[0]


def rows_reached(path: str) -> tuple[str, ...]:
    """The LINUX_ONLY_ROWS one changed file reaches: all of them for a file
    that reaches every suite (``reached``), otherwise their own row files and
    the row files they import, their commands' shim code or the whole
    binary, and for DAEMON_ROWS the daemon crate."""
    suites = reached(path)
    if suites == ALL:
        return LINUX_ONLY_ROWS
    parts = PurePosixPath(path).parts
    if parts[:2] == ("rust", "cli_harness"):
        # Only rows/, goldens/ and specs/ files get here; the rest reach ALL.
        row = row_of(parts[2], parts[-1]) if len(parts) > 3 else ""
        return tuple(name for name in LINUX_ONLY_ROWS if row == name or row in ROW_IMPORTS.get(name, ()))
    if not suites:
        return ()
    if parts[:2] == ("rust", "shim"):
        if parts[2:4] == ("src", "cli") and len(parts) > 4 and parts[4] in SHIM_COMMANDS:
            return tuple(name for name in LINUX_ONLY_ROWS if name in SHIM_COMMANDS[parts[4]])
        return LINUX_ONLY_ROWS  # the whole binary
    if parts[:2] == ("rust", "daemon"):
        return DAEMON_ROWS  # the crate; its harness reached ALL above
    return ()


def linux_rows(event: str, files: list[str] | None) -> tuple[list[str], dict[str, tuple[str, ...]]]:
    """The LINUX_ONLY_ROWS this run replays, and the files that reached each.

    Every event but a pull request, and a pull request whose diff cannot be
    read, replays them all, as ``select`` runs every suite."""
    if event != "pull_request" or not files:
        return list(LINUX_ONLY_ROWS), {}
    chosen, reasons = set(), {}
    for path in files:
        found = rows_reached(path)
        if set(found) - chosen:
            reasons[path] = found
        chosen.update(found)
    return [name for name in LINUX_ONLY_ROWS if name in chosen], reasons


def rows_replayed(rows: list[str], values: dict) -> tuple[list[str], list[str]]:
    """Which of these rows replay in the matrix ``values``, and which do not
    because a master push's merged batch passed their Linux shard on the same
    tree (``pruned`` left it out), so no job runs their step."""
    excluded = {(pair["os"], pair["suite"]) for pair in values["exclude"]}
    replayed, skipped = [], []
    for name in rows:
        suite = ROW_SUITES[name]
        runs = suite in values["suite"] and (LINUX, suite) not in excluded
        (replayed if runs else skipped).append(name)
    return replayed, skipped


def select(event: str, files: list[str] | None) -> tuple[list[str], dict[str, tuple[str, ...]]]:
    """The suites to run, in matrix order, and why each file widened them."""
    if event != "pull_request" or not files:
        return list(SUITES), {}
    chosen, reasons = set(FLOOR), {}
    for path in files:
        suites = reached(path)
        if set(suites) - chosen:
            reasons[path] = suites
        chosen.update(suites)
    return [suite for suite in SUITES if suite in chosen], reasons


SUITE_EXPRESSION = "${{ fromJSON(needs.scope.outputs.parity).suite }}"
INCLUDE_EXPRESSION = "${{ fromJSON(needs.scope.outputs.parity).include }}"
EXCLUDE_EXPRESSION = "${{ fromJSON(needs.scope.outputs.parity).exclude }}"
# The self-hosted lane has no os axis to exclude a suite from, and an
# include entry for a suite its matrix lacks would become a job with no
# runner, queued for a day. It takes the same values less the hosted-only
# suites: the updater jobs, whose tests that lane runs in cli and cli-store
# on both systems.
HOSTED_ONLY: tuple[str, ...] = ("updater-1", "updater-2")
SELFHOSTED_SUITE_EXPRESSION = "${{ fromJSON(needs.scope.outputs.parity_selfhosted).suite }}"
SELFHOSTED_INCLUDE_EXPRESSION = "${{ fromJSON(needs.scope.outputs.parity_selfhosted).include }}"


def resolve(workflow: dict) -> dict:
    """The workflow with every scope-chosen parity matrix expanded to the full
    matrix, as the nightly (and a master push with nothing to leave out) runs
    it; for the checks that read the YAML."""
    for name in ("parity-checks", "parity-selfhosted"):
        values = workflow["jobs"][name]["strategy"]["matrix"]
        if values.get("suite") == SUITE_EXPRESSION:
            values["suite"] = list(SUITES)
        if values.get("include") == INCLUDE_EXPRESSION:
            values["include"] = [dict(shard) for shard in SHARDS]
        if values.get("exclude") == EXCLUDE_EXPRESSION:
            values["exclude"] = [dict(pair) for pair in STATIC_EXCLUDE]
        full = selfhosted(matrix(list(SUITES)))
        if values.get("suite") == SELFHOSTED_SUITE_EXPRESSION:
            values["suite"] = full["suite"]
        if values.get("include") == SELFHOSTED_INCLUDE_EXPRESSION:
            values["include"] = full["include"]
    return workflow


def selfhosted(values: dict) -> dict:
    """The self-hosted lane's suite and include values: ``values`` less the
    hosted-only suites, so every include entry has a combination."""
    return {"suite": [suite for suite in values["suite"] if suite not in HOSTED_ONLY],
            "include": [dict(entry) for entry in values["include"] if entry["suite"] not in HOSTED_ONLY]}


def matrix(suites: list[str], exclude: list[dict] | None = None) -> dict:
    """The parity matrix's suite, include and exclude values for these suites.

    An include entry for a suite the run does not select would add a job of
    its own, with no os, so only the selected suites' entries go in.
    parity-selfhosted reads suite and include only (it has no os axis).
    """
    return {"suite": list(suites), "include": [dict(shard) for shard in SHARDS if shard["suite"] in suites],
            "exclude": [dict(pair) for pair in STATIC_EXCLUDE] if exclude is None else exclude}


def check_name(os_name: str, suite: str) -> str:
    """The job name GitHub reports for one parity-checks pair."""
    return f"Parity checks / {os_name} / {suite}"


def pruned(suites: list[str], passed: list[str], event: str) -> dict:
    """The matrix for these suites, less the pairs a master push's merged
    batch passed (``passed``: exact job names from ops/ci_batch_passed.py).

    Only a push reads ``passed``. A pair leaves through an exclude entry; a
    suite with no pair left leaves the suite list and takes its include entry
    with it, since an include matching no combination would add an os-less
    job. A push whose batch passed every pair gets an empty suite list, which
    the workflow must not expand (``main`` writes ``parity_any=false``).
    """
    if event != "push":
        return matrix(suites)
    names = set(passed)
    static = {(pair["os"], pair["suite"]) for pair in STATIC_EXCLUDE}
    kept, exclude = [], [dict(pair) for pair in STATIC_EXCLUDE]
    for suite in suites:
        remaining = [os_name for os_name in SYSTEMS if (os_name, suite) not in static]
        left_out = [os_name for os_name in remaining if check_name(os_name, suite) in names]
        if len(left_out) == len(remaining):
            continue
        kept.append(suite)
        exclude.extend({"os": os_name, "suite": suite} for os_name in left_out)
    return matrix(kept, exclude)


# The artifact builds whose only consumers on a master push are the parity
# jobs (parity-pool, parity-checks); rust.yml names them `<name> / <os>`.
BUILD_JOBS = ("Candidate", "Candidate harness", "Fixtures")


def build_names() -> list[str]:
    """The job names GitHub reports for the six artifact builds."""
    return [f"{name} / {os_name}" for name in BUILD_JOBS for os_name in SYSTEMS]


def builds_needed(event: str, passed: list[str], values: dict) -> bool:
    """Whether this run builds the candidate, harness candidate and fixtures.

    Only a master push whose merged batch passed every parity pair (no suite
    left in ``values``) and all six builds, on the same tree
    (ops/ci_batch_passed.py names them), skips them, since no parity job runs
    to read them. A partial pass, a failed or missing build, any other event,
    and an empty or unreadable list build as before.
    """
    if event != "push" or values["suite"]:
        return True
    return not set(build_names()) <= set(passed)


def left_out(suites: list[str], values: dict) -> list[str]:
    """The os/suite pairs ``values`` leaves out of these suites' full matrix."""
    static = {(pair["os"], pair["suite"]) for pair in STATIC_EXCLUDE}
    excluded = {(pair["os"], pair["suite"]) for pair in values["exclude"]}
    return sorted(f"{os_name}/{suite}" for suite in suites for os_name in SYSTEMS
                  if (os_name, suite) not in static
                  and (suite not in values["suite"] or (os_name, suite) in excluded))


def batch_passed(raw: str | None) -> list[str] | None:
    """The job names in --batch-passed, or None when it is not a JSON list of
    strings (then nothing is left out)."""
    try:
        value = json.loads(raw) if raw else []
    except ValueError:
        return None
    if not isinstance(value, list) or not all(isinstance(name, str) for name in value):
        return None
    return value


def changed_files() -> list[str] | None:
    """The pull request's files: its merge commit against the base parent."""
    try:
        result = subprocess.run(["git", "diff", "--no-renames", "--name-only", "HEAD^1", "HEAD"],
                                capture_output=True, text=True, timeout=60)
    except (OSError, subprocess.SubprocessError):
        return None
    if result.returncode != 0:
        return None
    return [line for line in result.stdout.splitlines() if line]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--event", required=True)
    parser.add_argument("--github-output", required=True)
    parser.add_argument("--batch-passed", default="",
                        help="push only: a JSON list of the job names the merged batch passed")
    options = parser.parse_args(argv)
    files = changed_files() if options.event == "pull_request" else None
    suites, reasons = select(options.event, files)
    passed = batch_passed(options.batch_passed)
    if passed is None:
        print("parity: the batch's passed jobs could not be read; leaving nothing out")
        passed = []
    values = pruned(suites, passed, options.event)
    if options.event == "pull_request" and files is None:
        print("parity: the diff could not be read; running every suite")
    elif options.event == "pull_request":
        print(f"parity: floor {', '.join(FLOOR)}")
        for path, widened in reasons.items():
            print(f"parity: {path} -> {'every suite' if widened == ALL else ', '.join(widened)}")
    if left_out(suites, values):
        print("parity: the merged batch passed these on the same tree, so they are left out: "
              + ", ".join(left_out(suites, values)))
    print(f"parity: running {len(values['suite'])} of {len(SUITES)} suites: {', '.join(values['suite'])}")
    chosen, row_reasons = linux_rows(options.event, files)
    for path, found in row_reasons.items():
        print(f"parity: {path} -> Linux row {', '.join(found)}")
    rows, passed_rows = rows_replayed(chosen, values)
    if passed_rows:
        shards = ", ".join(sorted({f"{LINUX}/{ROW_SUITES[name]}" for name in passed_rows}))
        print(f"parity: Linux-only rows: {', '.join(rows) or 'none'} (the merged batch passed {shards} "
              f"on the same tree, so nothing replays {', '.join(passed_rows)})")
    else:
        print(f"parity: Linux-only rows: {', '.join(rows) or 'none'}")
    needed = builds_needed(options.event, passed, values)
    if not needed:
        print("parity: the merged batch passed every pair and every build on the same tree, "
              "so this push builds nothing: " + ", ".join(build_names()))
    with open(options.github_output, "a", encoding="utf-8") as output:
        output.write(f"parity={json.dumps(values, separators=(',', ':'))}\n")
        output.write(f"selfhosted={json.dumps(selfhosted(values), separators=(',', ':'))}\n")
        # A matrix with an empty suite list fails the run; the workflow skips
        # parity-checks instead, and the Parity gate accepts that skip.
        output.write(f"parity_any={str(bool(values['suite'])).lower()}\n")
        # false only when nothing on this push reads the builds: rust.yml
        # skips them then, and anything else (empty included) builds.
        output.write(f"builds={str(needed).lower()}\n")
        # One true/false per LINUX_ONLY_ROWS row, read by that row's Linux
        # replay step, which runs unless this says false: true only when the
        # row is chosen and its Linux shard is in this run's matrix.
        for name in LINUX_ONLY_ROWS:
            output.write(f"{name}={str(name in rows).lower()}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
