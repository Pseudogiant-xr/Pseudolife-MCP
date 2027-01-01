"""Run one named selection many times on fresh hosted runners (rust.yml mode=stress).

A test whose verdict depends on the timing of a spawned process or socket
joins a required lane only after 10 clean hosted
windows-latest runs (CLAUDE.md), because the Windows dev VM reproduces the
hosted timing classes at a fraction of their hosted rate: #835 lost 0 of 525
calls on the VM, then failed 3 of 5 hosted runs. Each iteration is its own
job on a fresh runner, so first-hit cold-start stalls count.

A selection is one of:
  cargo:<package>/<test binary>[::<test>] [cargo:...]
                         Rust integration test binaries, lib for library unit
                         tests, or bin/<name> for binary unit tests, optionally
                         one exact test, under nextest with the Rust job's toolchain,
                         lockfile, test profile, default features and 4 test
                         threads: the stress-build job compiles them once
                         into a nextest archive (``archive``), and each
                         iteration runs that archive without compiling. Like
                         every kind, the selection runs alone, not beside
                         the rest of its lane, and only the selected
                         packages are built (the Rust job builds the whole
                         workspace, and runs the shim again without default
                         features). Use cargo-no-default: instead of cargo:
                         on every item to build without default features.
                         lib is reserved: an integration test target named lib
                         uses test/lib; a binary target named lib is unsupported
                         (bin/lib is refused). Exact tests that need a
                         disposable PostgreSQL match a CARGO_DATABASE_PROFILES
                         entry: the iteration gets the checkout install and the
                         job's PostgreSQL (plan's postgres=true), a fresh
                         database per iteration (dropped afterwards, also on
                         failure), the profile's flags and fixtures, and runs
                         them with 1 test thread, since they share that database
                         and nextest's process per test defeats their in-process
                         lock. plan refuses an exact db_ test no profile covers
                         and a selection mixing profiles (no profile counts as
                         one). A whole-binary item names no exact test, so it
                         gets no database and its db_ tests, which are
                         #[ignore], do not run: select such tests by name.
  <node id> [<node id>]  pytest node ids, run with -ra and a junit report, with
                         the parity shards' candidate binaries in the env
  golden-row:<row>[/<case>] [golden-row:...]
                         a CLI harness row's committed golden replay
                         (``python rust/cli_harness --row <row> --golden``)
                         against the stdio candidate, as its parity shard
                         replays it. The row must be one a shard replays
                         (parity_scope.ROW_SUITES) with a golden for the
                         loop's OS; /<case> narrows it to cases of that
                         golden (a case id holding a space, such as
                         container-<no value>, is typed as it is), and a
                         selection naming cases names one row.
  golden-scenario:<scenario> [golden-scenario:...]
                         a daemon harness scenario's committed golden replay
                         (``run.py golden --only <scenario>``) on the binary,
                         slice and flags its parity step uses
                         (GOLDEN_SCENARIOS); one selection holds scenarios of
                         one profile, since they share one harness process.
                         A replay selection holds at most MAX_REPLAY_ITEMS.

Every iteration of a pytest, golden-row or golden-scenario selection gets
the checkout install and a disposable PostgreSQL; a cargo one gets them only
for a database profile. A replay starts no Python oracle: both harnesses
compare the candidate with committed goldens only.

Each kind builds only the candidates it opens (``needed_builds``), on the
loop's OS only: a cargo selection none (its archive holds its tests), a
golden-row selection the stdio candidate, a golden-scenario selection its
profile's build, and a pytest selection both, since the parity shards'
binaries it exports may be read by any test. Preparing PostgreSQL adds the
stdio candidate (lease_ci.py creates the test login with it), so a cargo
selection with a database profile builds that, and the pruning scenario
both. ``plan`` writes them as the candidate and candidate_harness outputs,
rust.yml's stress candidate jobs build only those, and ``run`` refuses an
iteration whose binaries are missing with the cause and the fix.

An iteration passes only with evidence: a pytest or cargo run where every
selected test ran and passed (a runtime skip is not evidence; nextest's
default-excluded #[ignore] tests are not selected, save a database profile's,
which panic when an input is missing; a Rust test that returns early still
counts as run, so a cargo row lists each test's seconds), or
a replay whose summary shows every selected row or scenario replayed at least
one case and none differed (golden mode skips a live-only scenario and exits
0, so its exit code alone is not evidence).

The row:<row> and scenario:<name> selections ran a CLI harness row's or a
daemon scenario's live comparison against this checkout's frozen Python
oracle; they were retired with the oracle (maintainer ruling, 30 November
2026), and ``plan`` refuses them with the golden replay that replaces each.

Subcommands: ``plan`` checks the inputs and
lists the iterations, ``archive`` builds a cargo selection's archive,
``run`` runs one iteration and writes its row, ``report`` joins the rows
into stress-report.json and fails unless every iteration passed, allowing
one verified setup-only retry per iteration when job history is supplied.
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ElementTree
from pathlib import Path

MAX_ITERATIONS = 50
NAME = re.compile(r"[a-z0-9][a-z0-9_-]{0,63}")
# A pytest node id: a test path under the tree, optionally ::test[param].
NODE = re.compile(r"[A-Za-z0-9_./-]+\.py(::[A-Za-z0-9_\[\]=.,:/-]+)?")
# A cargo item: package and test binary, optionally one test by its libtest
# path (module::test). lib selects library unit tests; test/lib escapes the
# reserved name for an integration target. bin/<name> selects binary unit
# tests, except the reserved bin/lib spelling.
CARGO = re.compile(r"cargo:([a-z0-9][a-z0-9_-]{0,63})/(test/lib|(?:bin/)?[a-z0-9][a-z0-9_-]{0,63})"
                   r"(?:::([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*))?")
CARGO_FORM = "cargo:<package>/[bin/]<test binary>[::<test>]"
# The Rust workspace; nextest reads rust/.config/nextest.toml from it.
WORKSPACE = Path("rust")
HARNESS = Path(__file__).resolve().parents[1] / "daemon" / "harness"
# Cargo tests that need a disposable PostgreSQL, by the exact test's libtest
# path: an item whose test is in `target` and starts with one of `prefixes`
# gets, every iteration, a fresh database of the pgdisposable `slice`
# (pl_cf_<slice>_..., on the job's lease_ci.py cluster) in `dsn_env`, the
# `env` flags, the embedding fixture model at `dimension` in the fixture's
# `env` variable when `fixture` is set, and the onnxruntime wheel's library
# in `ort_env` when set. Adding one is one entry here.
CARGO_DATABASE_PROFILES = {
    # PR #1332's read-only shadow refresh tests, as startup_ci.py's
    # shadow_refresh runs them.
    "shadow-refresh": {
        "target": "pseudolife-daemon/bin/pseudolife-daemon",
        "prefixes": ("shadow::tests::db_", "service::shadow_refresh_tests::db_",
                     "service::shadow_refresh_tests::storable::db_", "service::shadow_refresh_tests::old_names::db_",
                     "service::shadow_refresh_tests::repeat::db_"),
        "slice": "pgs",
        "dsn_env": "PL_SHADOW_REFRESH_DSN",
        # startup_ci.py's daemon test environment: no GPU, no model hub.
        "env": {"CUDA_VISIBLE_DEVICES": "-1", "HF_HUB_OFFLINE": "1", "TRANSFORMERS_OFFLINE": "1"},
        "fixture": {"env": "PL_SHADOW_EMBED_FIXTURE", "dimension": 1024},
        "ort_env": "ORT_DYLIB_PATH",
    },
}
REPO = Path(__file__).resolve().parents[2]
ROW_GOLDENS = REPO / "rust" / "cli_harness" / "goldens"
SCENARIO_GOLDENS = HARNESS / "goldens"
# The daemon harness scenarios rust.yml's parity steps replay with
# ``run.py golden --only``, each by the profile of the step that replays it:
# the binary (and the candidate build that makes it), the pgdisposable slice
# and the extra flags. test_stress.py keeps this equal to those steps.
GOLDEN_SCENARIO_PROFILES = {
    # Daemon static HTTP, body admission and security admission goldens:
    # the default (static) daemon on the http slice.
    "http": {"binary": "pseudolife-daemon-static", "env": {"PL_HARNESS_SLICE": "http"}, "args": ()},
    # Daemon background pruning golden: the harness-feature daemon on the
    # w3i slice, its scratch under the runner's temporary directory.
    "pruning": {"binary": "pseudolife-daemon", "env": {"PL_HARNESS_SLICE": "w3i"},
                "scratch": "daemon-background-harness", "args": ("--no-refusals",)},
}
GOLDEN_SCENARIOS = {
    **dict.fromkeys(("static-build", "static-paths", "static-missing", "static-root-link",
                     "body-limits", "body-view-open", "body-pair-budget", "body-text-window",
                     "security-open", "security-closed", "security-encodings",
                     "security-encoding-priority", "security-terminal-byte"), "http"),
    "sweep-pruning": "pruning",
}
# Scenarios whose golden is recorded per OS (run.py's run_scenario).
PER_OS_SCENARIO_GOLDENS = ("static-build", "static-paths", "static-root-link")
# The candidate builds a stress loop can need, by rust.yml's stress job that
# makes them, and the binaries each uploads (rust.yml's candidate and
# candidate-harness jobs, whose steps the stress candidate jobs reuse).
BUILDS = {
    "candidate": ("pseudolife-stdio", "pseudolife-daemon-static"),
    "candidate-harness": ("pseudolife-daemon", "graph-contract", "dream-contract"),
}
BUILD_JOBS = {"candidate": "Stress / candidate", "candidate-harness": "Stress / candidate harness"}
BUILD_ARTIFACTS = {"candidate": "rust-shim-<OS>", "candidate-harness": "rust-shim-harness-<OS>"}
OS_PLATFORMS = {"windows-latest": "windows", "ubuntu-latest": "linux"}
# The items of one replay selection run one after another in one harness
# process inside one stress job (timeout-minutes 45). The retired row: and
# scenario: kinds' cap, kept as a bound on the selection, not a promise that
# it fits: one W1-C shard's rows take 20-36 minutes of replay
# (parity_scope.py's w1c_timeout), so a single long row may need a loop of
# its own.
MAX_REPLAY_ITEMS = 6
GOLDEN_ROW_FORM = "golden-row:<row>[/<case>]"
GOLDEN_SCENARIO_FORM = "golden-scenario:<scenario>"
REPLAY_KINDS = ("golden-row", "golden-scenario")


def token_kind(token: str) -> str:
    """The kind one space-separated selection item names."""
    prefix, colon, _ = token.partition(":")
    if colon and prefix == "cargo-no-default":
        return "cargo"
    return prefix if colon and prefix in ("row", "scenario", "cargo", *REPLAY_KINDS) else "pytest"


# The selection kinds that ran a live comparison against the frozen Python
# oracle, retired with it, and the golden replay kind that replaces each.
RETIRED_KINDS = {"row": "golden-row", "scenario": "golden-scenario"}


def replay_rows() -> list[str]:
    """The CLI harness rows a parity shard replays (parity_scope.ROW_SUITES)
    that this loop can set up: not the Linux-only rows, whose parity step
    provides pg0's pg_dump and the harness daemon (parity_scope.LINUX_ONLY_ROWS)."""
    from parity_scope import LINUX_ONLY_ROWS, ROW_SUITES
    return sorted(set(ROW_SUITES) - set(LINUX_ONLY_ROWS))


def join_case_words(tokens: list[str], kinds: tuple[str, ...] = ("golden-row",)) -> list[str]:
    """A golden-row case id may hold a space (invite's and maintainer's
    ``container-<no value>``), so a bare word after a case item of one of
    ``kinds`` that is no selection item itself (no kind prefix, not a
    pytest node) continues that case. parse also joins the retired row:
    kind's, so its golden-row: suggestion names the whole case."""
    joined = []
    for token in tokens:
        if (joined and token_kind(joined[-1]) in kinds and "/" in joined[-1]
                and token_kind(token) == "pytest" and not NODE.fullmatch(token)):
            joined[-1] += " " + token
        else:
            joined.append(token)
    return joined


def parse_replay(kind: str, selection: str, tokens: list[str]) -> list[str]:
    """A golden-row or golden-scenario selection's items, or ValueError
    naming the fix. One selection is one harness process, so it holds one
    kind, each item once, one profile's scenarios, cases of one row, and at
    most MAX_REPLAY_ITEMS items."""
    if kind == "golden-row":
        tokens = join_case_words(tokens)
    bare = next((token for token in tokens if token in ("golden-row:", "golden-scenario:")), None)
    if bare is not None:
        form = GOLDEN_ROW_FORM if bare == "golden-row:" else GOLDEN_SCENARIO_FORM
        raise ValueError(f"{kind} selection {selection!r}: {bare!r} names nothing; expected {form}, with no "
                         "space after the colon")
    stray = next((token for token in tokens if token_kind(token) != kind), None)
    if stray is not None:
        raise ValueError(f"{kind} selection {selection!r}: item {stray!r} is a {token_kind(stray)} item; "
                         f"a selection holds one kind, so dispatch the {token_kind(stray)} item separately")
    items = [token[len(kind) + 1:] for token in tokens]
    duplicate = next((item for index, item in enumerate(items) if item in items[:index]), None)
    if duplicate is not None:
        raise ValueError(f"{kind} selection {selection!r}: {kind}:{duplicate} is named twice; name each once")
    if len(items) > MAX_REPLAY_ITEMS:
        raise ValueError(f"{kind} selection {selection!r} names {len(items)} items; a selection holds at most "
                         f"{MAX_REPLAY_ITEMS}, because its items replay one after another in one 45-minute "
                         "stress job, so split the dispatch. The cap counts items, not minutes: a whole W1-C "
                         "row alone can take 20-36 minutes, so give long rows a loop each")
    if kind == "golden-row":
        from parity_scope import LINUX_ONLY_ROWS
        valid = replay_rows()
        for item in items:
            row, slash, case = item.partition("/")
            if not NAME.fullmatch(row) or (slash and not case.strip()):
                raise ValueError(f"golden-row selection {selection!r}: expected {GOLDEN_ROW_FORM} items, "
                                 "separated by spaces")
            if row in LINUX_ONLY_ROWS:
                raise ValueError(f"golden-row selection {selection!r}: {row!r} replays only in its Linux parity "
                                 "shard, whose step puts pg0's pg_dump on PATH and uses the harness daemon; this "
                                 "loop sets up neither, so replay it on a Linux dev box instead "
                                 "(rust/cli_harness/rows/migrate_flat.md)")
            if row not in valid:
                raise ValueError(f"golden-row selection {selection!r}: {row!r} is not a row a parity shard "
                                 f"replays; choose from {', '.join(valid)}")
        rows = dict.fromkeys(item.partition("/")[0] for item in items)
        if any("/" in item for item in items) and len(rows) > 1:
            raise ValueError(f"golden-row selection {selection!r} names cases of several rows; the harness "
                             "narrows every row of one run to the named cases, so dispatch each row's "
                             "cases separately")
        if any("/" in item for item in items) and any("/" not in item for item in items):
            raise ValueError(f"golden-row selection {selection!r} names row {next(iter(rows))!r} whole and "
                             "by case; name the row or its cases, not both")
        return items
    for item in items:
        if item not in GOLDEN_SCENARIOS:
            raise ValueError(f"golden-scenario selection {selection!r}: {item!r} is not a scenario a parity "
                             f"step replays with run.py golden; choose from {', '.join(sorted(GOLDEN_SCENARIOS))}")
    profiles = dict.fromkeys(GOLDEN_SCENARIOS[item] for item in items)
    if len(profiles) > 1:
        listed = ", ".join(f"{item!r} ({GOLDEN_SCENARIOS[item]})" for item in items)
        raise ValueError(f"golden-scenario selection mixes replay profiles: {listed}; one harness process "
                         "runs one binary on one slice, so dispatch each profile's scenarios separately")
    return items


def replay_problem(kind: str, names: list[str], platform: str) -> str:
    """Why a replay selection has no committed golden to replay on platform
    (linux or windows), or "" when every item has one."""
    if kind == "golden-row":
        rows = list(dict.fromkeys(name.partition("/")[0] for name in names))
        missing = [row for row in rows if not (ROW_GOLDENS / f"{row}.{platform}.json").is_file()]
        if missing:
            return (f"no committed {platform} golden for row(s) {', '.join(missing)} "
                    f"(rust/cli_harness/goldens/<row>.{platform}.json); record one with --record-candidate, "
                    "or stress the row on the other OS")
        cases = [name.partition("/")[2] for name in names if "/" in name]
        if cases:
            row = rows[0]  # parse_replay allows cases of one row only
            try:
                recorded = json.loads((ROW_GOLDENS / f"{row}.{platform}.json").read_text(encoding="utf-8"))["cases"]
            except (OSError, ValueError, KeyError, TypeError) as error:
                return f"cannot read row {row}'s {platform} golden: {type(error).__name__}: {error}"
            unknown = [case for case in cases if case not in recorded]
            if unknown:
                listed = sorted(recorded)
                shown = ", ".join(listed[:12]) + (f", ... ({len(listed)} in all)" if len(listed) > 12 else "")
                return (f"row {row}'s {platform} golden has no case(s) {', '.join(unknown)}; its cases are "
                        f"the keys of \"cases\" in rust/cli_harness/goldens/{row}.{platform}.json: {shown}")
        return ""
    missing = [name for name in names
               if not (SCENARIO_GOLDENS / (f"{name}-{platform}.json" if name in PER_OS_SCENARIO_GOLDENS
                                           else f"{name}.json")).is_file()]
    return (f"no committed {platform} golden for scenario(s) {', '.join(missing)} under "
            "rust/daemon/harness/goldens/" if missing else "")


def prepares_postgres(kind: str, names: list[str]) -> bool:
    """Whether an iteration runs rust.yml's "Prepare disposable PostgreSQL"
    step: every kind but cargo, and a cargo selection with a database profile."""
    return kind != "cargo" or database_profile(names) is not None


def needed_binaries(kind: str, names: list[str]) -> tuple[str, ...]:
    """The candidate binaries an iteration of the selection runs or exports.
    Preparing PostgreSQL needs the stdio candidate too: lease_ci.py creates
    the test login with this checkout's release client (hosted run
    46346998978: a golden-scenario:sweep-pruning loop without it failed that
    step on every iteration)."""
    if kind == "golden-scenario":
        needed = (GOLDEN_SCENARIO_PROFILES[GOLDEN_SCENARIOS[names[0]]]["binary"],)
    elif kind == "pytest":
        # Every binary environment() exports to a pytest selection.
        needed = ("pseudolife-stdio", "pseudolife-daemon-static", "pseudolife-daemon", "dream-contract")
    else:
        needed = ()
    if prepares_postgres(kind, names):
        needed = tuple(dict.fromkeys(("pseudolife-stdio", *needed)))
    return needed


def needed_builds(kind: str, names: list[str]) -> tuple[str, ...]:
    """The candidate builds (BUILDS keys) that make needed_binaries: none
    for a cargo selection without a database profile, whose archive holds
    its tests."""
    binaries = needed_binaries(kind, names)
    return tuple(build for build, made in BUILDS.items() if set(made) & set(binaries))


def missing_binaries(kind: str, names: list[str], candidates: Path) -> str:
    """Why an iteration cannot run for want of a candidate binary, or ""."""
    missing = [name for name in needed_binaries(kind, names) if not binary(candidates, name).is_file()]
    if not missing:
        return ""
    builds = dict.fromkeys(build for build, binaries in BUILDS.items() for name in missing if name in binaries)
    return (f"candidate binary(s) {', '.join(missing)} missing from {candidates}: this {kind} selection "
            f"needs {' and '.join(BUILD_JOBS[build] for build in builds)} "
            f"(artifact {', '.join(BUILD_ARTIFACTS[build] for build in builds)}); check that job built and "
            "uploaded it, and if the plan did not ask for it, add the build to stress.py needed_builds "
            "and dispatch again")


def parse(selection: str) -> tuple[str, list[str]]:
    """The selection's kind and its names, or ValueError naming the fix."""
    selection = selection.strip()
    tokens = selection.split()
    # Joined first, so row:invite/container-<no value> suggests the whole case.
    retired = next((token for token in join_case_words(tokens, ("golden-row", "row"))
                    if token_kind(token) in RETIRED_KINDS), None)
    if retired is not None:
        old = token_kind(retired)
        replacement = RETIRED_KINDS[old] + retired[len(old):]
        try:
            parse_replay(RETIRED_KINDS[old], replacement, [replacement])
        except ValueError as error:
            # Say so now rather than send the dispatcher to a second refusal.
            instead = (f"{replacement!r} has no golden replay either ({error}), so stress its Rust tests "
                       f"with {CARGO_FORM}")
        else:
            instead = (f"replay its committed golden with {replacement!r} instead ({GOLDEN_ROW_FORM} or "
                       f"{GOLDEN_SCENARIO_FORM}), or stress the Rust tests with {CARGO_FORM}")
        raise ValueError(f"selection {selection!r}: {retired!r} is a {old} item, and the row: and scenario: "
                         "selections ran live comparisons against the frozen Python oracle, which were "
                         f"retired with it; {instead}")
    if tokens and token_kind(tokens[0]) in REPLAY_KINDS:
        kind = token_kind(tokens[0])
        return kind, parse_replay(kind, selection, tokens)
    if any(token_kind(token) in REPLAY_KINDS for token in tokens):
        stray = next(token for token in tokens if token_kind(token) in REPLAY_KINDS)
        raise ValueError(f"selection {selection!r}: item {stray!r} is a {token_kind(stray)} item; a selection "
                         f"holds one kind, so dispatch the {token_kind(stray)} item separately")
    nodes = tokens
    prefix = "cargo:"
    if any(node.startswith("cargo-no-default:") for node in nodes):
        prefix = "cargo-no-default:"
        if not all(node.startswith(prefix) for node in nodes):
            raise ValueError("select cargo-no-default: items separately from default features and other kinds")
        nodes = ["cargo:" + node.removeprefix(prefix) for node in nodes]
    if any(node.startswith("cargo:") for node in nodes):
        if not all(CARGO.fullmatch(node) for node in nodes):
            form = CARGO_FORM.replace("cargo:", prefix)
            raise ValueError(f"cargo selection {selection!r}: expected {form} items, "
                             f"or {prefix}<package>/lib[::<test>] (test/lib for an integration target named lib), "
                             "separated by spaces and not mixed with other kinds")
        if any(cargo_item(node[6:])[1] == "bin/lib" for node in nodes):
            raise ValueError(f"lib is reserved for library unit tests: use {prefix}<package>/lib[::<test>]; "
                             "a binary target named lib cannot be selected with bin/lib")
        database_profile([node[6:] for node in nodes])
        return "cargo", [node[6:] for node in nodes]
    if not nodes or not all(NODE.fullmatch(node) and ".." not in node for node in nodes):
        raise ValueError(f"selection {selection!r}: expected {CARGO_FORM} items, {GOLDEN_ROW_FORM} or "
                         f"{GOLDEN_SCENARIO_FORM} items, or pytest node ids such as tests/test_x.py::test_y")
    return "pytest", nodes


def cargo_item(name: str) -> tuple[str, str, str | None]:
    """A parsed cargo item's (package, target selector, exact test or None)."""
    package, _, rest = name.partition("/")
    binary, _, test = rest.partition("::")
    return package, binary, test or None


def whole_binary_database_targets(names: list[str]) -> list[str]:
    """Whole-binary cargo items whose binary holds a profile's database
    tests: those are #[ignore] and do not run there, so plan warns the
    dispatcher to name them instead."""
    targets = {entry["target"] for entry in CARGO_DATABASE_PROFILES.values()}
    found = []
    for name in names:
        package, binary, test = cargo_item(name)
        if test is None and f"{package}/{binary}" in targets:
            found.append(name)
    return found


def database_profile(names: list[str]) -> str | None:
    """The CARGO_DATABASE_PROFILES entry a cargo selection's tests need, or
    None; ValueError naming the fix for a db_ test no profile covers (it
    would run without its database) or for
    items of different profiles, since one loop prepares one profile's
    database and runs it serially."""
    found = {}
    for name in names:
        package, binary, test = cargo_item(name)
        profile = next((key for key, entry in CARGO_DATABASE_PROFILES.items()
                        if entry["target"] == f"{package}/{binary}" and test
                        and test.startswith(entry["prefixes"])), None)
        if profile is None and test and test.rpartition("::")[2].startswith("db_"):
            raise ValueError(f"cargo item {name!r} is a database test (db_) that no entry of "
                             "CARGO_DATABASE_PROFILES in rust/ci/stress.py covers, so it would run without "
                             "its database; add a profile naming its target, test prefix and DSN variable, or "
                             "select another test")
        found[name] = profile
    profiles = dict.fromkeys(found.values())
    if len(profiles) > 1:
        listed = ", ".join(f"{name!r} ({profile or 'no database'})" for name, profile in found.items())
        raise ValueError(f"cargo selection mixes database profiles: {listed}; one loop prepares one profile's "
                         "database and runs its tests serially, so dispatch the items of each profile separately")
    return next(iter(profiles), None)


def cargo_binary_id(package: str, binary: str) -> str:
    """Nextest names library test binaries by package alone."""
    return package if binary == "lib" else f"{package}::{binary.removeprefix('test/')}"


def filterset(names: list[str], binaries_only: bool = False) -> str:
    """The nextest filterset selecting a cargo selection's tests; with
    binaries_only, the binaries holding them (an archive holds whole binaries)."""
    items = [cargo_item(name) for name in names]
    if binaries_only:
        ids = dict.fromkeys(cargo_binary_id(package, binary) for package, binary, _ in items)
        return " | ".join(f"binary_id(={binary_id})" for binary_id in ids)
    return " | ".join(f"(binary_id(={cargo_binary_id(package, binary)})" + (f" & test(={test}))" if test else ")")
                      for package, binary, test in items)


def archive_command(names: list[str], archive: Path, *, no_default: bool = False) -> list[str]:
    """The build of a cargo selection's archive, run from the Rust workspace
    with the Rust job's pinned toolchain, --locked, test profile and selected
    features, limited to the selected packages and binaries (so dependency
    features unify over those packages, not the whole workspace)."""
    items = [cargo_item(name) for name in names]
    argv = ["cargo", "nextest", "archive", "--locked"]
    if no_default:
        argv.append("--no-default-features")
    for package in dict.fromkeys(package for package, _, _ in items):
        argv += ["-p", package]
    for binary in dict.fromkeys(binary for _, binary, _ in items):
        if binary == "lib":
            argv += ["--lib"]
        else:
            target, _, name = binary.rpartition("/")
            argv += ["--bin" if target == "bin" else "--test", name]
    return argv + ["-E", filterset(names, binaries_only=True), "--archive-file", str(archive)]


def workspace_record(archive: Path) -> Path:
    """The file beside an archive naming the checkout path it was built in."""
    return archive.with_name(archive.name + ".workspace")


def cargo_junit(workspace: Path) -> Path:
    """Where the stress nextest profile writes its JUnit report: under the
    (remapped) workspace's target dir, not the archive's extraction dir."""
    return workspace / "target" / "nextest" / "stress" / "junit.xml"


def iterations(value: str) -> int:
    count = int(value)
    if not 1 <= count <= MAX_ITERATIONS:
        raise ValueError(f"iterations={count}: choose 1 to {MAX_ITERATIONS}")
    return count


def binary(candidates: Path, name: str) -> Path:
    return candidates / (name + (".exe" if os.name == "nt" else ""))


def command(kind: str, names: list[str], candidates: Path, scratch: Path,
            archive: Path | None = None) -> list[str]:
    """The argv one iteration runs, from the repository root."""
    if kind == "cargo":
        if archive is None:
            raise ValueError("a cargo selection runs stress-build's archive: pass --archive-file")
        # Extracted over the workspace, the archive's target dir lands where
        # the build job's was. A hosted runner's checkout path is the same in
        # every job of one OS, so the paths the tests compiled in with env!()
        # (CARGO_BIN_EXE_pseudolife-stdio) resolve. A cargo loop downloads no
        # candidate, so nothing else is in rust/target to overwrite.
        workspace = str(WORKSPACE.resolve())
        # --test-threads 4 is the Rust job's `cargo nextest run -j 4`. A
        # database profile's tests share one bank and serialize on an
        # in-process mutex, which nextest's process per test cannot hold, so
        # they run one at a time (as startup_ci.py runs them, --test-threads=1).
        # They are #[ignore] too, so a run without a profile leaves them out.
        profile = database_profile(names)
        threads = "1" if profile else "4"
        ignored = ["--run-ignored", "all"] if profile else []
        return ["cargo-nextest", "nextest", "run", "--archive-file", str(archive),
                "--workspace-remap", workspace, "--extract-to", workspace, "--extract-overwrite",
                "--profile", "stress", "--retries", "0", "--no-fail-fast", "--no-tests", "fail", *ignored,
                "--test-threads", threads, "-E", filterset(names)]
    if kind == "golden-row":
        # The parity shards' replay: python rust/cli_harness --row <row>
        # --golden --candidate <stdio> -v --out <summary>.
        rows = list(dict.fromkeys(name.partition("/")[0] for name in names))
        cases = [name.partition("/")[2] for name in names if "/" in name]
        return [sys.executable, "rust/cli_harness", *[arg for row in rows for arg in ("--row", row)],
                *[arg for case in cases for arg in ("--case", case)], "--golden",
                "--candidate", str(binary(candidates, "pseudolife-stdio").resolve()), "-v",
                "--out", str(replay_summary(scratch))]
    if kind == "golden-scenario":
        profile = GOLDEN_SCENARIO_PROFILES[GOLDEN_SCENARIOS[names[0]]]
        return [sys.executable, "rust/daemon/harness/run.py", "golden",
                "--rust-bin", str(binary(candidates, profile["binary"]).resolve()), "--only", *names,
                *profile["args"], "--out", str(replay_summary(scratch))]
    return [sys.executable, "-m", "pytest", *names, "-ra", "--durations=30",
            "--junitxml", str(scratch / "junit.xml")]


def replay_summary(scratch: Path) -> Path:
    """Where a replay iteration's harness writes its JSON summary."""
    return scratch / "replay.json"


def environment(kind: str, names: list[str], candidates: Path, scratch: Path) -> dict:
    """The env the selection's lane step sets, on top of the job's."""
    if kind == "cargo":
        # The Rust job binds the selected interpreter for its Python fixtures
        # and gives nextest no parity candidate. A database profile's fixed
        # flags join it; run() adds its per-iteration database and fixture.
        profile = database_profile(names)
        return {"PSEUDOLIFE_MCP_PYTHON": sys.executable,
                **(CARGO_DATABASE_PROFILES[profile]["env"] if profile else {})}
    if kind == "golden-scenario":
        # The env the scenario's parity step sets for its run.py golden line.
        profile = GOLDEN_SCENARIO_PROFILES[GOLDEN_SCENARIOS[names[0]]]
        env = dict(profile["env"])
        if profile.get("scratch"):
            env["PL_HARNESS_SCRATCH"] = str(scratch.parent / profile["scratch"])
        return env
    env = {"PSEUDOLIFE_RUST_BINARY": str(binary(candidates, "pseudolife-stdio"))}
    if kind == "pytest":
        # The variables the parity steps give the harness self-tests, so a
        # test that needs a candidate runs instead of skipping.
        env.update({
            "PSEUDOLIFE_BACKUP_NATIVE_REQUIRED": "1",
            "PSEUDOLIFE_SENT_YAML_BIN": str(binary(candidates, "pseudolife-stdio")),
            "PL_STATIC_DEFAULT_BIN": str(binary(candidates, "pseudolife-daemon-static")),
            "PL_SECURITY_DEFAULT_BIN": str(binary(candidates, "pseudolife-daemon-static")),
            "PL_SECURITY_RELEASE_MUTANTS_BIN": str(binary(candidates, "pseudolife-daemon")),
            "PL_DREAM_CONTRACT_BINARY": str(binary(candidates, "dream-contract")),
            # The eval shard's episode executable nodes: a JSON list of the
            # absolute stdio candidate, as its "Run every eval harness test"
            # step exports it.
            "PSEUDOLIFE_PORT_EPISODE_JSON": json.dumps([str(binary(candidates, "pseudolife-stdio").resolve())]),
            # The built client for the tests under tests/, as ci.yml names it:
            # absolute, since they start it from folders of their own.
            "PSEUDOLIFE_NATIVE_TEST_BINARY": str(binary(candidates, "pseudolife-stdio").resolve()),
            "PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED": "1",
        })
    return env


def junit_counts(report: Path) -> tuple[int, int]:
    """The (tests, skipped) totals of pytest's junit report; (0, 0) if absent."""
    try:
        text = report.read_text(encoding="utf-8")
    except OSError:
        return 0, 0
    total = skipped = 0
    for tag in re.findall(r"<testsuite\b[^>]*>", text):
        total += int((re.search(r'\btests="(\d+)"', tag) or [0, 0])[1])
        skipped += int((re.search(r'\bskipped="(\d+)"', tag) or [0, 0])[1])
    return total, skipped


def selected_cases(names: list[str], report: Path) -> list | None:
    """The (suite, testcase, matching items) a nextest JUnit report holds for
    a cargo selection, or None without a readable report. Tests outside the
    selection (the rest of a binary when one test is named, or tests excluded
    by nextest's default run-ignored policy) are left out."""
    try:
        root = ElementTree.parse(report).getroot()
    except (OSError, ElementTree.ParseError):
        return None
    items = [cargo_item(name) for name in names]
    selected = []
    for suite in root.iter("testsuite"):
        for case in suite.iter("testcase"):
            # Only nextest's canonical default-exclusion record is not selected.
            # Unknown skips or records carrying additional failure evidence fail closed.
            if (len(case) == 1 and case[0].tag == "skipped"
                    and case[0].get("message") == "Skipped: test does not match the run-ignored option"):
                continue
            matched = [name for name, (package, binary, test) in zip(names, items)
                       if suite.get("name") == cargo_binary_id(package, binary) and test in (None, case.get("name"))]
            if matched:
                selected.append((suite.get("name"), case, matched))
    return selected


def cargo_times(names: list[str], report: Path) -> dict:
    """Each selected test's seconds, so a test that returned at once (an
    env-gated child helper) is visible as 0 s rather than hidden in "pass"."""
    return {f"{suite}::{case.get('name')}": float(case.get("time") or 0)
            for suite, case, _ in selected_cases(names, report) or []}


def cargo_evidence(names: list[str], report: Path) -> str:
    """Why a nextest JUnit report shows the cargo selection did not all run
    and pass, or "" when it did."""
    found = selected_cases(names, report)
    if found is None:
        return "no JUnit report from nextest"
    selected, ran = [(case, matched) for _, case, matched in found], dict.fromkeys(names, 0)
    skipped = sum(case.find("skipped") is not None for case, _ in selected)
    if skipped:
        return f"{skipped} of {len(selected)} selected tests skipped; a skip is not evidence"
    # A failure, an error, or a flaky attempt that a retry would have hidden.
    failed = sum(any(child.tag not in ("system-out", "system-err") for child in case) for case, _ in selected)
    if failed:
        return f"{failed} of {len(selected)} selected tests did not pass"
    for _, matched in selected:
        for name in matched:
            ran[name] += 1
    missing = [name for name, count in ran.items() if not count]
    return "no test ran for " + ", ".join(missing) if missing else ""


def replay_evidence(kind: str, names: list[str], summary: Path) -> tuple[str, dict]:
    """Why a replay's JSON summary shows the selection did not all replay
    and match, or "" when it did, with each item's replayed case count."""
    try:
        document = json.loads(summary.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        return f"no readable replay summary ({type(error).__name__}: {error})", {}
    if not isinstance(document, dict):
        return "the replay summary is not a JSON object", {}
    counts, problems = {}, []
    if kind == "golden-row":
        if document.get("complete") is not True:
            return "the replay summary is incomplete: a row did not finish", {}
        rows = document.get("rows") if isinstance(document.get("rows"), dict) else {}
        for row in dict.fromkeys(name.partition("/")[0] for name in names):
            result = rows.get(row)
            if not isinstance(result, dict) or type(result.get("cases")) is not int:
                problems.append(f"row {row} has no result")
                continue
            counts[row] = result["cases"]
            if not result["cases"]:
                problems.append(f"row {row} replayed no case on this OS")
            elif result.get("diffs") != []:
                problems.append(f"row {row}: {len(result.get('diffs') or [None])} case(s) differ from the golden")
        return "; ".join(problems), counts
    scenarios = {entry.get("scenario"): entry for entry in document.get("scenarios") or []
                 if isinstance(entry, dict)}
    for name in names:
        entry = scenarios.get(name)
        if entry is None:
            problems.append(f"scenario {name} did not replay (golden mode skips a live-only scenario)")
            continue
        cases = entry.get("cases") if isinstance(entry.get("cases"), list) else []
        counts[name] = len(cases)
        if not cases:
            problems.append(f"scenario {name} replayed no case")
        differing = [case.get("case") for case in cases if not isinstance(case, dict) or case.get("diffs")]
        if differing:
            problems.append(f"scenario {name}: {len(differing)} case(s) differ from the golden")
        if entry.get("db_diffs"):
            problems.append(f"scenario {name}: its bank state differs from the golden")
    return "; ".join(problems), counts


def evidence(kind: str, names: list[str], scratch: Path) -> str:
    """Why a run that exited 0 is still no evidence, or "" when it is."""
    if kind in REPLAY_KINDS:
        return replay_evidence(kind, names, replay_summary(scratch))[0]
    if kind == "pytest":
        total, skipped = junit_counts(scratch / "junit.xml")
        if total == 0:
            return "no selected test was collected"
        if skipped:
            return f"{skipped} of {total} selected tests skipped; a skip is not evidence"
        return ""
    return cargo_evidence(names, scratch / "junit.xml")


def write_row(out: str | Path, row: dict) -> None:
    """Write an iteration's row whole or not at all: a temporary file beside
    it, then a rename over it, so a job killed mid-write leaves the previous
    row, never a torn one. The report's glob does not match the .tmp name,
    and a write or rename that fails removes it."""
    out = Path(out)
    temporary = out.with_name(out.name + ".tmp")
    try:
        temporary.write_text(json.dumps(row, indent=2) + "\n", encoding="utf-8")
        os.replace(temporary, out)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise


def runner() -> dict:
    return {"os": os.environ.get("RUNNER_OS", ""), "image": " ".join(
        filter(None, (os.environ.get("ImageOS"), os.environ.get("ImageVersion")))) or "unknown",
            "cpus": os.cpu_count()}


def plan(options) -> int:
    try:
        kind, names = parse(options.selection)
        count = iterations(options.iterations)
        if options.os not in OS_PLATFORMS:
            raise ValueError(f"os={options.os!r}: choose one of {', '.join(OS_PLATFORMS)}")
        problem = replay_problem(kind, names, OS_PLATFORMS[options.os]) if kind in REPLAY_KINDS else ""
        if problem:
            raise ValueError(f"selection {options.selection.strip()!r} on {options.os}: {problem}")
    except ValueError as error:
        print(f"stress: {error}; nothing was started", file=sys.stderr)
        return 2
    # postgres=true only for a cargo selection with a database profile: the
    # other kinds always prepare PostgreSQL (rust.yml's step condition).
    profile = database_profile(names) if kind == "cargo" else None
    builds = needed_builds(kind, names)
    with open(options.github_output, "a", encoding="utf-8") as output:
        output.write(f"iterations={json.dumps(list(range(1, count + 1)))}\n")
        output.write(f"kind={kind}\n")
        output.write(f"postgres={'true' if profile else 'false'}\n")
        # rust.yml's stress candidate jobs build only these, on options.os.
        for build in BUILDS:
            output.write(f"{build.replace('-', '_')}={'true' if build in builds else 'false'}\n")
    database = (f"; database profile {profile}: a fresh disposable PostgreSQL each iteration, "
                "tests run one at a time") if profile else ""
    print(f"stress: {count} iterations of {options.selection.strip()} on {options.os}{database}")
    built = ", ".join(f"{BUILD_JOBS[build]} {options.os}" for build in builds)
    why = ("the stress-build archive holds the tests" if kind == "cargo" and not builds
           else "with the stdio candidate lease_ci.py prepares PostgreSQL with" if prepares_postgres(kind, names)
           else "")
    print(f"stress: candidate builds: {built or 'none'}" + (f" ({why})" if why else ""))
    if kind == "cargo":
        for name in whole_binary_database_targets(names):
            print(f"stress: warning: {name!r} selects a whole binary that holds database tests; they are "
                  "#[ignore] and do not run there, so name them as exact tests to stress them")
    return 0


def archive(options) -> int:
    kind, names = parse(options.selection)
    if kind != "cargo":
        print(f"stress: archive builds only cargo: selections, not {kind}; nothing was built", file=sys.stderr)
        return 2
    archive_file = Path(options.archive_file).resolve()
    argv = archive_command(names, archive_file, no_default=options.selection.lstrip().startswith("cargo-no-default:"))
    print(f"stress: (in {WORKSPACE}) " + " ".join(argv), flush=True)
    code = subprocess.run(argv, cwd=str(WORKSPACE)).returncode
    if code == 0:
        workspace_record(archive_file).write_text(str(WORKSPACE.resolve()), encoding="utf-8")
    return code


def checkout_mismatch(archive_file: Path) -> str:
    """Why an archive cannot run in this checkout, or "" when it can: its
    tests compiled in env!() paths under the build job's checkout."""
    try:
        built = workspace_record(archive_file).read_text(encoding="utf-8").strip()
    except OSError:
        return "the archive has no record of the checkout path it was built in"
    here = str(WORKSPACE.resolve())
    if built != here:
        return (f"the archive was built in checkout path {built}, this runner's is {here}; "
                "its tests' compiled-in paths would not resolve")
    return ""


def harness_import_path() -> None:
    """Make the daemon harness's modules (pgdisposable, embedding_fixture) importable."""
    if str(HARNESS) not in sys.path:
        sys.path.insert(0, str(HARNESS))


def database_slice(profile: dict):
    """The pgdisposable namespace a profile's databases are made in, on the
    cluster and test login lease_ci.py prepared (PSEUDOLIFE_TEST_PG_HOST_PORT
    and PSEUDOLIFE_TEST_PG_LOGIN_FILE, from the job's GITHUB_ENV)."""
    harness_import_path()
    import pgdisposable
    return pgdisposable.Slice(profile["slice"])


@contextlib.contextmanager
def disposable_database(profile: dict):
    """A fresh database for one iteration, yielding its DSN, dropped
    afterwards whatever happened (a failed create included). A drop that
    fails is reported and leaves the verdict alone: the runner's cluster
    ends with the job, and the tests' evidence is already judged."""
    pg = database_slice(profile)
    name = pg.name(pg.PREFIX + "stress_" + str(time.time_ns()))
    try:
        yield pg.create(name)
    finally:
        try:
            pg.drop(name)
        except Exception as error:  # cleanup only; never the iteration's verdict
            print(f"stress: warning: could not drop disposable database {name}: {redacted(error)}",
                  file=sys.stderr, flush=True)


def onnx_runtime_library(capi: Path, windows: bool) -> Path | None:
    """The onnxruntime wheel's shared library in its capi directory, or None."""
    if windows:
        library = capi / "onnxruntime.dll"
        return library if library.is_file() else None
    return next(iter(sorted(capi.glob("libonnxruntime.so.*"))), None)


def fixture_environment(profile: dict, root: Path) -> dict:
    """A profile's embedder inputs under root: the embedding fixture model
    (harness/embedding_fixture.py, numpy/onnx/tokenizers) and the onnxruntime
    wheel's library for the ort crate's ORT_DYLIB_PATH, found as the startup
    lane's shadow fixture finds it."""
    env = {}
    fixture = profile.get("fixture")
    if fixture:
        harness_import_path()
        from embedding_fixture import create
        model = root / "model"
        create(model, dimension=fixture["dimension"])
        env[fixture["env"]] = str(model)
    if profile.get("ort_env"):
        import onnxruntime
        capi = Path(onnxruntime.__file__).parent / "capi"
        library = onnx_runtime_library(capi, os.name == "nt")
        if library is None:
            raise FileNotFoundError(f"no ONNX Runtime shared library in {capi}; a database iteration "
                                    "installs onnxruntime==1.27.0 in rust.yml's checkout install step")
        env[profile["ort_env"]] = str(library)
    return env


def cargo_database(profile_name: str, stack: contextlib.ExitStack) -> dict:
    """Enter a profile's database and fixture on stack; their env for nextest.
    The fixture lives outside the scratch directory the job uploads."""
    profile = CARGO_DATABASE_PROFILES[profile_name]
    env = {profile["dsn_env"]: stack.enter_context(disposable_database(profile))}
    if profile.get("fixture") or profile.get("ort_env"):
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="pl-stress-fixture-",
                                                                    ignore_cleanup_errors=True)))
        env.update(fixture_environment(profile, root))
    return env


def redacted(error: BaseException) -> str:
    """An error for a row or log, without any connection string's credentials."""
    text = f"{type(error).__name__}: {error}"
    text = re.sub(r"(postgres(?:ql)?://)[^\s/@]+@", r"\1***@", text, flags=re.I)
    # Key/value conninfo, as rust/cli_harness/lease_ci.py's diagnostic redacts it.
    return re.sub(r"(?i)(password|passfile)(?:\s*[=:]\s*|\s+)(?:'[^']*'|\"[^\"]*\"|[^\s,)]+)",
                  r"\1=***", text)


def run(options) -> int:
    kind, names = parse(options.selection)
    scratch = Path(options.out).parent
    scratch.mkdir(parents=True, exist_ok=True)
    candidates = Path(options.candidates)
    archive_file = Path(options.archive_file).resolve() if options.archive_file else None
    argv = command(kind, names, candidates, scratch, archive_file)
    env = dict(os.environ, **environment(kind, names, candidates, scratch))
    # A database profile's bank and fixture: entered below, released after
    # the row is written, whatever the outcome.
    with contextlib.ExitStack() as stack:
        return run_once(options, kind, names, scratch, archive_file, argv, env, stack)


def run_once(options, kind: str, names: list[str], scratch: Path, archive_file: Path | None,
             argv: list[str], env: dict, stack: contextlib.ExitStack) -> int:
    """One run of the selection, judged and written as its row."""
    started, code, note, tests, judged = time.monotonic(), None, "", None, False
    try:
        note = missing_binaries(kind, names, Path(options.candidates))
        if note:
            code = 1
            print(f"stress: {note}", flush=True)
            return code
        if kind == "cargo":
            note = checkout_mismatch(archive_file)
            if note:
                code = 1
                print(f"stress: {note}", flush=True)
                return code
            profile = database_profile(names)
            if profile:
                try:
                    env.update(cargo_database(profile, stack))
                # pgdisposable's login and slice checks exit with SystemExit.
                except (Exception, SystemExit) as error:  # a failed setup is this iteration's failure, in its row
                    note, code = f"database profile {profile} setup failed: {redacted(error)}", 1
                    print(f"stress: {note}", flush=True)
                    return code
            # Only this iteration's report may count.
            cargo_junit(WORKSPACE).unlink(missing_ok=True)
        print("stress: " + " ".join(argv), flush=True)
        code = subprocess.run(argv, env=env).returncode
        try:
            if kind == "cargo" and cargo_junit(WORKSPACE).is_file():
                # The row's artifact keeps the report; evidence reads this copy.
                (scratch / "junit.xml").write_bytes(cargo_junit(WORKSPACE).read_bytes())
                tests = cargo_times(names, scratch / "junit.xml")
            if kind in REPLAY_KINDS:
                # Each row's or scenario's replayed case count, whatever it exited.
                tests = replay_evidence(kind, names, replay_summary(scratch))[1]
            if code == 0:
                note = evidence(kind, names, scratch)
                if note:
                    code = 1
                    print(f"stress: {note}", flush=True)
            judged = True
        except Exception as error:  # a run whose evidence cannot be judged is no evidence, whatever it exited
            note, code = f"{type(error).__name__}: {error}", code or 1
            print(f"stress: {note}", flush=True)
    finally:
        # Only a judged run may pass: an interrupt (a job timeout or cancel)
        # during the evidence check leaves code 0 with nothing judged.
        if code == 0 and not judged:
            note = note or "interrupted before evidence was judged"
        row = {"iteration": options.iteration, "attempt": int(os.environ.get("GITHUB_RUN_ATTEMPT") or 1),
               "selection": options.selection.strip(), "runner": runner(), "exit_code": code,
               "outcome": "pass" if code == 0 and judged else "fail",
               "seconds": round(time.monotonic() - started, 1),
               **({"note": note} if note else {}), **({"tests": tests} if tests is not None else {})}
        write_row(options.out, row)
    return code


def complete_row(row) -> bool:
    """Whether a row holds every field the report reads."""
    def whole(item):
        return isinstance(item, dict) and isinstance(item.get("item"), str) and isinstance(item.get("outcome"), str)
    return (isinstance(row, dict) and type(row.get("iteration")) is int and row.get("outcome") in ("pass", "fail")
            and "seconds" in row and isinstance(row.get("runner"), dict)
            and type(row.get("attempt", 1)) is int
            and isinstance(row.get("items", []), list) and all(whole(item) for item in row.get("items", [])))


def read_row(path: Path) -> tuple[int | None, dict]:
    """An iteration's number and row. A row that cannot be read whole (a
    kill mid-write, a partial upload) is that iteration's failure, numbered
    by its file name, so one bad file never costs the other iterations'
    report; a file whose name carries no number is not an iteration's row."""
    numbered = re.fullmatch(r"stress-row-(\d+)\.json", path.name)
    number = int(numbered[1]) if numbered else None
    try:
        row = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        note = f"unreadable row {path.name}: {type(error).__name__}: {error}"
    else:
        if complete_row(row):
            return row["iteration"], row
        note = f"incomplete row {path.name}: a field the report needs is missing or malformed"
    print(f"stress: {note}", file=sys.stderr)
    return number, {"iteration": number, "outcome": "fail", "exit_code": None, "seconds": None,
                    "runner": {}, "note": note}


def report(options) -> int:
    count = iterations(options.iterations)
    rows = {}
    for path in sorted(Path(options.rows).glob("**/stress-row-*.json")):
        iteration, row = read_row(path)
        if iteration is not None:
            rows[iteration] = row
    table = [rows.get(i, {"iteration": i, "outcome": "no result", "exit_code": None, "seconds": None,
                          "runner": {}}) for i in range(1, count + 1)]
    passed = sum(row["outcome"] == "pass" for row in table)
    # Artifact rows alone cannot explain what a rerun replaced. Mixed
    # attempts require API evidence that the replaced job never ran a test.
    attempts = sorted({row["attempt"] for row in table if "attempt" in row})
    mixed = len(attempts) > 1
    history = None
    if options.job_history:
        from stress_history import assess
        try:
            document = json.loads(Path(options.job_history).read_text(encoding="utf-8"))
        except (OSError, ValueError):
            document = None
        history = assess(document, table, options.os)
    summary = {"selection": options.selection.strip(), "os": options.os, "iterations": count,
               "passed": passed, "failed": sum(row["outcome"] == "fail" for row in table),
               "no_result": sum(row["outcome"] == "no result" for row in table),
               "attempts": attempts, "clean": passed == count and (history["clean"] if history else not mixed),
               **({"job_history": history} if history else {}), "rows": table}
    Path(options.out).write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    lines = [f"### Stress: {summary['selection']} on {options.os}",
             f"{passed} of {count} iterations passed."]
    if history:
        lines += [history["reason"], "", "| Iteration | Attempt | Job | Outcome | Cause |",
                  "| --- | --- | --- | --- | --- |"]
        lines += [f"| {job['iteration']} | {job['attempt']} | {job['job_id']} | {job['outcome']} | {job['cause']} |"
                  for job in history["jobs"]]
    elif mixed:
        lines.append(f"Not clean: rows come from run attempts {attempts}; a re-run of failed jobs "
                     "replaced at least one failure. Dispatch a new loop.")

    def note(row: dict) -> str:
        return row.get("note", "")
    lines += ["", "| Iteration | Attempt | Outcome | Seconds | Image | CPUs | Note |",
              "| --- | --- | --- | --- | --- | --- | --- |"]
    lines += [f"| {row['iteration']} | {row.get('attempt', '')} | {row['outcome']} "
              f"| {row['seconds'] if row['seconds'] is not None else ''} "
              f"| {row['runner'].get('image', '')} | {row['runner'].get('cpus', '')} | {note(row)} |"
              for row in table]
    text = "\n".join(lines) + "\n"
    print(text)
    if options.summary:
        with open(options.summary, "a", encoding="utf-8") as handle:
            handle.write(text)
    return 0 if summary["clean"] else 1


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="action", required=True)
    p = sub.add_parser("plan")
    p.add_argument("--selection", required=True)
    p.add_argument("--iterations", required=True)
    p.add_argument("--os", required=True, help="the hosted runner the loop runs on: " + ", ".join(OS_PLATFORMS))
    p.add_argument("--github-output", required=True)
    r = sub.add_parser("run")
    r.add_argument("--selection", required=True)
    r.add_argument("--iteration", required=True, type=int)
    r.add_argument("--candidates", required=True)
    r.add_argument("--archive-file", help="a cargo selection's nextest archive, from stress-build")
    r.add_argument("--out", required=True)
    a = sub.add_parser("archive")
    a.add_argument("--selection", required=True)
    a.add_argument("--archive-file", required=True)
    s = sub.add_parser("report")
    s.add_argument("--selection", required=True)
    s.add_argument("--iterations", required=True)
    s.add_argument("--os", required=True)
    s.add_argument("--rows", required=True)
    s.add_argument("--out", required=True)
    s.add_argument("--summary")
    s.add_argument("--job-history", help="jobs API history for every attempt; required to accept a setup-only retry")
    options = parser.parse_args(argv)
    return {"plan": plan, "archive": archive, "run": run, "report": report}[options.action](options)


if __name__ == "__main__":
    sys.exit(main())
