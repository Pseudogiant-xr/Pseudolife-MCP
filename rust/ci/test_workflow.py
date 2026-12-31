"""Keep every Rust gate while changing the workflow's execution graph."""

import argparse
import copy
from collections import Counter
import json
import os
import re
from pathlib import Path
import shlex
import subprocess
import sys

import pytest
import yaml

from workflow_pins import (DOWNLOADERS, LOOPBACK, _dialects, parse_requirements, pinned_action, scan,
                           uses_action, workflow_parts)


ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/rust.yml"
SYSTEMS = ["ubuntu-latest", "windows-latest"]


def requirement_pins(name):
    """name -> version of rust/ci/requirements-<name>.txt's hashed pins."""
    text = (ROOT / f"rust/ci/requirements-{name}.txt").read_text(encoding="utf-8")
    return {requirement.key: requirement.version for requirement in parse_requirements(text).requirements}


def test_only_the_four_real_windows_autostart_scenarios_get_a_third_minute():
    import tomllib

    profiles = tomllib.loads((ROOT / "rust/.config/nextest.toml").read_text(encoding="utf-8"))["profile"]
    default = profiles["default"]
    assert default["slow-timeout"] == {"period": "60s", "terminate-after": 2}
    override, = [entry for entry in default.get("overrides", [])
                 if "extractor_shim_autostart" in entry["filter"]]
    assert override["platform"] == "cfg(windows)"
    assert override["slow-timeout"] == {"period": "60s", "terminate-after": 3}
    prefix = "binary_id(=pseudolife-stdio::extractor_shim) & test(/"
    expression = override["filter"]
    assert expression.startswith(prefix) and expression.endswith("/)")
    pattern = re.compile(expression[len(prefix):-2])
    source = (ROOT / "rust/shim/tests/extractor_shim.rs").read_text(encoding="utf-8")
    names = re.findall(r"^fn (\w+)\(", source, re.MULTILINE)
    assert {name for name in names if pattern.search(name)} == {
        "extractor_shim_autostart_claude", "extractor_shim_autostart_codex",
        "extractor_shim_autostart_claude_preflight", "extractor_shim_autostart_codex_preflight",
    }


def test_config_knob_golden_write_opt_in_is_manual():
    result = subprocess.run(
        ["git", "grep", "-I", "-i", "-l", "-F", "PL_CONFIG_KNOBS_WRITE", "--", ".",
         ":(exclude)rust/daemon/src/config_io_tests.rs",
         ":(exclude)rust/ci/test_workflow.py", ":(exclude,glob)**/*.md"],
        cwd=ROOT, capture_output=True, text=True,
    )
    assert result.returncode == 1, result.stdout + result.stderr


# The two halves run side by side (26 December 2026): the tests in `rust`,
# lint, the build without default features and the Python checks in
# `rust-lint`. Together they hold every step the one job had.
RUST_SETUP = (
    "Bind the selected Python interpreter for Rust fixtures",
    "Install the Python SDK fixture dependency",
    "Install the Python packages of the Rust checks",
    "Install pinned nextest in the runner temporary directory",
)
RUST_CHECKS = {
    "rust": (*RUST_SETUP, "Nextest", "Check no database test can go quiet"),
    "rust-lint": (
        *RUST_SETUP, "Check generated daemon schema", "Check port inventories and harness units",
        "ported-row-ci-inventory", "Board harness lifecycle and normalization",
        "Check formatting", "Check all targets", "Clippy", "Check write-path harness targets",
        "Check all targets without default features", "Clippy without default features",
        "Nextest without default features", "Check no database test can go quiet",
    ),
}
# A red Rust job reports its lint and test failures together (28 November
# 2026): a Clippy or format failure no longer skips Nextest, which runs the
# `ci` profile with fail-fast off. Each step still needs the setup, and the
# compile check its commands depend on, to have succeeded; the job fails
# when any of them fails, since none continues on error.
SETUP_DONE = "steps.install_nextest.outcome == 'success'"
COMPILED = "steps.check_all.outcome == 'success'"
COMPILED_NO_DEFAULT = "steps.check_no_default.outcome == 'success'"
PDFIUM = "steps.pdfium.outcome == 'success'"
RUST_CHECK_CONDITIONS = {
    "Check all targets": f"${{{{ !cancelled() && {SETUP_DONE} }}}}",
    "Clippy": f"${{{{ !cancelled() && {COMPILED} }}}}",
    "Check write-path harness targets": f"${{{{ !cancelled() && {SETUP_DONE} }}}}",
    "Nextest": f"${{{{ !cancelled() && {PDFIUM} }}}}",
    "Check all targets without default features": f"${{{{ !cancelled() && {SETUP_DONE} }}}}",
    "Clippy without default features": f"${{{{ !cancelled() && {COMPILED_NO_DEFAULT} }}}}",
    # Only the shim runs without default features, and it has no PDF tests.
    "Nextest without default features": f"${{{{ !cancelled() && {COMPILED_NO_DEFAULT} }}}}",
}
# Each half asks this of the programs its own Nextest step built.
QUIET = "Check no database test can go quiet"
QUIET_CONDITIONS = {"rust": f"${{{{ !cancelled() && {PDFIUM} }}}}",
                    "rust-lint": f"${{{{ !cancelled() && {COMPILED_NO_DEFAULT} }}}}"}
# The no-default Nextest runs only the tests codex-delivery changes (30
# November 2026): the board module's unit tests and every tests/board_*.rs
# binary, the feature-off contract among them.
NO_DEFAULT_TESTS = "board_*"
NO_DEFAULT_FILTER = "test(/^board::/) | binary(/^board_/)"
NO_DEFAULT_CONTRACT = "board_without_delivery"
# Every source file holding a codex-delivery cfg; the filter covers the
# board module, so a site outside it needs the filter widened.
DELIVERY_CFG_FILES = {
    "rust/shim/src/board.rs",
    "rust/shim/src/board/adapter.rs",
    "rust/shim/src/board/enter_budget_tests.rs",
}


def workspace_manifests(root=None):
    """Every workspace member's manifest, as Cargo counts them: the listed
    members plus each path dependency under the workspace root (an implicit
    member), recursively, less `exclude`."""
    import tomllib
    root = (root or ROOT / "rust").resolve()
    workspace = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]
    excluded = {(root / path).resolve() for path in workspace.get("exclude", [])}
    pending = [(root / member).resolve() for member in workspace["members"]]
    manifests = {}
    while pending:
        directory = pending.pop()
        if directory in manifests or directory in excluded or not directory.is_relative_to(root):
            continue
        manifest = tomllib.loads((directory / "Cargo.toml").read_text(encoding="utf-8"))
        manifests[directory] = manifest
        for table in [manifest, *manifest.get("target", {}).values()]:
            for kind in ("dependencies", "dev-dependencies", "build-dependencies"):
                for spec in (table.get(kind) or {}).values():
                    if isinstance(spec, dict) and "path" in spec:
                        pending.append((directory / spec["path"]).resolve())
    return list(manifests.values())


def default_feature_members(root=None):
    """The workspace members whose manifest declares a default feature."""
    return sorted(manifest["package"]["name"] for manifest in workspace_manifests(root)
                  if manifest.get("features", {}).get("default"))


def builds_debug_mutants_daemon(words):
    """A `cargo build` of the daemon in a debug profile with its mutants
    feature (the retired bind fixture)."""
    if words[:1] != ["cargo"]:
        return False
    args = [word for word in words[1:] if not word.startswith("+")]
    if "--" in args:
        args = args[:args.index("--")]
    if args[:1] != ["build"]:
        return False
    packages, features, release = [], [], False
    for index, word in enumerate(args):
        value = args[index + 1] if index + 1 < len(args) else ""
        if word in ("-p", "--package"):
            packages.append(value)
        elif word.startswith("--package="):
            packages.append(word.split("=", 1)[1])
        elif word in ("-F", "--features"):
            features += value.replace(",", " ").split()
        elif word.startswith("--features="):
            features += word.split("=", 1)[1].replace(",", " ").split()
        elif word in ("-r", "--release") or (word == "--profile" and value != "dev") or (
                word.startswith("--profile=") and word != "--profile=dev"):
            release = True
    daemon = "pseudolife-daemon" in packages or "--workspace" in args or "--all" in args
    mutants = any(feature in ("mutants", "pseudolife-daemon/mutants") for feature in features)
    return daemon and mutants and not release


@pytest.mark.parametrize("command, refused", [
    ("cargo +1.94.0 build --manifest-path rust/Cargo.toml --locked -p pseudolife-daemon --features mutants -j 3", True),
    ("cargo build --package=pseudolife-daemon --features=harness,mutants", True),
    ("cargo build --workspace -F mutants", True),
    ("cargo build --locked --release -p pseudolife-daemon --bins --features mutants,graph-harness -j 3", False),
    ("cargo build -r -p pseudolife-daemon --features mutants", False),
    ("cargo build --profile release -p pseudolife-daemon --features mutants", False),
    ("cargo build -p pseudolife-stdio --target-dir target/mutants", False),
    ("cargo build -p pseudolife-daemon", False),
    ("cargo test -p pseudolife-daemon --features mutants", False),
])
def test_the_debug_mutants_build_guard_refuses_only_that_build(command, refused):
    assert builds_debug_mutants_daemon(shlex.split(command)) is refused


def test_default_feature_members_counts_implicit_path_members(tmp_path):
    def write(path, text):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    write(tmp_path / "Cargo.toml", '[workspace]\nmembers = ["a"]\nexclude = ["skipped"]\n')
    write(tmp_path / "a/Cargo.toml", '[package]\nname = "a"\n[features]\ndefault = []\n'
          '[dev-dependencies]\nb = { path = "../b" }\nskipped = { path = "../skipped" }\n'
          '[target."cfg(unix)".dependencies]\nc = { path = "../c" }\n')
    write(tmp_path / "b/Cargo.toml", '[package]\nname = "b"\n[features]\ndefault = ["x"]\nx = []\n')
    write(tmp_path / "c/Cargo.toml", '[package]\nname = "c"\n[features]\ndefault = ["y"]\ny = []\n')
    write(tmp_path / "skipped/Cargo.toml", '[package]\nname = "skipped"\n[features]\ndefault = ["z"]\nz = []\n')
    # a's default is empty, so switching it off changes nothing.
    assert default_feature_members(tmp_path) == ["b", "c"]
    # Today's workspace: the shim, the daemon, the library they share and the
    # implicit extractor fixtures crate; only the shim declares a default feature.
    names = sorted(manifest["package"]["name"] for manifest in workspace_manifests())
    assert names == ["pseudolife-daemon", "pseudolife-extractor-fixtures", "pseudolife-shared",
                     "pseudolife-stdio"]
    assert default_feature_members() == ["pseudolife-stdio"]


def selected_packages(words):
    return sorted(words[index + 1] for index, word in enumerate(words[:-1]) if word in ("-p", "--package"))
# Since the Python freeze (14 November 2026) every parity check replays
# committed goldens or runs a harness's own tests; no step binds an oracle.
PARITY_CHECKS = {
    "Install checkout and test dependencies": None,
    "Check CI coverage contract": "eval",
    "Compare sent YAML startup with PyYAML": "cli",
    "Offline embedding golden and mutant row": "eval",
    "Config knob golden": "eval",
    "CLI differential harness": "cli",
    "CLI updater transaction harness part 1": "updater",
    "CLI updater transaction harness part 2": "updater",
    "Prepare disposable PostgreSQL for CLI lease row": "cli*",
    "CLI lease golden harness": "cli",
    "CLI lease operator golden harness": "cli",
    "CLI W1-C golden harness": "w1c",
    "Prepare disposable PostgreSQL for W1-C rows": "w1c",
    "Daemon background pruning golden": "cli-store",
    "Dream cursor golden harness": "cli-store",
    "Principal store golden harness": "cli-store",
    "Daemon static HTTP golden": "cli-store",
    "Daemon schema startup parity": "cli-startup",
    "Graph store golden harness": "cli-store",
    "Daemon body admission golden": "cli-store",
    "Daemon security admission golden": "cli-store",
    "Daemon resident startup parity": "cli-startup",
    "Daemon resident startup parity part 2": "cli-startup",
}
# Steps and jobs that ran live comparisons against the Python oracle and left
# CI with the freeze; none may come back.
RETIRED_STEPS = ("Bind the event-selected Python oracle", "Run every eval harness test",
                 "CLI differential harness live arms", "Daemon MCP live parity and controls",
                 "Run unchanged candidates and differential judges", "Ported rows and daemon controls",
                 "Prepare selected package metadata for the Rust identity contract",
                 "Record the Linux test_login golden while it is absent",
                 # Left on 16 November 2026, once Rust tests held all 69 cases.
                 "Daemon security live checks without a Rust test", "Download debug bind fixture")
RETIRED_JOBS = ("frozen-probes", "parity-live", "body-evidence", "capture-windows")
# Parity uploads carry the lane prefix: empty on hosted, set by parity-selfhosted.
ARTIFACT_PREFIX = "${{ env.PARITY_ARTIFACT_PREFIX }}"
PYTEST_FILTERS = {"-k", "-m", "--ignore", "--ignore-glob", "--deselect",
                  "--collect-only", "--co", "--lf", "--last-failed", "--stepwise", "--sw"}


def commands(script):
    """Read the workflow's standalone invocations, excluding comments."""
    result = []
    for line in script.splitlines():
        line = line.strip()
        try:
            words = shlex.split(line, comments=True)
        except ValueError:
            # PowerShell here-string delimiters are not standalone commands.
            continue
        if words and words[0] == "&":
            words = words[1:]
        if words and words[0] == "cargo.exe":
            words[0] = "cargo"
        if words and words[0] in ("python", "cargo", "$oraclePython"):
            result.append(words)
    return result


def require_command(invocations, prefix, required=(), forbidden=()):
    matches = [words for words in invocations if words[:len(prefix)] == list(prefix)]
    assert any(set(required) <= set(words) and not set(forbidden).intersection(
        word.split("=", 1)[0] for word in words[len(prefix):])
               for words in matches), (prefix, required)


def row_commands(invocations, required_rows, golden):
    matches = [words for words in invocations if words[:2] == ["python", "rust/cli_harness"]]
    covered = set()
    for words in matches:
        options = {word.split("=", 1)[0] for word in words}
        if ("--golden" in words) != golden or {"--record", "--mutants", "--case"}.intersection(options):
            continue
        assert "--candidate" in words
        if not golden and "lease" in required_rows:
            assert "--skip-bank" not in words
        covered.update(words[index + 1] for index, word in enumerate(words[:-1]) if word == "--row")
    assert set(required_rows) <= covered, (required_rows, golden)


W1C_SUITES = ("w1c-doctor", "w1c-pairing", "w1c-connection", "w1c-connect")
CLI_SUITES = ("cli", "cli-store", "cli-startup")
UPDATER_SUITES = ("updater-1", "updater-2")
PARITY_SUITES = ["eval", *CLI_SUITES, *UPDATER_SUITES, *W1C_SUITES]
# The updater jobs run on hosted Windows only.
STATIC_EXCLUDE = [{"os": "ubuntu-latest", "suite": suite} for suite in UPDATER_SUITES]
# Each updater step: its job on hosted Windows, the shard that runs it
# everywhere else, and its test file.
UPDATER_PARTS = {
    "CLI updater transaction harness part 1": ("updater-1", "cli", "rust/cli_harness/test_update_transactions.py"),
    "CLI updater transaction harness part 2": ("updater-2", "cli-store",
                                               "rust/cli_harness/test_update_transactions_part2.py"),
}


def updater_condition(name):
    job, shard, _ = UPDATER_PARTS[name]
    return (f"${{{{ !cancelled() && (matrix.suite == '{job}' || (matrix.suite == '{shard}' && (runner.os == 'Linux' || "
            "runner.environment == 'self-hosted'))) && steps.shard_setup.outcome == 'success' }}")


def step_runs(step, lane, os_name, suite, setup="success", cancelled=False, failed=False):
    """Whether GitHub runs this parity step in that job."""
    from ci_budget import condition_text, truthy
    from parity_case_sets import Context

    class Job(Context):
        def lookup(self, path):
            if path == ["steps", "shard_setup", "outcome"]:
                return setup
            return super().lookup(path)

        def call(self, name):
            super().call(name)
            return {"cancelled": cancelled, "success": not (cancelled or failed), "failure": failed, "always": True}[name]

    result = truthy(Job({"os": os_name, "suite": suite}, lane).run(condition_text(str(step.get("if", "true")))))
    assert isinstance(result, bool), (step.get("name"), result)
    return result


def check_updater_parts(jobs):
    """Every updater transaction test file runs exactly once on each system
    of the hosted matrix and of the self-hosted lane."""
    from parity_scope import HOSTED_ONLY
    job = jobs["parity-checks"]
    steps, matrix = job["steps"], job["strategy"]["matrix"]
    excluded = {(pair["os"], pair["suite"]) for pair in matrix["exclude"]}
    lanes = {"github-hosted": [(os_name, suite) for os_name in matrix["os"] for suite in matrix["suite"]
                               if (os_name, suite) not in excluded],
             "self-hosted": [(os_name, suite) for os_name in matrix["os"] for suite in matrix["suite"]
                             if suite not in HOSTED_ONLY]}
    files = sorted(path.relative_to(ROOT).as_posix()
                   for path in (ROOT / "rust/cli_harness").glob("test_update_transactions*.py"))
    assert files == sorted(file for _, _, file in UPDATER_PARTS.values())
    for name, (own, shard, file) in UPDATER_PARTS.items():
        holders = [step for step in steps if any(file in words for words in commands(step.get("run", "")))]
        assert [step.get("name") for step in holders] == [name], file
        for lane, pairs in lanes.items():
            for os_name in matrix["os"]:
                ran = [suite for system, suite in pairs if system == os_name
                       and step_runs(holders[0], lane, os_name, suite)]
                home = own if (lane, os_name) == ("github-hosted", "windows-latest") else shard
                assert ran == [home], (file, lane, os_name, ran)
        # The job's setup has to succeed; a failure of another step does not
        # keep the tests from running, a cancelled run does.
        for system, suite in lanes["github-hosted"]:
            runs = step_runs(holders[0], "github-hosted", system, suite)
            assert step_runs(holders[0], "github-hosted", system, suite, failed=True) is runs
            assert not step_runs(holders[0], "github-hosted", system, suite, setup="failure")
            assert not step_runs(holders[0], "github-hosted", system, suite, cancelled=True)


# The W1-C step passes its rows through a PowerShell array (@golden), so
# row_commands() sees no --row there: the row list and how the golden pass is
# built from it are pinned here instead.
W1C_ROWS = ("transfer", "test_login", "doctor", "connect", "maintainer", "invite", "pair",
            "move", "tunnel", "console", "expose", "conductor_watch", "coordination_recovery", "maintainer_setup", "restore")
W1C_LINES = (
    "$golden = $rows | ForEach-Object { '--row'; $_ }",
)


def check_w1c_rows(script):
    lines = [line.strip() for line in script.splitlines()]
    literals = [line for line in lines if line.startswith("$rows = @(")]
    assert len(literals) == 1, literals
    assert literals[0] == "$rows = @(${{ matrix.w1c_rows }})"
    for line in W1C_LINES:
        assert line in lines, line
    invocations = commands(script)
    require_command(invocations, ("python", "rust/cli_harness", "@golden", "--golden"),
                    ("--candidate",), ("--record", "--mutants", "--case"))
    assert [words[:3] for words in invocations if words[:2] == ["python", "rust/cli_harness"]] \
        == [["python", "rust/cli_harness", "@golden"]]


def check_w1c_shards(jobs):
    job = jobs["parity-checks"]
    matrix = job["strategy"]["matrix"]
    assert matrix["os"] == SYSTEMS
    assert matrix["suite"] == PARITY_SUITES
    assert matrix["exclude"] == STATIC_EXCLUDE
    shards = [shard for shard in matrix["include"] if shard["suite"] in W1C_SUITES]
    assert len(shards) == len(W1C_SUITES)
    assert Counter(shard["suite"] for shard in shards) == Counter(W1C_SUITES)
    covered = []
    for shard in shards:
        assert set(shard) == {"suite", "w1c_rows", "w1c_timeout", "job_timeout"}
        assert re.fullmatch(r"'[a-z_]+'(?:, '[a-z_]+')*", shard["w1c_rows"])
        rows = re.findall(r"'([a-z_]+)'", shard["w1c_rows"])
        assert ("test_login" in rows) == (shard["suite"] == "w1c-connection")
        assert shard["w1c_timeout"] > 0
        assert shard["job_timeout"] > shard["w1c_timeout"]
        covered.extend(rows)
    assert Counter(covered) == Counter(W1C_ROWS), covered
    steps = {step.get("name"): step for step in job["steps"]}
    harness = steps["CLI W1-C golden harness"]
    assert harness["if"] == "startsWith(matrix.suite, 'w1c-')"
    assert harness["timeout-minutes"] == "${{ matrix.w1c_timeout }}"
    check_w1c_rows(harness["run"])
    setup = steps["Prepare disposable PostgreSQL for W1-C rows"]
    assert setup["if"] == harness["if"]
    assert setup["run"] == steps["Prepare disposable PostgreSQL for CLI lease row"]["run"]
    assert setup["env"] == steps["Prepare disposable PostgreSQL for CLI lease row"]["env"]
    assert job["steps"].index(setup) < job["steps"].index(harness)
    image = steps["Build the test_login container image"]
    assert image["if"] == "runner.os == 'Linux' && matrix.suite == 'w1c-connection'"
    assert image["run"] == "docker build -t pseudolife-pg:18 -f ops/Dockerfile.pg ops"
    assert job["steps"].index(image) < job["steps"].index(harness)
    # The Linux test_login golden is committed; the step that recorded it
    # from the Python oracle while it was absent left with the freeze.
    assert "Record the Linux test_login golden while it is absent" not in steps
    assert "Retain the recorded Linux test_login golden" not in steps
    assert (ROOT / "rust/cli_harness/goldens/test_login.linux.json").is_file()
    summaries = steps["Retain CLI harness summaries"]
    assert summaries["if"] == ("always() && (startsWith(matrix.suite, 'cli') || "
                               "startsWith(matrix.suite, 'w1c-'))")
    assert summaries["with"]["name"] == ARTIFACT_PREFIX + "cli-harness-${{ runner.os }}-${{ matrix.suite }}"
    assert summaries["with"]["path"] == "${{ runner.temp }}/cli-harness*.json"
    # A second explicit row invocation outside the shard step duplicates work.
    for step in job["steps"]:
        for words in commands(step.get("run", "")):
            if words[:2] == ["python", "rust/cli_harness"]:
                assert not any(word in W1C_ROWS for word in words)
    for step in job["steps"]:
        # The toolchain only where cargo or rustc runs: the suites that cache.
        if uses_action(step, "dtolnay/rust-toolchain"):
            assert step["if"] == "matrix.suite == 'eval' || matrix.suite == 'cli'" == CACHED_IF
        if uses_action(step, "Swatinem/rust-cache"):
            assert "w1c-" not in step["if"] and CACHED_SUITES == {"eval", "cli"}


def check_no_default_nextest(invocations):
    """The no-default Nextest runs the board tests, and only refuses to pass
    when its selection is empty."""
    assert len(invocations) == 1, invocations
    words = invocations[0]
    assert words[:3] == ["cargo", "nextest", "run"], words

    def value(option):
        assert words.count(option) == 1, (option, words)
        return words[words.index(option) + 1]
    for flag in ("--locked", "--no-default-features", "--lib"):
        assert flag in words, (flag, words)
    assert value("-p") == "pseudolife-stdio"
    # The glob, and the contract by name, so a missing contract is an error.
    tests = [words[i + 1] for i, word in enumerate(words[:-1]) if word == "--test"]
    assert tests == [NO_DEFAULT_TESTS, NO_DEFAULT_CONTRACT], tests
    assert value("-E") == NO_DEFAULT_FILTER
    assert value("--no-tests") == "fail"
    assert value("--profile") == "ci"
    # Nothing that turns the feature back on or runs a subset of the filter.
    assert not {"--features", "-F", "--all-features", "--workspace", "--all", "--partition",
                "--run-ignored", "--bin", "--bins", "--example", "--examples", "--bench",
                "--benches", "--tests", "--all-targets"}.intersection(
        word.split("=", 1)[0] for word in words), words


def test_codex_delivery_cfg_sites_stay_inside_the_no_default_filter():
    """Every codex-delivery cfg in the shim sits where the narrowed no-default
    Nextest looks: the sources in the board module, the tests in a
    tests/board_*.rs binary. A site elsewhere needs the filter widened."""
    shim = ROOT / "rust/shim"
    sources, tests = set(), set()
    for path in shim.rglob("*.rs"):
        relative = path.relative_to(ROOT).as_posix()
        if "/target/" in f"/{relative}":
            continue
        if 'feature = "codex-delivery"' in path.read_text(encoding="utf-8"):
            (tests if relative.startswith("rust/shim/tests/") else sources).add(relative)
    assert sources == DELIVERY_CFG_FILES, sources
    outside = {t for t in tests if not re.fullmatch(r"rust/shim/tests/board_[a-z0-9_]+\.rs", t)}
    assert not outside, outside
    # The feature-off contract binary exists, is compiled only without the
    # feature, and holds a test that runs, so the step cannot pass with it
    # empty while the board unit tests keep --no-tests satisfied.
    contract = (shim / "tests" / f"{NO_DEFAULT_CONTRACT}.rs").read_text(encoding="utf-8")
    assert contract.startswith('#![cfg(not(feature = "codex-delivery"))]\n')
    assert re.search(r"^#\[tokio::test\]\nasync fn \w+\(", contract, re.M), contract[:200]
    assert "#[ignore" not in contract


def check_executable_coverage(jobs):
    rust = {step.get("name"): step for job in RUST_CHECKS for step in jobs[job]["steps"]}
    require_command(commands(rust["Check write-path harness targets"]["run"]),
                    ("cargo", "check"), ("--locked", "--all-targets", "-p",
                                         "pseudolife-daemon", "--features", "harness,mutants"))
    require_command(commands(rust["Check generated daemon schema"]["run"]),
                    ("python", "rust/daemon/harness/gen_schema_sql.py"), ("--check",))
    assert rust["Check generated daemon schema"]["working-directory"] == "."
    for name, prefix in (("Check formatting", ("cargo", "fmt")),
                         ("Check all targets", ("cargo", "check")),
                         ("Clippy", ("cargo", "clippy")),
                         ("Nextest", ("cargo", "nextest", "run"))):
        if name == "Check formatting":
            require_command(commands(rust[name]["run"]), prefix, ("--all", "--check"))
            continue
        for no_defaults in (False, True):
            label = name + (" without default features" if no_defaults else "")
            if name == "Nextest" and no_defaults:
                check_no_default_nextest(commands(rust[label]["run"]))
                continue
            required = ("--locked", "--all-targets") + (("--no-default-features",) if no_defaults else ())
            if name == "Nextest":
                required += ("--profile", "ci")
            forbidden = ("--features", "--all-features") if no_defaults else ("--no-default-features",)
            require_command(commands(rust[label]["run"]), prefix, required, forbidden)
            if no_defaults:
                # Exactly the members with a default feature to switch off:
                # the rest would only rerun their default-feature build.
                assert not {"--workspace", "--all"}.intersection(commands(rust[label]["run"])[0]), label
                assert selected_packages(commands(rust[label]["run"])[0]) == default_feature_members(), label

    parity_steps = jobs["parity-checks"]["steps"]
    for step in parity_steps:
        for words in commands(step.get("run", "")):
            # Global Cargo options and a toolchain may precede the subcommand.
            cargo = words[1:] if words[0] == "cargo" else []
            cargo = cargo[:cargo.index("--")] if "--" in cargo else cargo
            assert "build" not in cargo, step.get("name")
    parity = {step.get("name"): step for step in parity_steps}
    # No job compares against a live Python oracle since the freeze.
    from inventory import live_invocations
    assert not live_invocations({"jobs": jobs}), live_invocations({"jobs": jobs})
    for name in RETIRED_STEPS:
        assert name not in parity and name not in rust, name
    check_w1c_shards(jobs)
    sent_yaml = parity["Compare sent YAML startup with PyYAML"]
    require_command(commands(sent_yaml["run"]), ("python", "-m", "pytest"),
                    ("rust/daemon/harness/test_sent_yaml.py",
                     "rust/daemon/harness/test_sent_yaml_mutants.py"), PYTEST_FILTERS)
    assert 'PSEUDOLIFE_SENT_YAML_BIN' in sent_yaml["run"]
    assert 'rust/target/release/pseudolife-stdio' in sent_yaml["run"]
    assert not any(words[0] == "cargo" for words in commands(sent_yaml["run"]))
    knobs = parity["Config knob golden"]
    require_command(commands(knobs["run"]), ("python", "-m", "pytest"),
                    ("rust/daemon/harness/test_config_knobs_golden.py",), PYTEST_FILTERS)
    assert knobs["timeout-minutes"] == 1
    # The mail, hook, episode and update rows replay their goldens in the
    # required cli shard, and so do lease and lease_operator.
    row_commands(commands(parity["CLI differential harness"]["run"]), ("mail", "hook", "episode", "update"), True)
    row_commands(commands(parity["CLI lease golden harness"]["run"]), ("lease",), True)
    row_commands(commands(parity["CLI lease operator golden harness"]["run"]), ("lease_operator",), True)
    require_command(commands(parity["CLI lease operator golden harness"]["run"]), ("python", "-m", "pytest"),
                    ("rust/cli_harness/test_lease_operator.py", "rust/cli_harness/test_lease_transport.py"),
                    PYTEST_FILTERS)
    require_command(commands(parity["CLI differential harness"]["run"]),
                    ("python", "-m", "pytest"),
                    ("rust/cli_harness/test_cli_harness.py", "rust/cli_harness/test_lease.py",
                     "rust/cli_harness/test_bank.py", "rust/cli_harness/test_backup.py",
                     "rust/cli_harness/test_update_wrappers_native.py"), PYTEST_FILTERS)
    backup_proofs = parity["CLI differential harness"]["run"]
    assert '$env:PSEUDOLIFE_RUST_BINARY = $candidate' in backup_proofs
    assert "$env:PSEUDOLIFE_BACKUP_NATIVE_REQUIRED = '1'" in backup_proofs
    # The updater transaction tests are split by test function into two
    # files of about equal hosted Windows time: each runs once per system and
    # lane, with the lane candidate and after its shard's every other step,
    # so neither hides the other's failures.
    check_updater_parts(jobs)
    steps = jobs["parity-checks"]["steps"]
    names = [step.get("name") for step in steps]
    for name, (_, shard, file) in UPDATER_PARTS.items():
        require_command(commands(parity[name]["run"]), ("python", "-m", "pytest"), (file,), PYTEST_FILTERS)
        assert "$env:PSEUDOLIFE_RUST_BINARY = $candidate" in parity[name]["run"]
        assert "rust/target/release" in parity[name]["run"]
        at = names.index(name)
        assert not [step.get("name") for step in steps[at + 1:]
                    if f"matrix.suite == '{shard}'" in str(step.get("if", ""))], name
        assert at < names.index("Retain parity pytest reports")
    at = min(names.index(name) for name in UPDATER_PARTS)
    # Its condition reads the shard's last shared setup step: one every
    # shard runs after the self-hosted yield and disk checks, unconditionally.
    setup = [i for i, step in enumerate(steps) if step.get("id") == "shard_setup"]
    assert len(setup) == 1 and setup[0] < at
    assert steps[setup[0]].get("name") == "Download harness candidate" and "if" not in steps[setup[0]]
    require_command(commands(parity["Prepare disposable PostgreSQL for CLI lease row"]["run"]),
                    ("python", "rust/cli_harness/lease_ci.py"))
    background = commands(parity["Daemon background pruning golden"]["run"])
    require_command(background, ("python", "-m", "pytest"),
                    ("rust/daemon/harness/test_background_harness.py",), PYTEST_FILTERS)
    require_command(background, ("python", "rust/daemon/harness/run.py", "golden"),
                    ("--rust-bin", "$candidate", "--only", "sweep-pruning", "--no-refusals"),
                    ("--record", "--mutants"))

    static = commands(parity["Daemon static HTTP golden"]["run"])
    require_command(static, ("python", "rust/daemon/harness/run.py", "golden"),
                    ("--rust-bin", "--only", "static-build", "static-paths", "static-missing", "static-root-link", "--out"),
                    ("--record", "--mutants"))
    require_command(static, ("python", "-m", "pytest"), ("rust/daemon/harness/test_static.py",), PYTEST_FILTERS)
    assert not any(words[0] == "cargo" for words in static)
    body = commands(parity["Daemon body admission golden"]["run"])
    require_command(body, ("python", "rust/daemon/harness/run.py", "golden"),
                    ("--rust-bin", "--only", "body-limits", "body-view-open", "body-pair-budget", "body-text-window", "--out"),
                    ("--record", "--mutants"))
    require_command(body, ("python", "-m", "pytest"), ("rust/daemon/harness/test_body_cases.py",), PYTEST_FILTERS)
    assert not any(words[0] == "cargo" for words in body)
    security = commands(parity["Daemon security admission golden"]["run"])
    require_command(security, ("python", "-m", "pytest"),
                    ("rust/daemon/harness/test_security_cases.py",
                     "rust/daemon/harness/test_principals_settle.py"), PYTEST_FILTERS)
    security_rows = ("security-open", "security-closed", "security-encodings",
                     "security-encoding-priority", "security-terminal-byte")
    require_command(security, ("python", "rust/daemon/harness/run.py", "golden"),
                    ("--rust-bin", "$candidate", "--only", "--out") + security_rows, ("--record",))
    assert not any(words[0] == "cargo" for words in security)
    # The loopback bind override's absence is asserted at the bind decision
    # by tests Nextest and the cli-store shard run, not by a step of its own.
    assert "Daemon override build configurations" not in rust
    startup = (ROOT / "rust/daemon/tests/security_startup.rs").read_text(encoding="utf-8")
    case = startup.split("#[test]\nfn the_test_loopback_bind_switch_leaves_a_production_wildcard_bind_alone() {\n", 1)
    assert len(case) == 2, "the bind-decision case is missing or not a plain #[test]"
    body = case[1].split("\n}\n", 1)[0]
    for var in ('("PSEUDOLIFE_DAEMON_TEST_LOOPBACK_BIND", "1")', '("PSEUDOLIFE_MCP_TRUST_BIND", "1")',
                '("PSEUDOLIFE_MCP_HOST", "0.0.0.0")'):
        assert var in body, var
    assert "#[ignore" not in startup
    # The release half: both release binaries, and the cases may not skip
    # (they are the only release-build check). Set before the pytest run.
    active = [line.strip() for line in parity["Daemon security admission golden"]["run"].splitlines()
              if line.strip() and not line.strip().startswith("#")]
    pytest_line = next(i for i, line in enumerate(active) if line.startswith("python -m pytest")
                       and "test_security_cases.py" in line)
    for setting in ("$env:PL_SECURITY_DEFAULT_BIN = $candidate",
                    "$env:PL_SECURITY_RELEASE_MUTANTS_BIN = $mutants",
                    "$env:PL_SECURITY_RELEASE_REQUIRED = '1'"):
        assert setting in active[:pytest_line], setting

    schema = commands(parity["Daemon schema startup parity"]["run"])
    # Both run the storage test executable the fixtures job built.
    require_command(schema, ("python", "rust/daemon/harness/schema_ci.py"),
                    ("--out", "--no-build", "--rust-test-bin", "$storageTest"),
                    ("--record-goldens", "--record-candidate", "--write", "--build-only"))
    assert not any(words[0] == "cargo" for words in schema)
    startup = commands(parity["Daemon resident startup parity"]["run"])
    require_command(startup, ("python", "rust/daemon/harness/startup_ci.py"),
                    ("--out", "--no-build", "--rust-test-bin", "--part"),
                    ("--record-goldens", "--record-candidate", "--write"))
    assert not any(words[0] == "cargo" for words in startup)
    for name in ("Daemon schema startup parity", "Daemon resident startup parity"):
        assert "Join-Path 'rust/target/storage-test' $testName" in parity[name]["run"], name
    embedding = parity["Offline embedding golden and mutant row"]
    invocations = commands(embedding["run"])
    require_command(invocations, ("python", "-m", "pytest"),
                    ("rust/daemon/harness/test_embedding.py",), PYTEST_FILTERS)
    require_command(invocations, ("python", "rust/daemon/harness/run.py", "embedding"),
                    ("--fixture", "--golden", "rust/daemon/harness/goldens/embedding-fixture.json", "--rust-bin", "--out"),
                    ("--record", "--record-candidate", "--write", "--model", "--mutant"))
    assert "rust/target/release" in embedding["run"]
    assert not any(words[:2] == ["cargo", "build"] for words in invocations)

    principal = parity["Principal store golden harness"]
    invocations = commands(principal["run"])
    require_command(invocations, ("python", "rust/daemon/harness/principals.py", "golden"),
                    ("--rust-bin", "--out"), ("--record", "--record-candidate", "--write", "--mutants"))
    lines = [line.strip() for line in principal["run"].splitlines()]
    assert [line for line in lines if re.match(r"\$binaryName\s*=", line)] == [
        "$binaryName = if ($IsWindows) { 'pseudolife-daemon.exe' } else { 'pseudolife-daemon' }"]
    assert [line for line in lines if re.match(r"\$candidate\s*=", line)] == [
        "$candidate = (Resolve-Path (Join-Path 'rust/target/release' $binaryName)).Path"]
    for words in invocations:
        if words[:2] == ["python", "rust/daemon/harness/principals.py"]:
            assert words.count("--rust-bin") == 1
            assert words[words.index("--rust-bin") + 1] == "$candidate"
    download = next(step for step in parity_steps
                    if uses_action(step, "actions/download-artifact"))
    assert download["with"] == {"name": "rust-shim-${{ runner.os }}", "path": "rust/target/release"}
    assert parity_steps.index(download) < parity_steps.index(principal)
    assert not any(words[:2] == ["cargo", "build"] for words in invocations)
    daemon_build = next(step for step in jobs["candidate-harness"]["steps"]
                        if step.get("name") == "Build embedding candidate")
    invocation = next(words for words in commands(daemon_build["run"])
                      if words[:2] == ["cargo", "build"])
    assert {"mutants", "principal-harness"} <= set(
        invocation[invocation.index("--features") + 1].split(","))
    steps = jobs["parity-checks"]["steps"]
    assert steps.index(parity["Prepare disposable PostgreSQL for CLI lease row"]) < steps.index(principal)
    upload = next(step for step in steps if step.get("name") == "Retain principal store outcomes")
    assert upload["if"] == "always() && matrix.suite == 'cli-store'"
    graph = commands(parity["Graph store golden harness"]["run"])
    row_parser = argparse.ArgumentParser(add_help=False)
    row_parser.add_argument("--row", choices=["store", "read"], default="store")
    for mode in ("golden",):
        for row in ("store", "read"):
            matches = [words for words in graph if words[:3] ==
                       ["python", "rust/daemon/harness/graph_store.py", mode]]
            # Match argparse's default, equals form and last-selector-wins rule.
            matches = [words for words in matches if
                       row_parser.parse_known_args(words[3:])[0].row == row]
            require_command(matches, ("python", "rust/daemon/harness/graph_store.py", mode),
                            ("--candidate", "--out"), ("--record",))
    require_command(graph, ("python", "rust/daemon/harness/gen_graph_unicode.py", "--check"))
    require_command(graph, ("python", "rust/daemon/harness/test_graph_store_harness.py"))
    require_command(graph, ("python", "rust/daemon/harness/test_graph_read_compare.py"))


def workflow():
    """rust.yml as the nightly runs it: the scope-chosen parity matrix
    expanded to every suite (rust/ci/parity_scope.py; test_parity_scope.py
    pins the expressions and the per-pull-request selection)."""
    from parity_scope import resolve
    return resolve(yaml.safe_load(WORKFLOW.read_text(encoding="utf-8")))


# A harness named by path in any spelling (rust/cli_harness runs as a
# directory; ./, ${{ github.workspace }}/ and backslash forms) or by module.
HARNESS = re.compile(r"rust[/\\.](?:daemon[/\\.]harness|cli_harness)")
RECORDING_FLAGS = ("--record-candidate", "--write")
LOGGING = {"echo", "printf", "Write-Host", "Write-Output", "Write-Warning", "Write-Error"}
SEPARATORS = {";", "&&", "||", "|", "&"}
# The variables rust.yml's harness commands use today, allowed by name; any
# other $var, $env:VAR or @var in a harness command could carry a recording
# flag the scan cannot see, so it fails closed. ${{ }} is a GitHub
# expression, filled in from workflow data before the step runs.
ALLOWED_VARIABLES = {"candidate", "storageTest", "handoff", "binaryName", "cancelLog", "RUNNER_TEMP", "golden"}
VARIABLE = re.compile(r"\$\{\{|\$\{?(?:env:)?(\w+)|(?:^|(?<==))@(\w+)")


def recording_flag(word):
    """A recording flag, or an abbreviation argparse could expand to one."""
    flag = word.split("=", 1)[0]
    return len(flag) > 2 and flag.startswith("--") and any(full.startswith(flag) for full in RECORDING_FLAGS)


def unexplained_variables(words):
    names = []
    for word in words:
        for match in VARIABLE.finditer(word):
            if match.group(0) != "${{" and (match.group(1) or match.group(2)) not in ALLOWED_VARIABLES:
                names.append(match.group(0))
    return names


def recording_harness_lines(script):
    """Each line of a step's script with a harness command that passes a
    recording flag or an unexplained variable. Continued lines (a trailing
    backslash or backtick) are joined first, and each line is split into
    commands on ; && || | and &, so a logging command does not exempt the
    harness run beside it. A line that names a harness but does not parse
    counts, so the scan fails closed."""
    found, pending = [], ""
    for raw in script.splitlines():
        line = pending + raw.strip()
        if line.endswith(("\\", "`")):
            pending = line[:-1] + " "
            continue
        pending = ""
        if not HARNESS.search(line):
            continue
        lexer = shlex.shlex(line, posix=True, punctuation_chars=";&|")
        lexer.whitespace_split = True
        lexer.commenters = "#"
        # Backslash is a path separator in PowerShell, not an escape; a quote
        # it would have escaped leaves the line unparsable, which counts.
        lexer.escape = ""
        try:
            tokens = list(lexer)
        except ValueError:
            found.append(line)
            continue
        commands, command = [], []
        for token in tokens + [";"]:
            if token in SEPARATORS:
                commands.append(command)
                command = []
            else:
                command.append(token)
        for words in commands:
            if not words or words[0] in LOGGING or not any(HARNESS.search(word) for word in words):
                continue
            if any(recording_flag(word) for word in words) or unexplained_variables(words):
                found.append(line)
                break
    return found


@pytest.mark.parametrize("line", [
    "python rust/daemon/harness/principals.py golden --rust-bin $c --out o.json --write",
    "python rust/cli_harness --row mail --golden --candidate $candidate --record-candidate --out x",
    "python rust/cli_harness/runner.py rows \\\n  --record-candidate=1",
    "& python rust/daemon/harness/schema_ci.py `\n  --record-candidate",
    "python rust/daemon/harness/startup_ci.py --record-c --w --out o",
    "python ./rust/daemon/harness/startup_ci.py --out o --write",
    "python ${{ github.workspace }}/rust/daemon/harness/startup_ci.py --out o --write",
    "python rust\\daemon\\harness\\startup_ci.py --out o --write",
    "python -m rust.cli_harness --row mail --write",
    'python rust/daemon/harness/startup_ci.py --out "a --write',
    # A logging command beside the run does not exempt it, nor does a flag
    # carried in a variable.
    "echo start; python rust/daemon/harness/startup_ci.py --out o --write",
    "Write-Host go && python rust/cli_harness --row x --record-candidate",
    '$f = "--write"; python rust/daemon/harness/startup_ci.py --out o $f',
    "python rust/daemon/harness/startup_ci.py --out o @extra",
    "python rust/daemon/harness/startup_ci.py --out $env:OTHER_FLAGS",
    "python rust/daemon/harness/startup_ci.py --out o | tee log; python rust/cli_harness --write",
])
def test_the_recording_flag_scan_finds_a_recording_harness_run(line):
    assert recording_harness_lines(line) != []


@pytest.mark.parametrize("line", [
    # A value that merely names the flag, a pytest filter, a comment, a log line.
    "python rust/daemon/harness/principals.py golden --out write.json",
    "python -m pytest -q rust/daemon/harness/test_x.py -k write",
    "python rust/daemon/harness/startup_ci.py --out o  # never --write",
    'Write-Host "python rust/daemon/harness/startup_ci.py --record-candidate --write records goldens"',
    "python rust/cli_harness --row mail --golden --candidate $candidate -v --out x",
    "python tools/other.py --write",
    "echo python rust/cli_harness --row x --write",
    "echo done; python rust/daemon/harness/startup_ci.py --out o",
    # The variables rust.yml uses, and a GitHub expression.
    "python rust/cli_harness @golden --candidate $candidate -v --out (Join-Path $env:RUNNER_TEMP 'x.json')",
    "python rust/daemon/harness/startup_ci.py --no-build --rust-test-bin $candidate --part ${{ matrix.part }} --out o",
])
def test_the_recording_flag_scan_passes_a_checking_run(line):
    assert recording_harness_lines(line) == []


def test_no_workflow_step_turns_a_golden_check_into_a_rewrite():
    """CI's harness steps compare against committed goldens; with
    --record-candidate or --write a step would record the candidate and
    could rewrite the golden it is meant to check."""
    harness_lines = 0
    workflows = sorted((ROOT / ".github" / "workflows").glob("*.y*ml"))
    for path in workflows:
        jobs = yaml.safe_load(path.read_text(encoding="utf-8")).get("jobs") or {}
        for job, spec in jobs.items():
            for step in spec.get("steps") or []:
                script = str(step.get("run", ""))
                harness_lines += sum(1 for line in script.splitlines() if HARNESS.search(line))
                assert recording_harness_lines(script) == [], (path.name, job, step.get("name"))
    # rust.yml alone runs the CLI harness rows and the daemon harnesses.
    assert harness_lines > 20 and any(path.name == "rust.yml" for path in workflows)


def test_shards_cover_both_systems_and_build_once():
    jobs = workflow()["jobs"]
    for name in (*RUST_CHECKS, "candidate", "parity-checks"):
        assert jobs[name]["strategy"]["matrix"]["os"] == SYSTEMS
        assert jobs[name]["strategy"]["fail-fast"] is False
        assert not jobs[name].get("continue-on-error", False)
    # ops/integrate.py reads the golden replay in the job of this name.
    assert jobs["rust"]["name"] == "Rust / ${{ matrix.os }}"
    assert jobs["rust-lint"]["name"] == "Rust lint / ${{ matrix.os }}"
    for name, system in zip(("parity", "parity-windows"), SYSTEMS, strict=True):
        assert jobs[name]["name"] == f"Parity / {system}"
        assert jobs[name]["runs-on"] == system
        assert "strategy" not in jobs[name]
    assert jobs["parity-checks"]["needs"] == ["scope", "candidate", "candidate-harness", "fixtures", "parity-pool"]
    rust_steps = jobs["rust"]["steps"]
    # No job builds the debug mutants daemon (the bind fixture): the fixtures
    # job's copy left with the live security checks, its only consumer, on
    # 16 November 2026, and the Rust job's on 29 November 2026.
    for job in jobs.values():
        for step in job.get("steps") or []:
            for words in commands(str(step.get("run", ""))):
                assert not builds_debug_mutants_daemon(words), step.get("name")
    uploads = [step for step in rust_steps if uses_action(step, "actions/upload-artifact")]
    assert len(uploads) == 1
    assert uploads[0]["name"] == "Retain ordinary PR parity precheck case IDs"
    assert uploads[0]["with"]["path"] == "${{ runner.temp }}/pr-precheck-public/**/*.json"
    assert uploads[0]["if"] == "always() && steps.precheck.outputs.enabled == 'true'"
    fixtures = jobs["fixtures"]
    assert fixtures["strategy"]["matrix"]["os"] == SYSTEMS
    assert fixtures["strategy"]["fail-fast"] is False
    assert fixtures["name"] == "Fixtures / ${{ matrix.os }}"
    fixture_steps = {step.get("name"): step for step in fixtures["steps"]}
    require_command(commands(fixture_steps["Build the daemon storage test executable"]["run"]),
                    ("python", "rust/daemon/harness/schema_ci.py", "--build-only"), ("--test-bin-out",))
    # The client's executable, for its database tests (#2504), travels in the
    # same artifact (test_database_tests_lane.py: the step that runs it).
    client = fixture_steps["Build the client library test executable"]
    assert client["if"] == "runner.os == 'Linux'"
    require_command(commands(client["run"]),
                    ("python", "rust/daemon/harness/schema_ci.py", "--build-only"), ("--client", "--test-bin-out"))
    assert "-Destination 'rust/target/storage-test/pseudolife-stdio-lib-test'" in client["run"]
    assert "rust/target/storage-test/pseudolife-stdio-lib-test" in fixture_steps[
        "Retain daemon storage test executable"]["with"]["path"].split()
    # No job builds, keeps or fetches the debug bind fixture any more: no
    # step names its artifact, and outside the Rust job (whose PR precheck
    # runs its own debug build) none reads or writes rust/target/debug.
    assert not [(name, step.get("name")) for name, job in jobs.items() for step in job.get("steps", [])
                if "daemon-bind-fixture" in json.dumps(step)
                or ("rust/target/debug" in json.dumps(step) and name != "rust")]
    assert jobs["parity-checks"]["strategy"]["matrix"]["suite"] == PARITY_SUITES
    # The dep-info check after the build reruns its command and finds every
    # unit fresh (ops/codeql_depinfo.py), so it builds nothing.
    builds = [step for name in ("rust", "candidate", "parity-checks")
              for step in jobs[name]["steps"]
              if "cargo build --locked --release --bin pseudolife-stdio" in step.get("run", "")
              and "ops/codeql_depinfo.py" not in step["run"]]
    assert len(builds) == 1
    assert builds[0]["run"].strip() == "cargo build --locked --release --bin pseudolife-stdio --bin pseudolife-daemon -j 3"
    assert not any("schema_ci.py" in step.get("run", "")
                   for step in jobs["candidate"]["steps"])
    stored = fixture_steps["Retain daemon storage test executable"]
    fetched = next(step for step in jobs["parity-checks"]["steps"]
                   if step.get("name") == "Download daemon storage test executable")
    assert stored["with"]["name"] == fetched["with"]["name"] == "daemon-storage-test-${{ runner.os }}"
    assert stored["with"]["if-no-files-found"] == "error"
    # cli-startup's schema and startup goldens, and the hosted Linux
    # cli-store shard's board database regressions (#2251), run it.
    assert fetched["if"] == "matrix.suite == 'cli-startup' || (matrix.suite == 'cli-store' && runner.os == 'Linux')"
    assert fetched["with"]["path"] == "rust/target/storage-test"
    # Read-only: the Rust job's own key, never saved from here.
    cache = next(step for step in fixtures["steps"] if uses_action(step, "Swatinem/rust-cache"))
    assert cache["with"] == {"prefix-key": WEEKLY_PREFIX, "workspaces": "rust", "shared-key": "rust",
                             "save-if": False}


def test_original_checks_remain_gated_on_the_expected_shards():
    jobs = workflow()["jobs"]
    # Keep an editable check inventory, not a frozen historical workflow:
    # future rows and diagnostic flags may extend a check's command.
    for job, inventory in (*((half, dict.fromkeys(checks)) for half, checks in RUST_CHECKS.items()),
                           ("parity-checks", PARITY_CHECKS)):
        for name, suite in inventory.items():
            matches = [step for step in jobs[job]["steps"] if step.get("name") == name]
            assert len(matches) == 1, name
            actual = matches[0]
            assert actual.get("run", "").strip(), name
            assert not actual.get("continue-on-error", False)
            expected = ("startsWith(matrix.suite, 'w1c-')" if suite == "w1c" else
                        f"startsWith(matrix.suite, '{suite[:-1]}')" if suite and suite.endswith("*") else
                        f"matrix.suite == '{suite}'" if suite else None)
            if name in ("Daemon resident startup parity", "Daemon resident startup parity part 2"):
                expected = "${{ !cancelled() && matrix.suite == 'cli-startup' && steps.startup_setup.outcome == 'success' }}"
            if name in UPDATER_PARTS:
                expected = updater_condition(name)
            if job in RUST_CHECKS:
                expected = QUIET_CONDITIONS[job] if name == QUIET else RUST_CHECK_CONDITIONS.get(name)
            assert actual.get("if") == expected, name
    check_executable_coverage(jobs)


def pinned_downloads():
    """(workflow, job, step, the command's words) of every download a run:
    script makes from another host."""
    found = []
    for path in sorted((ROOT / ".github/workflows").glob("*.yml")):
        for script in workflow_parts(path.read_text(encoding="utf-8"))[1]:
            for dialect in _dialects(script) or ():
                if dialect == "python":
                    continue
                for command in scan(script.text, dialect):
                    words = [word.text for word in command.words]
                    if words and words[0].lower() in DOWNLOADERS and any(
                            "://" in word and not LOOPBACK.match(word) for word in words):
                        found.append((path.name, script.job, script.step, words))
    return found


def test_every_pinned_download_tries_again():
    # One 504 from the server of the pinned test runner failed a whole Rust
    # job before it compiled anything (issue #2563).
    downloads = pinned_downloads()
    assert {(name, job) for name, job, _, _ in downloads} == {
        ("rust.yml", "rust"), ("rust.yml", "rust-lint"), ("rust.yml", "stress-build"), ("rust.yml", "stress")}
    assert len(downloads) == 8  # Windows and Linux in each
    for name, job, step, words in downloads:
        options = dict(zip(words, words[1:]))
        where = f"{name} {job} {step!r}"
        assert words[0] == "curl" and "--fail" in words, where
        # Without --retry-all-errors curl gives up at once on a refused
        # connection; PowerShell's -MaximumRetryCount only covers HTTP errors.
        assert int(options["--retry"]) >= 3 and "--retry-all-errors" in words, where
        assert {"--connect-timeout", "--max-time", "--retry-max-time"} <= set(words), where


# It rests on a real server and process, and curl's options mean the same on
# both systems, so Windows' runners are not asked to prove it too.
@pytest.mark.skipif(sys.platform == "win32", reason="curl's retry options are proved on Linux")
def test_a_pinned_download_survives_a_short_outage(tmp_path):
    from http.server import BaseHTTPRequestHandler, HTTPServer
    import threading
    answers = []

    class Outage(BaseHTTPRequestHandler):
        def do_GET(self):
            answers.append(self.path)
            if len(answers) == 1:
                self.send_error(504)
            elif len(answers) == 2:
                self.close_connection = True  # no answer at all
            else:
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"archive")

        def log_message(self, *_):
            pass

    server = HTTPServer(("127.0.0.1", 0), Outage)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        words = pinned_downloads()[0][3]
        words[words.index("--retry-delay") + 1] = "1"  # the test need not wait out the real pauses
        words[words.index("--output") + 1] = str(tmp_path / "archive")
        words[-1] = f"http://127.0.0.1:{server.server_port}/archive"
        result = subprocess.run([*words, "--noproxy", "*"], capture_output=True, text=True, timeout=120)
        assert result.returncode == 0, result.stderr
        assert (tmp_path / "archive").read_bytes() == b"archive" and len(answers) == 3
    finally:
        server.shutdown()
        server.server_close()


def test_a_red_rust_job_reports_every_lint_and_test_failure():
    import tomllib
    jobs = workflow()["jobs"]
    named = {step.get("name"): step for half in RUST_CHECKS for step in jobs[half]["steps"]}
    # The conditions read these steps' outcomes, so each id names its step in
    # the half that reads it.
    nextest = ("install_nextest", "Install pinned nextest in the runner temporary directory")
    for half, ids in (("rust", (nextest, ("pdfium", "Provision the pinned PDFium library for the PDF tests"))),
                      ("rust-lint", (nextest, ("check_all", "Check all targets"),
                                     ("check_no_default", "Check all targets without default features")))):
        steps = jobs[half]["steps"]
        for step_id, name in ids:
            assert [step.get("name") for step in steps if step.get("id") == step_id] == [name], step_id
        read = set(re.findall(r"steps\.(\w+)\.", " ".join(str(step.get("if", "")) for step in steps)))
        assert read <= {step.get("id") for step in steps}, half
    assert "if" not in named["Install pinned nextest in the runner temporary directory"]
    # The PDF tests need PDFium, and it builds only the daemon, so it is
    # provisioned after setup whichever feature set's compile check failed.
    assert named["Provision the pinned PDFium library for the PDF tests"]["if"] == f"${{{{ !cancelled() && {SETUP_DONE} }}}}"
    # It reads the binary Nextest built, so it still runs only when every
    # step before it succeeded.
    assert named["Check Windows client DLL imports"]["if"] == "runner.os == 'Windows'"
    # A failing lint or test step still fails the job.
    for name in (*RUST_CHECK_CONDITIONS, QUIET):
        assert not named[name].get("continue-on-error", False), name
    # Both Nextest steps select the profile, and it reports every failure.
    for name in ("Nextest", "Nextest without default features"):
        words = commands(named[name]["run"])[0]
        assert words[words.index("--profile") + 1] == "ci", name
        assert "--fail-fast" not in words, name
    config = tomllib.loads((ROOT / "rust/.config/nextest.toml").read_text(encoding="utf-8"))
    profile = config["profile"]["ci"]
    assert profile["fail-fast"] is False
    # It inherits the default profile's slow-timeout and retries nothing.
    assert "slow-timeout" not in profile and "slow-timeout" in config["profile"]["default"]
    assert "retries" not in profile and "retries" not in config["profile"]["default"]


def test_the_live_comparison_jobs_and_dispatch_modes_are_gone():
    # The Python freeze (14 November 2026): the frozen judge probes, the
    # Windows live job, the nightly body evidence and the wait-mail capture
    # compared the candidate with a live Python oracle, and left CI.
    raw = yaml.safe_load(WORKFLOW.read_text(encoding="utf-8"))
    for name in RETIRED_JOBS:
        assert name not in raw["jobs"], name
    inputs = raw[True]["workflow_dispatch"]["inputs"]
    assert inputs["mode"]["options"] == ["ci", "stress"]
    assert "case_list" not in inputs
    # The stress loop's oracle binding and its frozen_head input left with
    # the live selections that needed them.
    assert "frozen_head" not in inputs


def test_artifact_is_from_this_run_and_executable_on_linux():
    job = workflow()["jobs"]["parity-checks"]
    download = next(s for s in job["steps"] if uses_action(s, "actions/download-artifact"))
    assert download["with"] == {"name": "rust-shim-${{ runner.os }}", "path": "rust/target/release"}
    permission = next(s for s in job["steps"] if s.get("name") == "Restore executable permission")
    assert permission["if"] == "runner.os == 'Linux'"
    assert shlex.split(permission["run"]) == ["chmod", "+x",
        "rust/target/release/pseudolife-stdio", "rust/target/release/pseudolife-daemon",
        "rust/target/release/pseudolife-daemon-static"]
    candidate = workflow()["jobs"]["candidate"]
    harness = workflow()["jobs"]["candidate-harness"]
    fetched = next(s for s in job["steps"] if s.get("name") == "Download harness candidate")
    assert fetched["with"] == {"name": "rust-shim-harness-${{ runner.os }}", "path": "rust/target/release"}
    assert job["steps"].index(download) < job["steps"].index(fetched) < job["steps"].index(permission)
    build = next(s for s in harness["steps"] if s.get("name") == "Build embedding candidate")
    require_command(commands(build["run"]), ("cargo", "build"),
                    ("--locked", "--release", "-p", "pseudolife-daemon", "--bins", "--features"))
    invocation = next(words for words in commands(build["run"]) if words[:2] == ["cargo", "build"])
    assert "mutants" in invocation[invocation.index("--features") + 1].split(",")
    harness_upload = next(s for s in harness["steps"] if uses_action(s, "actions/upload-artifact"))
    assert harness_upload["with"]["name"] == fetched["with"]["name"]
    assert {"rust/target/release/pseudolife-daemon", "rust/target/release/pseudolife-daemon.exe"} <= set(harness_upload["with"]["path"].splitlines())
    upload = next(s for s in candidate["steps"] if uses_action(s, "actions/upload-artifact"))
    # Both artifacts download into one directory: the default daemon ships
    # only as -static, so the mutants build is the one pseudolife-daemon.
    assert not {"rust/target/release/pseudolife-daemon", "rust/target/release/pseudolife-daemon.exe"} & set(upload["with"]["path"].splitlines())
    preserved = next(s for s in candidate["steps"] if s.get("name") == "Retain default static candidate")
    assert preserved.get("working-directory") == "${{ github.workspace }}"
    names = [s.get("name") for s in candidate["steps"]]
    assert names.index("Build candidate") < names.index("Retain default static candidate")
    assert "Build embedding candidate" not in names
    assert {"rust/target/release/pseudolife-daemon-static", "rust/target/release/pseudolife-daemon-static.exe"} <= set(upload["with"]["path"].splitlines())
    assert "Copy-Item -LiteralPath" in preserved["run"]
    static = next(s for s in job["steps"] if s.get("name") == "Daemon static HTTP golden")
    assert "'pseudolife-daemon-static.exe'" in static["run"]
    assert "'pseudolife-daemon-static'" in static["run"]

    background = next(s for s in job["steps"] if s.get("name") == "Daemon background pruning golden")
    assert "Join-Path 'rust/target/release' $binaryName" in background["run"]

def test_daemon_artifact_is_built_once_and_shared_with_graph():
    jobs = workflow()["jobs"]
    # A stress loop's copy of the build runs instead of it, never beside it
    # (test_stress.py pins the copy equal).
    builds = [step for name, job in jobs.items() if not name.startswith("stress-")
              for step in job.get("steps", [])
              if "cargo build" in step.get("run", "") and
              "-p pseudolife-daemon" in step["run"]
              # The dep-info check reruns the build all fresh (ops/codeql_depinfo.py).
              and "ops/codeql_depinfo.py" not in step["run"]]
    assert len(builds) == 1
    assert builds[0] in jobs["candidate-harness"]["steps"]
    words = commands(builds[0]["run"])[0]
    assert {"--locked", "--release", "--bins"} <= set(words)
    assert {"graph-harness", "mutants"} <= set(words[words.index("--features") + 1].split(","))
    upload = next(s for s in jobs["candidate-harness"]["steps"]
                  if s.get("with", {}).get("name") == "rust-shim-harness-${{ runner.os }}")
    for binary in ("pseudolife-daemon", "graph-contract"):
        for suffix in ("", ".exe"):
            assert f"rust/target/release/{binary}{suffix}" in upload["with"]["path"].splitlines()
    steps = jobs["parity-checks"]["steps"]
    download = next(s for s in steps if uses_action(s, "actions/download-artifact")
                    and s.get("with", {}).get("name") == upload["with"]["name"])
    assert "if" not in download
    assert download["with"]["path"] == "rust/target/release"
    permission = next(s for s in steps if s.get("name") == "Restore graph store executable permission")
    assert permission["if"] == "matrix.suite == 'cli-store' && runner.os == 'Linux'"
    assert permission["run"] == "chmod +x rust/target/release/graph-contract"


GATE_NEEDS = ["scope", "rust", "rust-lint", "candidate", "parity-checks"]
# The gate's first step fails when a job it needs was cancelled, and its
# verdict step then skips, so the failed step itself says a cancel caused it.
CANCELLED_IF = "${{ contains(needs.*.result, 'cancelled') }}"
CANCELLED_STEP = {"name": "A needed job was cancelled", "if": CANCELLED_IF, "run": "exit 1"}
VERDICT_IF = "${{ !contains(needs.*.result, 'cancelled') }}"
# The weekday and Sunday schedules run the same required Rust checks; only
# the weekday one may reuse a passed push on the same SHA (test_docs_scope.py).
NIGHTLY = "23 3 * * 1-6"
WEEKLY = "23 3 * * 0"


def gate_steps(jobs=None):
    """(the cancelled-need step, the verdict step) of the Parity gate."""
    steps = (jobs or workflow()["jobs"])["parity"]["steps"]
    assert len(steps) == 2 and steps[0] == CANCELLED_STEP, steps
    assert steps[1]["if"] == VERDICT_IF
    return steps[0], steps[1]


def run_verdict(needs, event):
    import os
    return subprocess.run(["pwsh", "-NoProfile", "-Command", gate_steps()[1]["run"]],
                          env=dict(os.environ, GATE_RESULTS=json.dumps(needs), GATE_EVENT=event),
                          capture_output=True, text=True)


def run_gate(needs, event):
    """The gate as GitHub runs it: a cancelled need fails the first step and
    skips the verdict; otherwise the verdict step decides."""
    gate_steps()
    if any(need.get("result") == "cancelled" for need in needs.values()):
        return subprocess.CompletedProcess([], 1, "", "a needed job was cancelled")
    return run_verdict(needs, event)


@pytest.mark.parametrize("event", ["schedule", "push", "pull_request", "merge_group", "workflow_dispatch"])
@pytest.mark.parametrize("output", ["true", "false", "", None])
def test_only_verified_schedules_reuse_push_coverage(event, output):
    needs = {name: {"result": "success"} for name in GATE_NEEDS}
    needs["scope"]["outputs"] = {"push_passed": output}
    for name in ("rust", "rust-lint", "parity-checks"):
        needs[name]["result"] = "skipped"
    assert run_gate(needs, event).returncode == (0 if event == "schedule" and output == "true" else 1)


@pytest.mark.parametrize("dependency", GATE_NEEDS)
@pytest.mark.parametrize("result", ["failure", "cancelled", "skipped"])
def test_reused_push_cannot_hide_a_nightly_failure(dependency, result):
    needs = {name: {"result": "success"} for name in GATE_NEEDS}
    needs["scope"]["outputs"] = {"push_passed": "true"}
    for name in ("rust", "rust-lint", "parity-checks"):
        needs[name]["result"] = "skipped"
    needs[dependency]["result"] = result
    allowed = dependency in ("rust", "rust-lint", "parity-checks") and result == "skipped"
    assert run_gate(needs, "schedule").returncode == (0 if allowed else 1)


@pytest.mark.parametrize("dependency", GATE_NEEDS)
@pytest.mark.parametrize("event", ["pull_request", "merge_group", "push", "schedule",
                                   "workflow_dispatch"])
@pytest.mark.parametrize("base", ["all-success", "docs-only", "ordinary-pr"])
def test_a_cancelled_need_fails_the_gate_as_the_verdict_alone_did(dependency, event, base):
    # The cancelled-need step changes which step fails, not the gate's
    # result: the verdict step alone also fails a cancelled need. The one
    # exception is `scope` cancelled while every other need passed, which
    # the verdict never checked (it reads only scope's outputs) and the gate
    # now fails: reachable only when `scope` alone ran past its timeout,
    # since its dependents run under `!cancelled()`.
    needs = copy.deepcopy({"all-success": {n: {"result": "success"} for n in GATE_NEEDS},
                           "docs-only": DOCS_ONLY_SKIP, "ordinary-pr": ORDINARY_PR_SKIP}[base])
    needs[dependency]["result"] = "cancelled"
    stricter = dependency == "scope" and base == "all-success"
    assert run_verdict(needs, event).returncode == (0 if stricter else 1)
    assert run_gate(needs, event).returncode == 1


@pytest.mark.parametrize("result", ["success", "failure", "cancelled", "skipped", ""])
@pytest.mark.parametrize("dependency", ["parity-checks"])
@pytest.mark.parametrize("event", ["pull_request", "merge_group", "push", "schedule", "workflow_dispatch"])
def test_required_parity_gate_fails_closed(result, dependency, event):
    gate = workflow()["jobs"]["parity"]
    assert gate["needs"] == GATE_NEEDS
    assert gate["if"].startswith("always() &&")
    step = gate_steps()[1]
    assert step["env"] == {"GATE_RESULTS": "${{ toJSON(needs) }}", "GATE_EVENT": "${{ github.event_name }}"}
    needs = {name: {"result": "success"} for name in gate["needs"]}
    needs[dependency]["result"] = result
    # On the Sunday weekly run (the schedule run_verdict passes by default).
    executed = run_verdict(needs, event)
    accepted = result == "success"
    assert executed.returncode == (0 if accepted else 1), executed.stderr


@pytest.mark.parametrize("event", ["push", "pull_request", "merge_group", "schedule", "workflow_dispatch"])
@pytest.mark.parametrize("parity_any", ["false", "true", "", None])
def test_only_a_push_with_no_parity_pairs_left_skips_the_parity_checks(event, parity_any):
    # A master push whose merged batch passed every pair gets an empty matrix
    # (parity_scope's parity_any=false), so parity-checks is skipped.
    needs = {name: {"result": "success"} for name in GATE_NEEDS}
    needs["scope"]["outputs"] = {"parity_any": parity_any}
    needs["parity-checks"]["result"] = "skipped"
    accepted = event == "push" and parity_any == "false"
    assert run_verdict(needs, event).returncode == (0 if accepted else 1)
    # It never excuses a failed or cancelled parity job, nor a skipped Rust job.
    needs["parity-checks"]["result"] = "failure"
    assert run_verdict(needs, event).returncode == 1
    needs["parity-checks"]["result"] = "skipped"
    for half in RUST_CHECKS:
        alone = copy.deepcopy(needs)
        alone[half]["result"] = "skipped"
        assert run_verdict(alone, event).returncode == 1, half


BUILD_JOBS = ("candidate", "candidate-harness", "fixtures")


def test_the_artifact_builds_skip_only_on_scopes_builds_false():
    # The one clause each build job gains; scope's `builds` comes from
    # parity_scope.builds_needed, so an empty or failed scope still builds.
    jobs = workflow()["jobs"]
    for job_id in BUILD_JOBS:
        assert jobs[job_id]["if"].endswith(" && needs.scope.outputs.builds != 'false' }}"), job_id
        assert jobs[job_id]["if"].count("needs.scope.outputs.builds") == 1, job_id
    # The parity jobs and the pool read the builds' results, so they skip
    # with them; nothing else on a push needs them (a stress loop builds its
    # own candidates in its stress-candidate jobs).
    readers = {job_id for job_id, job in jobs.items()
               if set(BUILD_JOBS) & set([job.get("needs")] if isinstance(job.get("needs"), str)
                                        else job.get("needs", []))}
    assert readers == {"parity-pool", "parity-checks", "parity-selfhosted", "parity", "parity-windows"}
    for value, builds in (("false", False), ("true", True), ("", True)):
        clause = github_expression("needs.scope.outputs.builds != 'false'",
                                   {"needs.scope.outputs.builds": value})
        assert clause == str(builds).lower(), value


# Each case starts one pwsh: every value pair on a push, and the accepting
# pair on every other event (the eval shard runs all of rust/ci).
NO_BUILDS_CASES = ([("push", parity_any, builds) for parity_any in ("false", "true", "", None)
                    for builds in ("false", "true", "", None)]
                   + [(event, "false", "false") for event in ("pull_request", "merge_group", "schedule",
                                                              "workflow_dispatch")])


@pytest.mark.parametrize("event, parity_any, builds", NO_BUILDS_CASES)
def test_only_a_push_with_no_pairs_and_no_builds_left_skips_the_candidate(event, parity_any, builds):
    # A master push whose merged batch passed every pair and all six builds
    # (parity_scope's builds=false, which needs parity_any=false) skips the
    # candidate with parity-checks; the gate reports success, not a missing
    # candidate.
    needs = {name: {"result": "success"} for name in GATE_NEEDS}
    needs["scope"]["outputs"] = {"parity_any": parity_any, "builds": builds}
    needs["candidate"]["result"] = "skipped"
    needs["parity-checks"]["result"] = "skipped"
    accepted = event == "push" and parity_any == "false" and builds == "false"
    executed = run_verdict(needs, event)
    assert executed.returncode == (0 if accepted else 1), executed.stderr


@pytest.mark.parametrize("change", ["candidate failure", "candidate cancelled", "rust skipped",
                                    "parity-checks failure", "parity_any true"])
def test_the_no_builds_skip_never_excuses_anything_else(change):
    # The accepting push outputs, with one thing not as the skip leaves it.
    needs = {name: {"result": "success"} for name in GATE_NEEDS}
    needs["scope"]["outputs"] = {"parity_any": "false", "builds": "false"}
    needs["candidate"]["result"] = "skipped"
    needs["parity-checks"]["result"] = "skipped"
    name, value = change.split()
    if name == "parity_any":
        # builds=false with pairs left (parity_scope never writes it, but the
        # gate must not rely on that): parity-checks ran, the candidate did not.
        needs["scope"]["outputs"]["parity_any"] = value
        needs["parity-checks"]["result"] = "success"
    else:
        needs[name]["result"] = value
    assert run_gate(needs, "push").returncode == 1


def test_a_failed_scope_never_excuses_a_skipped_candidate():
    needs = {name: {"result": "skipped"} for name in GATE_NEEDS}
    needs["rust"]["result"] = needs["rust-lint"]["result"] = "success"
    needs["scope"] = {"result": "failure", "outputs": {"parity_any": "false", "builds": "false"}}
    assert run_verdict(needs, "push").returncode == 1


DOCS_ONLY_SKIP = {"scope": {"result": "success", "outputs": {"rust": "false"}},
                  "rust": {"result": "skipped"}, "rust-lint": {"result": "skipped"},
                  "candidate": {"result": "skipped"},
                  "parity-checks": {"result": "skipped"}}


@pytest.mark.parametrize("event", ["pull_request", "merge_group", "push"])
def test_parity_gate_accepts_a_classified_documentation_only_change(event):
    executed = run_gate(DOCS_ONLY_SKIP, event)
    assert executed.returncode == 0, executed.stderr


@pytest.mark.parametrize("event", ["schedule", "workflow_dispatch"])
def test_parity_gate_rejects_a_docs_skip_on_schedule_or_dispatch(event):
    assert run_gate(DOCS_ONLY_SKIP, event).returncode == 1


@pytest.mark.parametrize("scope", [
    {"result": "success", "outputs": {"rust": "true"}},
    {"result": "success", "outputs": {}},
    {"result": "failure", "outputs": {"rust": "false"}},
    {"result": "skipped", "outputs": {}},
    {"result": "cancelled", "outputs": {"rust": "false"}},
])
@pytest.mark.parametrize("event", ["pull_request", "merge_group", "push"])
def test_parity_gate_rejects_skips_scope_did_not_choose(scope, event):
    needs = copy.deepcopy(DOCS_ONLY_SKIP)
    needs["scope"] = scope
    assert run_gate(needs, event).returncode == 1


@pytest.mark.parametrize("job", ["rust", "rust-lint", "candidate", "parity-checks"])
@pytest.mark.parametrize("result", ["failure", "cancelled", ""])
@pytest.mark.parametrize("event", ["pull_request", "push"])
def test_parity_gate_still_fails_a_broken_job_on_a_docs_change(job, result, event):
    needs = copy.deepcopy(DOCS_ONLY_SKIP)
    needs[job]["result"] = result
    assert run_gate(needs, event).returncode == 1


# An ordinary pull request (not from integrate/*): scope says full=false, the
# Rust job runs and must pass, and the candidate build and parity matrix skip.
ORDINARY_PR_SKIP = {"scope": {"result": "success", "outputs": {"rust": "true", "full": "false"}},
                    "rust": {"result": "success"}, "rust-lint": {"result": "success"},
                    "candidate": {"result": "skipped"},
                    "parity-checks": {"result": "skipped"}}


def test_parity_gate_accepts_an_ordinary_pull_request_without_parity():
    executed = run_gate(ORDINARY_PR_SKIP, "pull_request")
    assert executed.returncode == 0, executed.stderr


@pytest.mark.parametrize("event", ["merge_group", "push", "schedule", "workflow_dispatch"])
def test_parity_gate_accepts_the_fast_lane_skip_only_on_pull_requests(event):
    assert run_gate(ORDINARY_PR_SKIP, event).returncode == 1


@pytest.mark.parametrize("scope", [
    {"result": "success", "outputs": {"rust": "true", "full": "true"}},
    {"result": "success", "outputs": {"rust": "true"}},
    {"result": "failure", "outputs": {"rust": "true", "full": "false"}},
    {"result": "skipped", "outputs": {}},
    {"result": "cancelled", "outputs": {"full": "false"}},
])
def test_parity_gate_rejects_a_fast_lane_skip_scope_did_not_choose(scope):
    needs = copy.deepcopy(ORDINARY_PR_SKIP)
    needs["scope"] = scope
    assert run_gate(needs, "pull_request").returncode == 1


@pytest.mark.parametrize("job, result", [("rust", "skipped"), ("rust", "failure"),
                                         ("rust", "cancelled"), ("rust", ""),
                                         ("rust-lint", "skipped"), ("rust-lint", "failure"),
                                         ("rust-lint", "cancelled"), ("rust-lint", ""),
                                         ("candidate", "failure"),
                                         ("candidate", "cancelled"), ("parity-checks", "failure"),
                                         ("parity-checks", "")])
def test_parity_gate_still_requires_the_rust_job_on_an_ordinary_pull_request(job, result):
    # Only candidate and parity-checks may skip; both halves of the Rust
    # checks are the fast lane, and one alone never passes for both.
    needs = copy.deepcopy(ORDINARY_PR_SKIP)
    needs[job]["result"] = result
    assert run_gate(needs, "pull_request").returncode == 1


@pytest.mark.parametrize("half", RUST_CHECKS)
@pytest.mark.parametrize("event", ["pull_request", "merge_group", "push", "schedule", "workflow_dispatch"])
@pytest.mark.parametrize("base", ["all-success", "ordinary-pr"])
def test_the_gate_fails_without_either_half_of_the_rust_checks(half, event, base):
    needs = copy.deepcopy({"all-success": {n: {"result": "success"} for n in GATE_NEEDS},
                           "ordinary-pr": ORDINARY_PR_SKIP}[base])
    if base == "all-success":
        assert run_gate(needs, event).returncode == 0
    needs[half] = {"result": "skipped"}
    assert run_gate(needs, event).returncode == 1
    del needs[half]  # a half the gate no longer needs has no result at all
    assert run_gate(needs, event).returncode == 1


BATCH_REF = "integrate/2026-10-21-batch-1"


def run_scope(monkeypatch, event, files, git_exit=0, base_ref="refs/heads/master", fetch_exit=0,
              head_ref=None):
    """The scope step's outputs, in order. `head_ref` is github.head_ref, set
    by Actions only for pull requests: by default a batch branch's, which
    runs everything its diff needs."""
    from rust.ci import docs_scope

    if head_ref is None:
        head_ref = BATCH_REF if event == "pull_request" else ""
    step = next(s for s in workflow()["jobs"]["scope"]["steps"] if s.get("id") == "scope")
    assert step["env"] == {"EVENT_NAME": "${{ github.event_name }}",
                           "MERGE_GROUP_BASE_REF": "${{ github.event.merge_group.base_ref }}",
                           "HEAD_REF": "${{ github.head_ref }}",
                           "GITHUB_TOKEN": "${{ github.token }}"}
    # Stand in for `git fetch` and `git diff`, the step's only external inputs.
    # A pull request diffs its merge commit against the base parent; a merge
    # group fetches master's tip and diffs that against the group head, so
    # every unmerged queue entry counts whatever merge_group.base_sha names.
    def git(*args):
        if event == "merge_group" and args == ("fetch", "--no-tags", "--depth=1", "origin", base_ref):
            if fetch_exit:
                raise subprocess.CalledProcessError(fetch_exit, args)
            return ""
        base = "FETCH_HEAD" if event == "merge_group" else "HEAD^1"
        # Renames must list both paths or a move from code to docs looks safe.
        assert args == ("diff", "--raw", "-z", "--no-renames", base, "HEAD", "--")
        if git_exit:
            raise subprocess.CalledProcessError(git_exit, args)
        return "".join(f":100644 100644 1111111 2222222 M\0{path}\0" for path in files)

    monkeypatch.setattr(docs_scope, "git", git)
    full, rust = docs_scope.rust_scope({"EVENT_NAME": event, "HEAD_REF": head_ref,
                                       "MERGE_GROUP_BASE_REF": base_ref})
    return [f"full={str(full).lower()}", f"rust={str(rust).lower()}"]


DOCS_ONLY_CHANGES = [
    ["CLAUDE.md"],
    ["README.md", "CHANGELOG.md", "changelog.d/2026-10-17-x.md"],
    ["docs/guide/configuration.md", "docs/atlas/atlas.json", "llms.txt", "llms-full.txt"],
    ["examples/hook-instructions.md", "frontend/README.md", "README.zh-CN.md"],
    ["docs/images/diagram.svg"],
    ["docs/runbooks/note.MD", "docs/images/diagram.PNG"],
    # The port's plan pages no Rust or parity job reads (parity_scope.RUST_PLAN_DOCS).
    ["rust/CUTOVER.md"],
    ["rust/CUTOVER.md", "rust/DEV.md", "rust/SEMANTICS-CHECKLIST.md", "CLAUDE.md"],
]
CODE_CHANGES = [
    ["CLAUDE.md", "rust/README.md"],
    ["rust/daemon/src/main.rs"],
    ["evals/README.md"],
    ["pseudolife_memory/README.md"],
    ["plugin/README.md"],
    ["plugin/hooks/session-start.sh"],
    ["ops/README.md"],
    ["tests/README.md"],
    [".github/workflows/rust.yml"],
    [".github/PULL_REQUEST_TEMPLATE.md"],
    ["pyproject.toml"],
    ["README.md", "pseudolife_memory/service.py"],
    ["docs/helper.py"],
    ["docs/atlas/atlas.js"],
    ["docs/run.ps1"],
    ["docs/setup.sh"],
    ["notes.txt"],
    ["src.md.py"],
    ["RUST/README.md"],
    # Near misses of the plan pages: one a job reads, another directory, case,
    # suffix, and a plan page beside code.
    ["rust/PARITY.md"],
    ["rust/PORTING.md"],
    ["rust/PORT-STATE.md"],
    ["rust/daemon/CUTOVER.md"],
    ["RUST/CUTOVER.md"],
    ["rust/cutover.md"],
    ["rust/CUTOVER.md.txt"],
    ["rust/CUTOVER.md", "rust/daemon/src/main.rs"],
    ["Rust/daemon/notes.md"],
    ["Plugin/skills/x/SKILL.md"],
    ['"docs/caf\\303\\251.md"'],
]


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
@pytest.mark.parametrize("files", DOCS_ONLY_CHANGES)
def test_scope_skips_a_documentation_only_pull_request(monkeypatch, files, event):
    assert run_scope(monkeypatch, event, files) == ["full=true", "rust=false"]


@pytest.mark.parametrize("event, ref, full", [
    ("pull_request", "docs/topic", "false"),
    ("pull_request", BATCH_REF, "true"),
    ("merge_group", "", "true"),
])
@pytest.mark.parametrize("path", ["examples/CLAUDE.memory.md", "frontend/public/vendor/README.md"])
def test_checkout_runtime_input_still_runs_the_rust_job(monkeypatch, event, ref, full, path):
    assert run_scope(monkeypatch, event, [path], head_ref=ref) == [f"full={full}", "rust=true"]


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
@pytest.mark.parametrize("files", CODE_CHANGES)
def test_scope_runs_everything_for_any_other_change(monkeypatch, files, event):
    assert run_scope(monkeypatch, event, files) == ["full=true", "rust=true"]


@pytest.mark.skipif(sys.platform == "win32", reason="baseline workflow comparison runs on Linux")
def test_pr_and_batch_doc_selection_matches_master(tmp_path, monkeypatch):
    from parity_scope import select
    from pr_precheck import rows_for

    paths = ["README.md", "docs/guide/configuration.md", "docs/dev/merge-batches.md",
             "docs/specs/2026-10-19-merge-queue.md", "AGENTS.md", "CONTRIBUTING.md",
             "examples/CLAUDE.memory.md", "examples/hook-instructions.md", "examples/commands/dream.md",
             "docs/atlas/atlas.json", "docs/images/diagram.svg", "docs/images/diagram.png",
             "docs/atlas/atlas.html", "llms.txt", "llms-full.txt", "rust/CUTOVER.md",
             ".claude/skills/release-procedure/SKILL.md", "CHANGELOG.md", "changelog.d/note.md",
             "docs/i18n/README.source.md", "docs/notes.txt", "docs/notes.rst", "docs/diagram.pdf"]
    master = "5318cf0593484d15b8c32122c9689d13ebd680cc"

    def source(path):
        result = subprocess.run(["git", "show", f"{master}:{path}"], cwd=ROOT,
                                capture_output=True, check=False)
        if result.returncode:
            pytest.skip("pinned master baseline is absent from this checkout")
        return result.stdout

    modules = tmp_path / "rust/ci"
    modules.mkdir(parents=True)
    for name in ("parity_scope.py", "pr_precheck.py"):
        (modules / name).write_bytes(source(f"rust/ci/{name}"))
    probe = ("import json,sys; from parity_scope import select; from pr_precheck import rows_for; "
             "paths = json.load(sys.stdin); "
             "print(json.dumps([[select('pull_request', [p])[0], rows_for(p, {})] for p in paths]))")
    baseline = subprocess.check_output([sys.executable, "-c", probe], cwd=modules,
                                       input=json.dumps(paths), text=True)
    # The updater jobs are newer than the pinned master; they always run beside
    # cli and cli-store, whose tests they took on hosted Windows.
    chosen = [select("pull_request", [path])[0] for path in paths]
    assert all(set(UPDATER_SUITES) <= set(suites) for suites in chosen)
    assert [[[suite for suite in suites if suite not in UPDATER_SUITES], list(rows_for(path, {}))]
            for suites, path in zip(chosen, paths)] == json.loads(baseline)

    old_scope = next(step["run"] for step in yaml.safe_load(source(".github/workflows/rust.yml"))
                     ["jobs"]["scope"]["steps"] if step.get("id") == "scope")
    fake_git = r'''
function git {
    $global:LASTEXITCODE = 0
    if ($args[0] -ceq "diff") { ConvertFrom-Json $env:W59_SCOPE_PATHS }
}
'''
    script = tmp_path / "master-scope.ps1"
    script.write_text(fake_git + "\n" + old_scope, encoding="utf-8")
    # The installer copies this checkout input into the destination's AGENTS.md.
    # The Rust job now checks it even though legacy per-suite and golden
    # selection still match the baseline above.
    scope_paths = [path for path in paths if path != "examples/CLAUDE.memory.md"]
    for event, ref in (("pull_request", "docs/topic"), ("pull_request", BATCH_REF), ("merge_group", "")):
        env = dict(os.environ, EVENT_NAME=event, HEAD_REF=ref, MERGE_GROUP_BASE_REF="refs/heads/master",
                   GITHUB_OUTPUT=str(tmp_path / "github-output"), W59_SCOPE_PATHS=json.dumps(scope_paths))
        baseline = subprocess.check_output(["pwsh", "-NoProfile", "-File", str(script)], env=env, text=True)
        expected = [line for line in baseline.splitlines() if line.startswith(("full=", "rust="))]
        assert expected == [f"full={str(ref != 'docs/topic').lower()}", "rust=false"]
        for path in scope_paths:
            assert run_scope(monkeypatch, event, [path], head_ref=ref) == expected, path


def test_scope_runs_everything_for_a_mixed_merge_group(monkeypatch):
    # A docs PR and a code PR queued together: the group is not docs-only.
    group = ["CLAUDE.md", "docs/guide/configuration.md", "rust/daemon/src/main.rs"]
    assert run_scope(monkeypatch, "merge_group", group) == ["full=true", "rust=true"]


@pytest.mark.parametrize("base_ref, fetch_exit", [
    ("", 0), ("master", 0), ("refs/heads/topic", 0), ("refs/heads/master2", 0),
    ("REFS/HEADS/MASTER", 0), ("refs/heads/master", 128)])
def test_scope_runs_everything_without_a_fetched_master_tip(monkeypatch, base_ref, fetch_exit):
    assert run_scope(monkeypatch, "merge_group", ["CLAUDE.md"], base_ref=base_ref,
                     fetch_exit=fetch_exit) == ["full=true", "rust=true"]


@pytest.mark.parametrize("event", ["schedule", "workflow_dispatch"])
def test_scope_does_not_shortcut_events_without_a_diff(monkeypatch, event):
    assert run_scope(monkeypatch, event, ["docs/note.md"]) == ["full=true", "rust=true"]


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
@pytest.mark.parametrize("files, git_exit", [([], 0), (["CLAUDE.md"], 128)])
def test_scope_runs_everything_on_an_empty_or_unreadable_diff(monkeypatch, files, git_exit, event):
    assert run_scope(monkeypatch, event, files, git_exit) == ["full=true", "rust=true"]


# Ordinary pull requests skip the candidate build and the parity matrix (their
# integration batch's integrate/* pull request runs them) but keep the Rust job.
ORDINARY_REFS = ["claude/some-change", "fix/x", "integrate", "integrated/x",
                 "Integrate/2026-10-21-batch-1", "x/integrate/y", "master"]


@pytest.mark.parametrize("head_ref", ORDINARY_REFS)
@pytest.mark.parametrize("files, rust", [(["rust/daemon/src/main.rs"], "true"),
                                         (["pseudolife_memory/service.py"], "true"),
                                         (["CLAUDE.md"], "false")])
def test_scope_marks_an_ordinary_pull_request_not_full(monkeypatch, head_ref, files, rust):
    # `rust` is still classified by the diff, so the Rust job runs for code.
    assert run_scope(monkeypatch, "pull_request", files, head_ref=head_ref) == ["full=false", f"rust={rust}"]


@pytest.mark.parametrize("ci_input", [".github/workflows/rust.yml", ".github/workflows/ci.yml",
                                      "pyproject.toml", "ops/requirements.lock.txt",
                                      "rust/Cargo.lock", "frontend/package-lock.json",
                                      "rust/rust-toolchain.toml"])
def test_scope_keeps_an_ordinary_pull_request_changing_ci_inputs_fast(monkeypatch, ci_input):
    # Only batches spend the heavy lanes (maintainer, 2026-10-29). A workflow
    # or dependency edit runs its full lanes on its batch's head, under the
    # edited workflow, before it can reach master.
    assert run_scope(monkeypatch, "pull_request", ["rust/daemon/src/main.rs", ci_input],
                     head_ref="claude/some-change") == ["full=false", "rust=true"]


@pytest.mark.parametrize("files, git_exit", [([], 0), (["rust/daemon/src/main.rs"], 128)])
def test_scope_keeps_an_ordinary_pull_request_with_an_unreadable_diff_full(monkeypatch, files,
                                                                          git_exit):
    assert run_scope(monkeypatch, "pull_request", files, git_exit,
                     head_ref="claude/some-change") == ["full=true", "rust=true"]


@pytest.mark.parametrize("head_ref", [BATCH_REF, "integrate/2026-10-07-rust-modes", ""])
def test_scope_runs_everything_for_a_batch_or_unnamed_pull_request(monkeypatch, head_ref):
    # An empty head ref (Actions did not supply one) fails safe to full.
    assert run_scope(monkeypatch, "pull_request", ["rust/daemon/src/main.rs"],
                     head_ref=head_ref) == ["full=true", "rust=true"]


@pytest.mark.parametrize("event", ["merge_group", "push", "schedule", "workflow_dispatch"])
def test_scope_reads_the_head_ref_only_for_pull_requests(monkeypatch, event):
    assert run_scope(monkeypatch, event, ["rust/daemon/src/main.rs"],
                     head_ref="claude/some-change") == ["full=true", "rust=true"]


def concurrency_group(event, ref="refs/heads/master", mode=None, run_id="101", head_ref=""):
    """Evaluate the workflow's group expression the way Actions does."""
    expression = workflow()["concurrency"]["group"]
    assert expression.startswith("${{ ") and expression.endswith(" }}")
    body = expression[4:-3]
    # Actions' && / || return an operand, like Python's and / or.
    assert set(re.findall(r"[a-z_.]+(?=\s*[!=]=)", body)) <= {"github.event_name",
                                                             "github.head_ref"}
    body = body.replace("&&", " and ").replace("||", " or ")
    body = re.sub(r"!(?=[A-Za-z])", " not ", body)
    body = body.replace("github.event_name", "event").replace("github.head_ref", "head_ref")
    body = body.replace("github.run_id", "run_id").replace("github.workflow", "'Rust shim'")
    body = body.replace("github.ref", "ref")
    import ast
    tree = ast.parse(body, mode="eval")
    allowed = (ast.Expression, ast.BoolOp, ast.And, ast.Or, ast.Compare, ast.Eq, ast.NotEq,
               ast.UnaryOp, ast.Not, ast.Name, ast.Load, ast.Constant, ast.Call)
    # Only comparisons, and/or/not and format()/startsWith() calls.
    assert all(isinstance(node, allowed) for node in ast.walk(tree)), body
    assert all(node.func.id in ("format", "startsWith")
               for node in ast.walk(tree) if isinstance(node, ast.Call))
    return eval(compile(tree, "<concurrency>", "eval"),
                {"__builtins__": {}, "format": lambda text, *args: text.format(*args),
                 # Actions' startsWith ignores case.
                 "startsWith": lambda text, prefix: text.lower().startswith(prefix.lower())},
                {"event": event, "mode": mode, "run_id": run_id, "ref": ref,
                 "head_ref": head_ref})


def test_only_an_ordinary_pull_request_supersedes_its_own_runs():
    # A newer push to an ordinary pull request cancels its older run, per PR.
    pr1 = concurrency_group("pull_request", "refs/pull/1/merge", head_ref="fix/x", run_id="1")
    assert pr1 == concurrency_group("pull_request", "refs/pull/1/merge", head_ref="fix/x",
                                    run_id="2")
    assert pr1 != concurrency_group("pull_request", "refs/pull/2/merge", head_ref="fix/y")
    assert workflow()["concurrency"]["cancel-in-progress"] is True
    # Every other run has a group of its own, so nothing cancels it (a newer
    # run in a group cancels a pending one even without cancel-in-progress):
    # master pushes, the nightly, manual CI, wait-mail captures, stress
    # loops, merge groups and integrate/* batch runs.
    queued = "refs/heads/gh-readonly-queue/master/pr-830-" + "a" * 40
    for kwargs in ({"event": "push"}, {"event": "schedule"},
                   {"event": "workflow_dispatch", "mode": "ci"},
                   {"event": "workflow_dispatch", "mode": "wait-mail"},
                   {"event": "workflow_dispatch", "mode": "stress"},
                   {"event": "merge_group", "ref": queued},
                   {"event": "pull_request", "ref": "refs/pull/3/merge",
                    "head_ref": "integrate/2026-10-29-batch-1"},
                   {"event": "pull_request", "ref": "refs/pull/3/merge", "head_ref": ""}):
        assert concurrency_group(**kwargs, run_id="1") != concurrency_group(**kwargs, run_id="2")
        assert concurrency_group(**kwargs, run_id="1") != pr1


def test_merge_queue_trigger_and_image_base():
    events = workflow().get("on", workflow().get(True))
    assert "merge_group" in events and "pull_request" in events
    step = next(s for s in workflow()["jobs"]["daemon-image"]["steps"]
                if s.get("id") == "image-inputs")
    assert step["env"]["BASE_SHA"] == ("${{ github.event.pull_request.base.sha || "
                                       "github.event.merge_group.base_sha || github.event.before }}")


def test_image_job_proves_cached_models_without_network_and_retains_result():
    steps = workflow()["jobs"]["daemon-image"]["steps"]
    proof = next(step for step in steps if step.get("name") == "Prove network-disabled model reads after a cold restart")
    provision = next(step for step in steps if step.get("name") == "Prove offline health and authenticated CPU query inference")
    assert steps.index(proof) > steps.index(provision)
    assert proof["if"] == "steps.image-inputs.outputs.needed == 'true'"
    require_command(commands(proof["run"]), ("python", "rust/daemon/harness/image_model_proof.py"),
                    ("--image", "--postgres-image", "--models", "--out"))
    assert "w3j-daemon-rust:prep" in proof["run"]
    assert "pgvector/pgvector:0.8.7-pg18-bookworm" in proof["run"]
    assert '"$RUNNER_TEMP/daemon-models"' in proof["run"]
    upload = next(step for step in steps if step.get("name") == "Retain network-disabled model proof")
    assert upload["if"] == "always() && steps.image-inputs.outputs.needed == 'true'"
    assert upload["with"]["path"] == "${{ runner.temp }}/image-model-proof.json"
    assert upload["with"]["if-no-files-found"] == "error"


# The image job's steps that build no image from this tree (the contract
# tests may still start stock containers when Docker works): they run on
# every event, ordinary pull requests included, because they run nowhere else.
IMAGE_STATIC_STEPS = ("actions/checkout", "actions/setup-python",
                      "Select changed image inputs", "Check the opt-in container contract")
IMAGE_GATE = "steps.image-inputs.outputs.needed == 'true'"


def image_step_label(step):
    return step.get("name") or pinned_action(step.get("uses")) or step.get("uses")


def image_steps_outside_the_gate(steps):
    """Steps that break the split: a static step with a condition, or any
    other step (a build, a run, a cache or an upload) without the gate."""
    wrong = []
    for step in steps:
        condition = step.get("if", "")
        if image_step_label(step) in IMAGE_STATIC_STEPS:
            if condition:
                wrong.append(image_step_label(step))
        elif condition not in (IMAGE_GATE, "always() && " + IMAGE_GATE):
            wrong.append(image_step_label(step))
    return wrong


def github_expression(expression, context):
    """Evaluate a GitHub expression of `name == 'x' && name != 'y'` clauses,
    rendered the way an env value receives it ('true' or 'false'); any other
    shape fails the test rather than guessing."""
    result = True
    for clause in expression.split("&&"):
        match = re.fullmatch(r"\s*([\w.]+)\s*(==|!=)\s*'([^']*)'\s*", clause)
        assert match, clause
        name, operator, literal = match.groups()
        result = result and ((context[name] == literal) == (operator == "=="))
    return str(result).lower()


def test_ordinary_pull_requests_keep_only_the_static_image_steps():
    jobs = workflow()["jobs"]
    steps = jobs["daemon-image"]["steps"]
    assert [image_step_label(s) for s in steps[:len(IMAGE_STATIC_STEPS)]] == list(IMAGE_STATIC_STEPS)
    assert image_steps_outside_the_gate(steps) == []
    # An ordinary pull request (not an `integrate/*` batch, so scope says
    # `full=false`), and only from a scope job that succeeded (a failed one
    # may still publish `full`). Written out here rather than read from the
    # Rust job's precheck `if`, which carries its own platform condition.
    inputs = next(s for s in steps if s.get("id") == "image-inputs")
    expression = ("github.event_name == 'pull_request' && needs.scope.outputs.full == 'false'"
                  " && needs.scope.result == 'success'")
    assert inputs["env"]["ORDINARY_PR"] == "${{ " + expression + " }}"
    require_command(commands(inputs["run"]), ("python", "rust/daemon/container_inputs.py"),
                    ("--base", "--head", "--ordinary-pr", "--github-output"))
    assert '--ordinary-pr "$ORDINARY_PR"' in inputs["run"]
    sys.path.insert(0, str(ROOT / "rust" / "daemon"))
    try:
        from container_inputs import builds_image
    finally:
        sys.path.pop(0)
    # (event, scope's `full`, scope's result) -> builds when the image inputs
    # changed, evaluating the workflow's own expression.
    rendered = inputs["env"]["ORDINARY_PR"].removeprefix("${{ ").removesuffix(" }}")
    for event, full, result, builds in (("pull_request", "false", "success", False),
                                        ("pull_request", "false", "failure", True),
                                        ("pull_request", "", "failure", True),
                                        ("pull_request", "true", "success", True),
                                        ("pull_request", "", "success", True),
                                        ("merge_group", "true", "success", True),
                                        ("push", "true", "success", True),
                                        ("push", "", "failure", True),
                                        ("schedule", "true", "success", True),
                                        ("workflow_dispatch", "true", "success", True)):
        ordinary = github_expression(rendered, {"github.event_name": event,
                                                "needs.scope.outputs.full": full,
                                                "needs.scope.result": result})
        assert builds_image(True, ordinary) is builds, (event, full, result)
        assert builds_image(False, ordinary) is False, (event, full, result)


@pytest.mark.parametrize("mutation", ["drop a build gate", "gate a static step", "ungate the upload"])
def test_the_image_step_split_check_catches_each_break(mutation):
    steps = copy.deepcopy(workflow()["jobs"]["daemon-image"]["steps"])
    if mutation == "drop a build gate":
        next(s for s in steps if s.get("name") == "Build the CPU image without publishing").pop("if")
    elif mutation == "gate a static step":
        next(s for s in steps if s.get("name") == "Check the opt-in container contract")["if"] = IMAGE_GATE
    else:
        next(s for s in steps if s.get("name") == "Retain network-disabled model proof")["if"] = "always()"
    assert image_steps_outside_the_gate(steps) != []


def test_scope_gates_every_heavy_job_and_fails_safe():
    jobs = workflow()["jobs"]
    scope = jobs["scope"]
    assert scope["runs-on"] == "ubuntu-latest" and "needs" not in scope
    assert scope["outputs"] == {"rust": "${{ steps.scope.outputs.rust }}",
                                "docs": "${{ steps.scope.outputs.docs }}",
                                "full": "${{ steps.scope.outputs.full }}",
                                "parity": "${{ steps.parity.outputs.parity }}",
                                "parity_selfhosted": "${{ steps.parity.outputs.selfhosted }}",
                                "batch_passed": "${{ steps.batch.outputs.passed }}",
                                "push_passed": "${{ steps.push.outputs.passed }}",
                                "parity_any": "${{ steps.parity.outputs.parity_any }}",
                                # parity_scope.builds_needed: false only on a push whose
                                # batch passed every pair and all six builds.
                                "builds": "${{ steps.parity.outputs.builds }}",
                                # parity_scope.linux_rows: false only on a pull request
                                # whose diff does not reach the row.
                                "migrate_flat": "${{ steps.parity.outputs.migrate_flat }}",
                                # The Linux pool's exact-case batch ref (test_linux_pool_workflow.py).
                                "integrate": "${{ steps.trusted.outputs.integrate }}"}
    checkout = next(s for s in scope["steps"] if uses_action(s, "actions/checkout"))
    assert checkout["with"]["fetch-depth"] == 2
    gated = ("${{ !cancelled() && (github.event_name != 'workflow_dispatch' || inputs.mode != 'ci' || needs.scope.result == 'success') "
             "&& (github.event_name != 'workflow_dispatch' || %s) "
             "&& needs.scope.outputs.rust != 'false'%s }}")
    # All of them are ordinary CI: a stress loop builds the candidates it
    # opens in its own stress-candidate jobs. Only the candidate build (and through it the parity matrix) leaves an
    # ordinary pull request; the Rust job and the image job's static steps
    # are its fast lanes (the image build and run wait for the batch).
    # The image check also leaves a master push whose merged batch passed it
    # on the same tree (ops/ci_batch_passed.py); a failed scope runs it.
    for name, mode, full in (("rust", "inputs.mode == 'ci'", ""),
                             ("rust-lint", "inputs.mode == 'ci'", ""),
                             ("candidate", "inputs.mode == 'ci'",
                              " && needs.scope.outputs.full != 'false' && needs.scope.outputs.builds != 'false'"),
                             ("daemon-image", "inputs.mode == 'ci'",
                              " && !contains(fromJSON(needs.scope.outputs.batch_passed || '[]'), "
                              "'Rust daemon / disposable image')")):
        assert jobs[name]["needs"] == "scope", name
        expected = gated % (mode, full)
        if name in ("rust", "rust-lint", "daemon-image"):
            expected = expected.replace("&& (github.event_name != 'workflow_dispatch' || inputs.mode == 'ci')",
                                        "&& needs.scope.outputs.push_passed != 'true' && (github.event_name != 'workflow_dispatch' || inputs.mode == 'ci')")
        assert jobs[name]["if"] == expected, name
    # Parity checks inherit the skip through their needs.
    # Their success checks name rust and candidate: the implicit success()
    # would also cover scope. Parity checks need scope for their matrix, so a
    # failed scope fails them (and the gate) instead of skipping them.
    # The shards read nothing from the Rust job; the gate still needs it.
    assert jobs["parity-checks"]["needs"] == ["scope", "candidate", "candidate-harness", "fixtures", "parity-pool"]
    assert jobs["parity-checks"]["if"].startswith("${{ !cancelled() && ")
    assert jobs["parity-checks"]["if"].endswith(
        "&& needs.candidate.result == 'success' && needs.candidate-harness.result == 'success' "
        "&& needs.fixtures.result == 'success' }}")
    assert jobs["fixtures"]["needs"] == "scope"
    assert jobs["candidate-harness"]["needs"] == "scope"
    assert jobs["candidate-harness"]["if"] == jobs["candidate"]["if"]
    assert jobs["fixtures"]["if"] == gated % ("inputs.mode == 'ci'", " && needs.scope.outputs.full != 'false'"
                                                                    " && needs.scope.outputs.builds != 'false'")
    assert {"rust", "rust-lint"} <= set(jobs["parity"]["needs"])
    assert jobs["parity"]["needs"][0] == "scope"


@pytest.mark.parametrize("name", ["CLI lease golden harness", "Daemon background pruning golden",
                                  "Daemon security admission golden", "Daemon body admission golden"])
def test_coverage_guard_rejects_a_removed_check(monkeypatch, name):
    changed = copy.deepcopy(workflow())
    steps = changed["jobs"]["parity-checks"]["steps"]
    steps[:] = [s for s in steps if s.get("name") != name]
    monkeypatch.setattr(__import__(__name__, fromlist=["workflow"]), "workflow", lambda: changed)
    with pytest.raises(AssertionError):
        test_original_checks_remain_gated_on_the_expected_shards()


def test_coverage_guard_rejects_an_ungated_w1c_step(monkeypatch):
    changed = copy.deepcopy(workflow())
    step = next(s for s in changed["jobs"]["parity-checks"]["steps"]
                if s.get("name") == "CLI W1-C golden harness")
    del step["if"]
    monkeypatch.setattr(__import__(__name__, fromlist=["workflow"]), "workflow", lambda: changed)
    with pytest.raises(AssertionError):
        test_original_checks_remain_gated_on_the_expected_shards()


@pytest.mark.parametrize("condition", [None, "matrix.suite == 'eval'", "matrix.suite == 'cli'"])
def test_principal_store_requires_the_postgres_shard(monkeypatch, condition):
    changed = copy.deepcopy(workflow())
    step = next(s for s in changed["jobs"]["parity-checks"]["steps"]
                if s.get("name") == "Principal store golden harness")
    step["if"] = condition
    monkeypatch.setattr(__import__(__name__, fromlist=["workflow"]), "workflow", lambda: changed)
    with pytest.raises(AssertionError):
        test_original_checks_remain_gated_on_the_expected_shards()


@pytest.mark.parametrize("mode", ["golden"])
@pytest.mark.parametrize("row", ["store", "read"])
def test_graph_coverage_rejects_each_removed_invocation(mode, row):
    jobs = copy.deepcopy(workflow()["jobs"])
    step = next(s for s in jobs["parity-checks"]["steps"]
                if s.get("name") == "Graph store golden harness")
    prefix = f"python rust/daemon/harness/graph_store.py {mode} "
    lines = step["run"].splitlines()
    removed = [line for line in lines if line.strip().startswith(prefix)
               and ("--row read" in line) == (row == "read")]
    assert len(removed) == 1
    step["run"] = "\n".join(line for line in lines if line not in removed)
    with pytest.raises(AssertionError):
        check_executable_coverage(jobs)


@pytest.mark.parametrize("selector", ["--row store --row read", "--row=read"])
def test_graph_coverage_rejects_store_commands_selecting_read(selector):
    jobs = copy.deepcopy(workflow()["jobs"])
    step = next(s for s in jobs["parity-checks"]["steps"]
                if s.get("name") == "Graph store golden harness")
    step["run"] = "\n".join(line + " " + selector if
                            line.strip().startswith("python rust/daemon/harness/graph_store.py ")
                            and "--row read" not in line else line
                            for line in step["run"].splitlines())
    with pytest.raises(AssertionError):
        check_executable_coverage(jobs)


def test_graph_postgres_initialization_pins_linux_locale():
    step = next(s for s in workflow()["jobs"]["parity-checks"]["steps"]
                if s.get("name") == "Prepare disposable PostgreSQL for CLI lease row")
    assert step["env"]["LANG"] == "${{ runner.os == 'Linux' && 'en_US.UTF-8' || '' }}"
    assert step["env"]["LC_ALL"] == step["env"]["LANG"]
    graph = next(s for s in workflow()["jobs"]["parity-checks"]["steps"]
                 if s.get("name") == "Graph store golden harness")
    assert graph["env"]["PL_GRAPH_REQUIRE_RECORDED_LOCALE"] == "${{ runner.os == 'Linux' && '1' || '0' }}"


@pytest.mark.parametrize("features", ["mutants", "principal-harness", ""])
def test_daemon_artifact_retains_both_harness_features(monkeypatch, features):
    changed = copy.deepcopy(workflow())
    step = next(s for s in changed["jobs"]["candidate-harness"]["steps"]
                if s.get("name") == "Build embedding candidate")
    invocation = commands(step["run"])[0]
    original = invocation[invocation.index("--features") + 1]
    step["run"] = step["run"].replace(original, features)
    monkeypatch.setattr(__import__(__name__, fromlist=["workflow"]), "workflow", lambda: changed)
    with pytest.raises(AssertionError):
        test_original_checks_remain_gated_on_the_expected_shards()


@pytest.mark.parametrize("name, old, new", [
    ("Config knob golden", "--junitxml", "--durations=10 --junitxml"),
    ("CLI differential harness", "--row episode", "--row episode --row audit"),
])
def test_coverage_contract_allows_additions(monkeypatch, name, old, new):
    changed = copy.deepcopy(workflow())
    step = next(s for s in changed["jobs"]["parity-checks"]["steps"]
                if s.get("name") == name)
    step["run"] = step["run"].replace(old, new)
    monkeypatch.setattr(__import__(__name__, fromlist=["workflow"]), "workflow", lambda: changed)
    test_original_checks_remain_gated_on_the_expected_shards()


@pytest.mark.parametrize("name, old, new", [
    ("Compare sent YAML startup with PyYAML", "rust/daemon/harness/test_sent_yaml.py", ""),
    ("Compare sent YAML startup with PyYAML", "rust/daemon/harness/test_sent_yaml_mutants.py", ""),
    ("Check generated daemon schema", "--check", ""),
    ("Daemon security admission golden", "security-terminal-byte", ""),
    ("Daemon security admission golden", "run.py golden", "run.py live"),
    ("Daemon security admission golden", "rust/daemon/harness/test_security_cases.py", ""),
    ("Daemon body admission golden", "body-text-window", ""),
    ("Daemon body admission golden", "run.py golden", "run.py mutants"),
    ("Daemon static HTTP golden", "static-root-link", ""),
    ("Daemon static HTTP golden", "run.py golden", "run.py live"),
    ("CLI lease golden harness", "--golden", ""),
    ("CLI lease operator golden harness", "--golden", ""),
    ("CLI lease operator golden harness", "rust/cli_harness/test_lease_operator.py", ""),
    ("Check generated daemon schema", "python rust/daemon/harness/gen_schema_sql.py", "# python rust/daemon/harness/gen_schema_sql.py"),
    ("Daemon resident startup parity", "--no-build", ""),
    ("Daemon resident startup parity", "--rust-test-bin $candidate", ""),
    ("Daemon resident startup parity", "--no-build", "--no-build --record-goldens"),
    ("Daemon schema startup parity", "--out", "--record-goldens --out"),
    ("Daemon schema startup parity", "python rust/daemon/harness/schema_ci.py", "# python rust/daemon/harness/schema_ci.py"),
    ("CLI differential harness", "--row hook", ""),
    ("CLI differential harness", "rust/cli_harness/test_backup.py", ""),
    ("CLI updater transaction harness part 1", "rust/cli_harness/test_update_transactions.py", ""),
    ("CLI updater transaction harness part 1", "rust/cli_harness/test_update_transactions.py",
     "rust/cli_harness/test_update_transactions.py rust/cli_harness/test_update_transactions_part2.py"),
    ("CLI updater transaction harness part 2", "rust/cli_harness/test_update_transactions_part2.py", ""),
    ("CLI updater transaction harness part 2", "rust/cli_harness/test_update_transactions_part2.py",
     "rust/cli_harness/test_update_transactions_part2.py rust/cli_harness/test_update_transactions.py"),
    ("CLI updater transaction harness part 2", "$env:PSEUDOLIFE_RUST_BINARY = $candidate",
     "$env:PSEUDOLIFE_RUST_BINARY = 'debug-only'"),
    ("CLI updater transaction harness part 2", "rust/target/release", "rust/target/debug"),
    ("CLI differential harness", "rust/cli_harness/test_update_wrappers_native.py", ""),
    ("CLI differential harness", "--row update", ""),
    ("CLI differential harness", "$env:PSEUDOLIFE_RUST_BINARY = $candidate", "$env:PSEUDOLIFE_RUST_BINARY = 'debug-only'"),
    ("CLI differential harness", "$env:PSEUDOLIFE_BACKUP_NATIVE_REQUIRED = '1'", "$env:PSEUDOLIFE_BACKUP_NATIVE_REQUIRED = '0'"),
    ("Graph store golden harness", "python rust/daemon/harness/graph_store.py golden", "# python rust/daemon/harness/graph_store.py golden"),
    ("Graph store golden harness", "graph_store.py golden --row read", "graph_store.py live --row read"),
    ("CLI differential harness", "--golden", ""),
    ("Clippy", "--all-targets", ""),
    ("Check write-path harness targets", "harness,mutants", "mutants"),
    ("Check write-path harness targets", "--all-targets", ""),
    ("Nextest without default features", "--no-default-features", ""),
    ("Nextest without default features", "--no-default-features", "--no-default-features --features codex-delivery"),
    ("Nextest without default features", "-p pseudolife-stdio", "-p pseudolife-daemon"),
    ("Nextest without default features", "-p pseudolife-stdio", "--workspace"),
    ("Check all targets without default features", "-p pseudolife-stdio", "-p pseudolife-daemon"),
    ("Nextest without default features", "--test 'board_*'", ""),
    ("Nextest without default features", "--test 'board_*' ", ""),
    ("Nextest without default features", "--test board_without_delivery ", ""),
    ("Nextest without default features", "--test board_without_delivery ", "--test board_channel_contract "),
    ("Nextest without default features", "--lib ", ""),
    ("Nextest without default features", "--no-tests fail", ""),
    ("Nextest without default features", "--no-tests fail", "--no-tests warn"),
    ("Nextest without default features", "test(/^board::/) | ", ""),
    ("Nextest without default features", "binary(/^board_/)", "binary(=board_without_delivery)"),
    ("Nextest without default features", "-j 4", "-j 4 -F codex-delivery"),
    ("Nextest without default features", "-j 4", "-j 4 --partition count:1/2"),
    ("Daemon security admission golden", "$env:PL_SECURITY_RELEASE_REQUIRED = '1'", ""),
    ("Daemon security admission golden", "$env:PL_SECURITY_RELEASE_MUTANTS_BIN = $mutants", ""),
    ("Daemon security admission golden", "$env:PL_SECURITY_DEFAULT_BIN = $candidate", ""),
    ("Nextest", "cargo nextest run", "cargo --version #"),
    ("Nextest", "--profile ci", ""),
    ("Nextest without default features", "--profile ci", ""),
    ("Principal store golden harness", "principals.py golden", "principals.py oracle"),
    ("Principal store golden harness", "principals.py golden", "principals.py live"),
    ("Principal store golden harness", "rust/target/release", "rust/target/debug"),
    ("Offline embedding golden and mutant row", "--fixture", ""),
    ("Offline embedding golden and mutant row", "--golden", "--record"),
    ("Offline embedding golden and mutant row", "rust/daemon/harness/test_embedding.py", ""),
    ("Config knob golden", "rust/daemon/harness/test_config_knobs_golden.py", ""),
    ("CLI W1-C golden harness", "$rows = @(${{ matrix.w1c_rows }})", "$rows = @('move')"),
    ("CLI W1-C golden harness", "python rust/cli_harness @golden",
     "# python rust/cli_harness @golden"),
    ("CLI W1-C golden harness", "@golden --golden", "@golden"),
    ("CLI W1-C golden harness", "$golden = $rows |", "$golden = @('move') |"),
    ("Daemon background pruning golden", "rust/daemon/harness/test_background_harness.py", ""),
    ("Daemon background pruning golden", "sweep-pruning", "session-restart"),
    ("Daemon background pruning golden", "run.py golden", "run.py golden --record"),
])
def test_coverage_contract_rejects_reduced_commands(monkeypatch, name, old, new):
    changed = copy.deepcopy(workflow())
    job = next((half for half, checks in RUST_CHECKS.items() if name in checks), "parity-checks")
    step = next(s for s in changed["jobs"][job]["steps"] if s.get("name") == name)
    assert old in step["run"]
    step["run"] = step["run"].replace(old, new)
    monkeypatch.setattr(__import__(__name__, fromlist=["workflow"]), "workflow", lambda: changed)
    with pytest.raises(AssertionError):
        test_original_checks_remain_gated_on_the_expected_shards()


def updater_contract():
    test_original_checks_remain_gated_on_the_expected_shards()


@pytest.mark.parametrize("name", UPDATER_PARTS)
@pytest.mark.parametrize("mutation", ["other-job", "not-on-linux", "not-self-hosted", "also-in-the-windows-shard",
                                      "skipped-after-a-failure", "runs-after-failed-setup", "setup-id-moved",
                                      "before-shard-steps", "after-junit-upload"])
def test_each_updater_part_runs_once_per_system_and_after_its_shards_steps(monkeypatch, name, mutation):
    own, shard, _ = UPDATER_PARTS[name]
    changed = copy.deepcopy(workflow())
    steps = changed["jobs"]["parity-checks"]["steps"]
    index = next(i for i, s in enumerate(steps) if s.get("name") == name)
    replaced = {
        "other-job": (f"'{own}'", "'updater-2'" if own == "updater-1" else "'updater-1'"),
        "not-on-linux": ("runner.os == 'Linux' || ", ""),
        "not-self-hosted": (" || runner.environment == 'self-hosted'", ""),
        "also-in-the-windows-shard": (" && (runner.os == 'Linux' || runner.environment == 'self-hosted')", ""),
        "skipped-after-a-failure": ("!cancelled() && ", ""),
        "runs-after-failed-setup": (" && steps.shard_setup.outcome == 'success'", ""),
    }
    if mutation in replaced:
        old, new = replaced[mutation]
        assert old in steps[index]["if"]
        steps[index]["if"] = steps[index]["if"].replace(old, new)
        # The jobs a wrong condition reaches are worked out, not only compared
        # with the expected text.
        if mutation not in ("skipped-after-a-failure",):
            with pytest.raises(AssertionError):
                check_updater_parts(changed["jobs"])
    elif mutation == "setup-id-moved":
        setup = next(s for s in steps if s.get("id") == "shard_setup")
        del setup["id"]
        next(s for s in steps if s.get("name") == "Prepare disposable PostgreSQL for CLI lease row")["id"] = "shard_setup"
    else:
        step = steps.pop(index)
        first = "Compare sent YAML startup with PyYAML" if shard == "cli" else "Dream cursor golden harness"
        anchor = first if mutation == "before-shard-steps" else "Retain parity pytest reports"
        at = next(i for i, s in enumerate(steps) if s.get("name") == anchor)
        steps.insert(at if mutation == "before-shard-steps" else at + 1, step)
    monkeypatch.setattr(__import__(__name__, fromlist=["workflow"]), "workflow", lambda: changed)
    with pytest.raises(AssertionError):
        updater_contract()


@pytest.mark.parametrize("mutation", ["linux-job", "windows-job-left-out", "no-suite", "second-command"])
def test_the_updater_parts_notice_a_changed_matrix(mutation):
    jobs = copy.deepcopy(workflow()["jobs"])
    matrix, steps = jobs["parity-checks"]["strategy"]["matrix"], jobs["parity-checks"]["steps"]
    check_updater_parts(jobs)
    if mutation == "linux-job":
        matrix["exclude"].remove({"os": "ubuntu-latest", "suite": "updater-1"})
    elif mutation == "windows-job-left-out":
        matrix["exclude"].append({"os": "windows-latest", "suite": "updater-2"})
    elif mutation == "no-suite":
        matrix["suite"].remove("updater-1")
    else:
        step = next(s for s in steps if s.get("name") == "CLI differential harness")
        step["run"] = step["run"].replace("test_backup.py", "test_backup.py rust/cli_harness/test_update_transactions.py", 1)
    with pytest.raises(AssertionError):
        check_updater_parts(jobs)


def test_dream_reuses_candidate_and_checks_cancel_control():
    jobs = workflow()["jobs"]
    step = next(s for s in jobs["parity-checks"]["steps"]
                if s.get("name") == "Dream cursor golden harness")
    invocations = commands(step["run"])
    require_command(invocations, ("python", "rust/daemon/harness/dream_cursors.py", "golden"),
                    ("--ci-fixture", "--rust-bin"))
    # Its eight controls compared each mutant with the Python oracle live,
    # and left with the Python freeze (14 November 2026).
    assert not [words for words in invocations
                if words[:2] == ["python", "rust/daemon/harness/dream_cursors.py"] and words[2] != "golden"]
    require_command(invocations, ("python", "-m", "pytest"),
                    ("rust/daemon/harness/test_dream_cursors.py",
                     "rust/daemon/harness/test_dream_cursor_cancel.py"), PYTEST_FILTERS)
    assert not any(words[0] == "cargo" for words in invocations)
    assert "rust/target/release" in step["run"]
    assert "dream-cancel-drop-task" in step["run"]
    assert "$cancelExit -ne 1" in step["run"]
    # The control's expected AssertionError is tailed into a passing step's
    # log; label it, or it reads as a failure (runs 39033993990, 39088038765).
    label = step["run"].index("the test below MUST fail (expected)")
    assert label < step["run"].index("Get-Content -Tail 20 $cancelLog")
    build = next(s for s in jobs["candidate-harness"]["steps"] if s.get("name") == "Build embedding candidate")
    words = commands(build["run"])[0]
    assert "contract-harness" in words[words.index("--features") + 1].split(",")
    upload = next(s for s in jobs["candidate-harness"]["steps"] if uses_action(s, "actions/upload-artifact"))
    assert {"rust/target/release/dream-contract", "rust/target/release/dream-contract.exe"} <= set(upload["with"]["path"].splitlines())


@pytest.mark.parametrize("control_exit, message, accepted", [
    (1, "AssertionError: cancelled waiter outcome differs", True),
    (0, "", False),
    (2, "AssertionError: unrelated native error", False),
    (1, "fixture setup failed", False),
])
def test_dream_control_survives_runner_exit_wrapper(tmp_path, control_exit, message, accepted):
    import os
    step = next(s for s in workflow()["jobs"]["parity-checks"]["steps"]
                if s.get("name") == "Dream cursor golden harness")
    # Match the hosted pwsh wrapper, including its final native exit status.
    bootstrap = r'''$ErrorActionPreference = 'stop'
function Resolve-Path { [pscustomobject]@{Path='fixture-candidate'} }
function chmod {}
function python {
    if ($args -contains 'admitted_commit_survives_cancel_and_next_pull') {
        Write-Output $env:PL_CONTROL_MESSAGE
        $global:LASTEXITCODE = [int]$env:PL_CONTROL_EXIT
    } else { $global:LASTEXITCODE = 0 }
}
'''
    wrapper = "\nif ((Test-Path -LiteralPath variable:LASTEXITCODE)) { exit $LASTEXITCODE }\n"
    env = dict(os.environ, RUNNER_TEMP=str(tmp_path), PL_CONTROL_EXIT=str(control_exit),
               PL_CONTROL_MESSAGE=message)
    result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-Command",
                             bootstrap + step["run"] + wrapper], env=env,
                            capture_output=True, text=True)
    assert (result.returncode == 0) == accepted, result.stdout + result.stderr


@pytest.mark.parametrize("old, new", [
    ("--rust-bin $candidate", "--rust-bin stale-candidate"),
    ("principals.py golden --rust-bin $candidate", "principals.py golden --rust-bin stale-candidate"),
    ("$candidate = (Resolve-Path", "$unused = (Resolve-Path"),
    ("'pseudolife-daemon.exe'", "'stale-daemon.exe'"),
    ("'pseudolife-daemon'", "'stale-daemon'"),
])
def test_principal_commands_use_the_downloaded_candidate(monkeypatch, old, new):
    changed = copy.deepcopy(workflow())
    step = next(s for s in changed["jobs"]["parity-checks"]["steps"]
                if s.get("name") == "Principal store golden harness")
    assert old in step["run"]
    step["run"] = step["run"].replace(old, new)
    monkeypatch.setattr(__import__(__name__, fromlist=["workflow"]), "workflow", lambda: changed)
    with pytest.raises(AssertionError):
        test_original_checks_remain_gated_on_the_expected_shards()


@pytest.mark.parametrize("script", [
    "cargo build --release --bin pseudolife-daemon",
    "cargo +1.94.0 build --locked --release --bin pseudolife-daemon",
    "cargo --color never build --release --bin pseudolife-daemon",
    "& cargo build --release --bin pseudolife-daemon",
    "& 'cargo' build --manifest-path rust/Cargo.toml --release --bin pseudolife-daemon",
    "cargo.exe build --manifest-path rust/Cargo.toml --release --bin pseudolife-daemon",
])
def test_parity_rejects_a_rebuild_in_a_separate_step(monkeypatch, script):
    changed = copy.deepcopy(workflow())
    changed["jobs"]["parity-checks"]["steps"].append({
        "name": "Rebuild stale candidate", "run": script, "if": "matrix.suite == 'cli'"})
    monkeypatch.setattr(__import__(__name__, fromlist=["workflow"]), "workflow", lambda: changed)
    with pytest.raises(AssertionError):
        test_original_checks_remain_gated_on_the_expected_shards()


def test_w1c_rows_run_once_on_parallel_suites():
    jobs = workflow()["jobs"]
    matrix = jobs["parity-checks"]["strategy"]["matrix"]
    assert matrix["suite"] == PARITY_SUITES
    assert matrix["os"] == SYSTEMS
    step = next(s for s in jobs["parity-checks"]["steps"]
                if s.get("name") == "CLI W1-C golden harness")
    assert step["if"] == "startsWith(matrix.suite, 'w1c-')"
    assert jobs["parity"]["needs"] == GATE_NEEDS
    check_executable_coverage(jobs)


@pytest.mark.parametrize("row", W1C_ROWS)
@pytest.mark.parametrize("mutation", ["drop", "duplicate"])
def test_w1c_coverage_rejects_each_missing_or_duplicate_row(row, mutation):
    jobs = copy.deepcopy(workflow()["jobs"])
    shards = jobs["parity-checks"]["strategy"]["matrix"]["include"]
    shard = next(s for s in shards if f"'{row}'" in s.get("w1c_rows", ""))
    rows = re.findall(r"'([a-z_]+)'", shard["w1c_rows"])
    if mutation == "drop":
        rows.remove(row)
    else:
        rows.append(row)
    shard["w1c_rows"] = ", ".join(f"'{name}'" for name in rows)
    with pytest.raises(AssertionError):
        check_executable_coverage(jobs)


@pytest.mark.parametrize("suite", W1C_SUITES)
def test_w1c_coverage_rejects_a_missing_suite(suite):
    jobs = copy.deepcopy(workflow()["jobs"])
    jobs["parity-checks"]["strategy"]["matrix"]["suite"].remove(suite)
    with pytest.raises(AssertionError):
        check_executable_coverage(jobs)


@pytest.mark.parametrize("name, condition", [
    ("CLI W1-C golden harness", "matrix.suite == 'cli'"),
    ("Prepare disposable PostgreSQL for W1-C rows", "matrix.suite == 'cli'"),
    ("Build the test_login container image", "runner.os == 'Linux'"),
    ("Retain CLI harness summaries", "always() && matrix.suite == 'cli'"),
])
def test_w1c_coverage_rejects_changed_routing(name, condition):
    jobs = copy.deepcopy(workflow()["jobs"])
    step = next(s for s in jobs["parity-checks"]["steps"] if s.get("name") == name)
    step["if"] = condition
    with pytest.raises(AssertionError):
        check_executable_coverage(jobs)


@pytest.mark.parametrize("suite", W1C_SUITES)
@pytest.mark.parametrize("windows", [False, True])
def test_w1c_powershell_replays_every_row_of_its_shard(tmp_path, suite, windows):
    import os
    job = workflow()["jobs"]["parity-checks"]
    shard = next(s for s in job["strategy"]["matrix"]["include"] if s["suite"] == suite)
    step = next(s for s in job["steps"] if s.get("name") == "CLI W1-C golden harness")
    script = step["run"].replace("${{ matrix.w1c_rows }}", shard["w1c_rows"])
    script = script.replace("$IsWindows", "$fixtureWindows")
    script = script.replace("$IsLinux", "(-not $fixtureWindows)")
    bootstrap = r'''
$fixtureWindows = $env:PL_FIXTURE_WINDOWS -eq '1'
$global:calls = @()
function Resolve-Path { [pscustomobject]@{Path='fixture-candidate'} }
function python {
    $global:calls += ,@($args)
    $global:LASTEXITCODE = 0
}
'''
    # Replace the step's final exit only to observe the standalone calls.
    script = script.removesuffix("exit $LASTEXITCODE\n")
    script += "ConvertTo-Json -InputObject $global:calls -Compress -Depth 5\n"
    env = dict(os.environ, RUNNER_TEMP=str(tmp_path), PL_FIXTURE_WINDOWS=str(int(windows)))
    result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-Command", bootstrap + script],
                            env=env, capture_output=True, text=True)
    assert result.returncode == 0, result.stdout + result.stderr
    calls = json.loads(result.stdout)
    rows = re.findall(r"'([a-z_]+)'", shard["w1c_rows"])
    terminals = [call for call in calls if call[:2] == ["-m", "pytest"]]
    expected_terminals = []
    if "pair" in rows:
        expected_terminals.append("rust/cli_harness/test_pair_terminal.py")
    if "maintainer_setup" in rows:
        expected_terminals.append("rust/cli_harness/test_maintainer_setup_terminal.py")
    # The kept audit and backup cases run after them, in their own process.
    kept = "rust/cli_harness/test_kept_cases.py"
    run_kept = [call for call in terminals if kept in call]
    assert len(run_kept) == int("maintainer_setup" in rows and not windows)
    assert not run_kept or terminals[-1] is run_kept[0]
    terminals = [call for call in terminals if kept not in call]
    assert [call[3] for call in terminals] == expected_terminals
    if "maintainer_setup" in rows:
        for required in ("test_operator_transport.py", "test_audit_stats.py",
                         "test_maintainer_setup_native.py", "test_audit_native.py"):
            assert f"rust/cli_harness/{required}" in terminals[-1]
    calls = [call for call in calls if call not in terminals + run_kept]
    # One golden pass over every row of the shard; no live pass since the
    # Python freeze (14 November 2026).
    assert len(calls) == 1
    call = calls[0]
    assert [call[i + 1] for i, word in enumerate(call[:-1]) if word == "--row"] == rows
    assert "--golden" in call
    assert call[call.index("--candidate") + 1] == "fixture-candidate"


def test_the_clean_exit_step_runs_in_the_linux_cli_store_shard():
    steps = workflow()["jobs"]["parity-checks"]["steps"]
    index = {step.get("id") or step.get("name"): number for number, step in enumerate(steps)}
    step = steps[index["Daemon clean-exit checks"]]
    for part in ("matrix.suite == 'cli-store'", "runner.os == 'Linux'", "steps.shard_setup.outcome == 'success'",
                 "steps.cli_postgres.outcome == 'success'"):
        assert part in step["if"]
    assert index["shard_setup"] < index["cli_postgres"] < index["Daemon clean-exit checks"]
    source = (ROOT / "rust/daemon/harness/test_clean_exit_ci.py").read_text(encoding="utf-8")
    assert [name for name in step["env"]] == ["PL_CLEAN_EXIT_DAEMON"] and 'DAEMON_ENV = "PL_CLEAN_EXIT_DAEMON"' in source
    # Its PostgreSQL also serves the harness's own database checks, which may not skip here.
    assert ("python -m pytest -q -p no:cacheprovider --require-databases rust/daemon/harness/test_clean_exit_ci.py "
            "rust/daemon/harness/test_scenario_fixtures.py ") in step["run"]
    # The step's daemon is the one with the deliberate breaks compiled in.
    build = next(s for s in workflow()["jobs"]["candidate-harness"]["steps"]
                 if "-p pseudolife-daemon --bins --features mutants" in s.get("run", ""))
    assert build


@pytest.mark.parametrize("name, variable, path", [
    ("Recorded daemon scenarios", "PL_RECORDED_SCENARIOS_DAEMON", "rust/daemon/harness/test_recorded_scenarios_ci.py"),
    ("Queue judge scenarios", "PL_QUEUE_JUDGES_DAEMON", "rust/daemon/harness/test_queue_judges_ci.py"),
])
def test_the_scenario_steps_run_in_the_linux_cli_store_shard(name, variable, path):
    steps = workflow()["jobs"]["parity-checks"]["steps"]
    index = {step.get("id") or step.get("name"): number for number, step in enumerate(steps)}
    step = steps[index[name]]
    # The same shard, daemon and PostgreSQL as the clean-exit step, and a
    # failure there does not skip it.
    clean_exit = steps[index["Daemon clean-exit checks"]]
    assert step["if"] == clean_exit["if"] and index["cli_postgres"] < index[name]
    assert step["env"] == {variable: clean_exit["env"]["PL_CLEAN_EXIT_DAEMON"]}
    assert f'DAEMON_ENV = "{variable}"' in (ROOT / path).read_text(encoding="utf-8")
    assert f"python -m pytest -q -p no:cacheprovider {path} " in step["run"]
    assert step["run"].rstrip().endswith("exit $LASTEXITCODE")


def test_the_unattended_update_cases_run_in_the_linux_cli_shard():
    steps = workflow()["jobs"]["parity-checks"]["steps"]
    step = next(s for s in steps if s.get("name") == "Unattended update harness")
    telemetry = next(s for s in steps if s.get("name") == "Telemetry report harness")
    assert step["if"] == telemetry["if"] == "matrix.suite == 'cli' && runner.os == 'Linux'"
    assert "$env:PSEUDOLIFE_RUST_BINARY = (Resolve-Path 'rust/target/release/pseudolife-stdio').Path" in step["run"]
    assert "python -m pytest -q -p no:cacheprovider rust/cli_harness/test_native_unattended.py " in step["run"]
    assert step["run"].rstrip().endswith("exit $LASTEXITCODE")


@pytest.mark.parametrize("path", ["rust/cli_harness/test_audit_native.py", "rust/cli_harness/test_kept_cases.py"])
def test_w1c_guard_rejects_dropping_native_audit_tests(tmp_path, monkeypatch, path):
    changed = copy.deepcopy(workflow())
    job = changed["jobs"]["parity-checks"]
    step = next(s for s in job["steps"] if s.get("name") == "CLI W1-C golden harness")
    assert path in step["run"]
    step["run"] = step["run"].replace(path, "")
    suite = next(s["suite"] for s in job["strategy"]["matrix"]["include"]
                 if "'maintainer_setup'" in s.get("w1c_rows", ""))
    monkeypatch.setattr(__import__(__name__, fromlist=["workflow"]), "workflow", lambda: changed)
    with pytest.raises(AssertionError):
        test_w1c_powershell_replays_every_row_of_its_shard(tmp_path, suite, False)


def test_timeout_reduction_is_limited_to_cli_and_new_w1c_suites():
    job = workflow()["jobs"]["parity-checks"]
    assert job["timeout-minutes"] == "${{ matrix.job_timeout || 210 }}"
    budgets = {shard["suite"]: shard.get("job_timeout")
               for shard in job["strategy"]["matrix"]["include"]}
    # Only eval keeps the old 210-minute fallback.
    assert set(PARITY_SUITES) - set(budgets) == {"eval"}


def test_cli_budgets_preserve_separate_startup_part_limits():
    # Hosted Windows ran cli as one 61-70 minute job (master runs
    # 39205533092, 39236836263, 2026-10-19). Each shard now measures about
    # 26 minutes there, and its budget stays about twice that.
    job = workflow()["jobs"]["parity-checks"]
    budgets = {shard["suite"]: shard.get("job_timeout")
               for shard in job["strategy"]["matrix"]["include"]}
    for suite in CLI_SUITES:
        assert 0 < budgets[suite] <= (75 if suite == "cli-startup" else 60), suite
    steps = job["steps"]
    by_suite = {}
    for step in steps:
        for suite in CLI_SUITES:
            if step.get("if") == f"matrix.suite == '{suite}'" and step.get("run"):
                by_suite.setdefault(suite, []).append(step["name"])
    # Both logical parts keep their selectors and budgets in one physical job.
    assert by_suite["cli-startup"] == ["Install the startup model fixture dependencies", "Daemon schema startup parity"]
    parts = {shard["suite"]: shard.get("startup_part") for shard in job["strategy"]["matrix"]["include"]}
    assert parts["cli-startup"] == 1
    assert "--part ${{ matrix.startup_part }}" in next(
        s for s in steps if s.get("name") == "Daemon resident startup parity")["run"]
    second = next(s for s in steps if s.get("name") == "Daemon resident startup parity part 2")
    assert "--part 2 " in second["run"]
    first = next(s for s in steps if s.get("name") == "Daemon resident startup parity")
    assert first["timeout-minutes"] == second["timeout-minutes"] == 26
    assert first["if"] == second["if"] == "${{ !cancelled() && matrix.suite == 'cli-startup' && steps.startup_setup.outcome == 'success' }}"
    setup = next(s for s in steps if s.get("id") == "startup_setup")
    assert setup["run"] == ("python -m pip install --require-hashes --only-binary=:all: "
                            "-r rust/ci/requirements-onnx-fixture.txt")
    assert {"onnx": "1.22.0", "onnxruntime": "1.27.0"}.items() <= requirement_pins("onnx-fixture").items()
    assert all("pip install" not in step["run"] for step in (first, second))
    names = [step.get("name") for step in steps]
    assert names.index("Daemon schema startup parity") < names.index("Daemon resident startup parity")
    assert names.index("Daemon resident startup parity") < names.index(second["name"])
    for upload, condition in (("Retain daemon schema parity", "matrix.suite == 'cli-startup'"),
                              ("Retain daemon resident startup parity",
                               "matrix.suite == 'cli-startup'")):
        step = next(s for s in steps if s.get("name") == upload)
        assert step["if"] == "always() && " + condition
    startup_upload = next(s for s in steps if s.get("name") == "Retain daemon resident startup parity")
    assert startup_upload["with"]["name"].endswith("-${{ matrix.suite }}")
    assert "daemon-startup-parity*.json" in startup_upload["with"]["path"]


@pytest.mark.parametrize("name", [
    "Prepare disposable PostgreSQL for W1-C rows",
    "Build the test_login container image",
])
def test_w1c_network_setup_has_a_five_minute_floor(name):
    job = workflow()["jobs"]["parity-checks"]
    step = next(s for s in job["steps"] if s.get("name") == name)
    assert step["timeout-minutes"] == 5


def test_board_runner_checks_execute_on_both_platforms():
    job = workflow()["jobs"]["rust-lint"]
    assert set(job["strategy"]["matrix"]["os"]) == {"ubuntu-latest", "windows-latest"}
    step = next(step for step in job["steps"] if step.get("name") == "Board harness lifecycle and normalization")
    assert "if" not in step
    assert step["working-directory"] == "."
    require_command(commands(step["run"]), ("python", "-m", "pytest"),
                    ("rust/daemon/harness/board/test_boundary.py",
                     "rust/daemon/harness/test_pgdisposable_slices.py"), PYTEST_FILTERS)


def test_binaryless_harness_units_run_on_both_platforms():
    # The Python half of the shared Codex consent cases (issue #1500: broken
    # on master with no lane running it). It needs no built binary, so it
    # runs where any pull request that touches the oracle reaches it.
    # The harness unit tests beside it need no binary or extra install either
    # and were run by no lane before (found in the same sweep).
    job = workflow()["jobs"]["rust-lint"]
    assert set(job["strategy"]["matrix"]["os"]) == {"ubuntu-latest", "windows-latest"}
    step = next(step for step in job["steps"] if step.get("name") == "Check port inventories and harness units")
    assert "if" not in step
    assert step["working-directory"] == "."
    require_command(commands(step["run"]), ("python", "-m", "pytest"),
                    ("rust/daemon/harness/test_json_fidelity.py",
                     "rust/daemon/harness/test_schema_clocks.py",
                     "rust/daemon/harness/test_schema_generation.py",
                     "rust/daemon/harness/test_schema_guards.py",
                     "rust/daemon/harness/test_startup_ci.py",
                     "rust/daemon/harness/test_startup_parts.py",
                     "rust/daemon/harness/test_w2d_rerank_check.py",
                     "rust/daemon/harness/test_mcp_search_explain.py",
                     "rust/cli_harness/test_update_row.py",
                     "rust/cli_harness/test_console_browser.py",
                     # The harness's offline self-test and recording checks
                     # included: on a pull request's own checks, not only in
                     # the batch's cli shard.
                     "rust/cli_harness/test_cli_harness.py",), PYTEST_FILTERS)
    # Nothing in this selection imports httpx (#2135), so the install stays
    # out and cannot creep back unnoticed.
    assert "httpx" not in step["run"]


@pytest.mark.parametrize("half", RUST_CHECKS)
def test_rust_job_fits_a_cold_cache(half):
    job = workflow()["jobs"][half]
    # Hosted windows 2026-10-13: a cold-cache run took 23.9 minutes; on
    # 2026-10-15 three cold runs were cancelled at 25. A cancelled run saves
    # no cache, so the next run on that image is cold too.
    from ci_budget import Evaluator, condition_text
    class TimeoutContext(Evaluator):
        def lookup(self, path):
            return full if path == ["needs", "scope", "outputs", "full"] else super().lookup(path)
    # The bound depends on the OS too since 2026-11-26 (Windows got more).
    for event, full in (("pull_request", "false"), ("pull_request", "true"),
                        ("pull_request", ""), ("push", "true"), ("schedule", "true")):
        for system in job["strategy"]["matrix"]["os"]:
            timeout = TimeoutContext(event, ["scope"], set(), {"os": system}).run(
                condition_text(str(job["timeout-minutes"])))
            assert timeout >= 45, (event, full, system)


# --- self-hosted comparison lane (docs/specs/2026-10-19-self-hosted-parity-lane.md) ---

SELF_HOSTED = "runner.environment == 'self-hosted'"
DISK_STEP = "Check the runner's free disk"
GATE_STEP = "Yield to this machine's full suite"
VENV_STEP = "Give the shard its own Python environment"


def test_no_job_carries_the_judges_process_test_margin():
    # The judges' pinned process tests and their self-hosted margin left CI
    # with the Python freeze (14 November 2026); the security golden replay
    # keeps the hosted ten minutes on every lane.
    jobs = workflow()["jobs"]
    security = next(step for step in jobs["parity-checks"]["steps"]
                    if step.get("name") == "Daemon security admission golden")
    assert security["timeout-minutes"] == 10
    assert "PARITY_PROCESS_TEST_TIMEOUT" not in WORKFLOW.read_text(encoding="utf-8")


def test_selfhosted_lane_runs_the_hosted_shards_unchanged():
    text = WORKFLOW.read_text(encoding="utf-8")
    # Anchors, not a copy: a step or shard added to the hosted matrix reaches
    # the self-hosted lane in the same edit.
    # parity-selfhosted reuses the hosted steps and takes the same
    # scope-chosen matrix (every suite on the nightly and manual CI, its only
    # events).
    assert text.count("steps: *parity_steps") == 1
    jobs = workflow()["jobs"]
    hosted, lane = jobs["parity-checks"], jobs["parity-selfhosted"]
    assert lane["steps"] == hosted["steps"]
    # The same suites less the hosted-only ones (the updater jobs), whose
    # tests this lane runs in cli and cli-store.
    from parity_scope import HOSTED_ONLY
    assert lane["strategy"]["matrix"]["suite"] == [
        suite for suite in hosted["strategy"]["matrix"]["suite"] if suite not in HOSTED_ONLY]
    assert lane["strategy"]["matrix"]["include"] == [
        entry for entry in hosted["strategy"]["matrix"]["include"] if entry["suite"] not in HOSTED_ONLY]
    # A dispatch may name the machines itself (a machine's trial before the
    # watcher lists it); the nightly has no inputs and reads the variable.
    assert lane["strategy"]["matrix"]["runner"] == (
        "${{ fromJSON(inputs.selfhosted_runners || vars.PARITY_SELFHOSTED_RUNNERS || '[\"off\"]') }}")
    assert lane["strategy"]["fail-fast"] is False
    assert lane["needs"] == ["scope", "candidate", "candidate-harness", "fixtures"]
    assert hosted["needs"] == [*lane["needs"], "parity-pool"]
    # Only the maintainer's registered runners: one label per machine.
    assert lane["runs-on"] == ["self-hosted", "pseudolife-parity-${{ matrix.runner }}"]
    assert lane["timeout-minutes"] >= 210 + int(lane["env"]["PARITY_YIELD_MINUTES"])
    assert lane["env"]["PARITY_MIN_FREE_GB"] == "8"


def test_selfhosted_lane_never_touches_a_required_check():
    jobs = workflow()["jobs"]
    lane = jobs["parity-selfhosted"]
    assert lane["continue-on-error"] is True
    for name, job in jobs.items():
        needs = job.get("needs", [])
        assert "parity-selfhosted" not in ([needs] if isinstance(needs, str) else needs), name
    assert "parity-selfhosted" not in gate_steps(jobs)[1]["run"]
    # Nightly and manual CI only: queued self-hosted jobs never hold a PR's
    # checks open.
    assert lane["if"] == (
        "${{ !cancelled() && (github.event_name == 'schedule' || "
        "(github.event_name == 'workflow_dispatch' && inputs.mode == 'ci')) "
        "&& (inputs.selfhosted_runners != '' || vars.PARITY_SELFHOSTED_RUNNERS != '') "
        "&& inputs.selfhosted_runners != '[]' "
        "&& needs.candidate.result == 'success' && needs.candidate-harness.result == 'success' "
        "&& needs.fixtures.result == 'success' }}")
    assert "pull_request" not in lane["if"] and "'push'" not in lane["if"]
    # The trial override is a dispatch input and read nowhere else.
    trial = workflow()[True]["workflow_dispatch"]["inputs"]["selfhosted_runners"]
    assert trial["type"] == "string" and trial["required"] is False
    text = WORKFLOW.read_text(encoding="utf-8")
    assert text.count("inputs.selfhosted_runners") == 3


def test_both_lanes_upload_under_distinct_names():
    jobs = workflow()["jobs"]
    assert jobs["parity-checks"]["env"]["PARITY_ARTIFACT_PREFIX"] == ""
    assert jobs["parity-selfhosted"]["env"]["PARITY_ARTIFACT_PREFIX"] == "self-hosted-"
    uploads = [step for step in jobs["parity-checks"]["steps"]
               if uses_action(step, "actions/upload-artifact")]
    assert uploads
    for step in uploads:
        assert step["with"]["name"].startswith(ARTIFACT_PREFIX), step.get("name")


def test_self_hosted_only_steps_leave_the_hosted_shard_unchanged():
    steps = workflow()["jobs"]["parity-checks"]["steps"]
    disk, gate = steps[0], steps[1]
    assert disk["name"] == DISK_STEP and disk["if"] == SELF_HOSTED
    assert gate["name"] == GATE_STEP and gate["if"] == SELF_HOSTED
    assert uses_action(steps[2], "actions/checkout")
    venv = next(step for step in steps if step.get("name") == VENV_STEP)
    assert venv["if"] == SELF_HOSTED
    setup = next(step for step in steps if uses_action(step, "actions/setup-python"))
    assert steps.index(setup) < steps.index(venv)
    install = next(step for step in steps if step.get("name") == "Install checkout and test dependencies")
    assert steps.index(venv) < steps.index(install)
    # Self-hosted runners save nothing to the repository cache, which the
    # hosted Rust caches need; hosted keeps both caches as before.
    assert setup["with"]["cache"] == "${{ runner.environment != 'self-hosted' && 'pip' || '' }}"
    cache = next(step for step in steps if uses_action(step, "Swatinem/rust-cache"))
    assert cache["with"]["save-if"] == "${{ runner.environment != 'self-hosted' }}"
    # The updater parts name the lane too: check_updater_parts holds theirs.
    added = [step for step in steps if SELF_HOSTED in step.get("if", "") and step.get("name") not in UPDATER_PARTS]
    assert [step["name"] for step in added] == [DISK_STEP, GATE_STEP, VENV_STEP]


GATE_STUBS = r'''$ErrorActionPreference = 'stop'
function Get-Command { if ($env:PL_NO_CLI -eq '1') { $null } else { $true } }
function Start-Sleep { Add-Content -LiteralPath $env:PL_LOG -Value 'sleep' }
function pseudolife-mcp {
    Add-Content -LiteralPath $env:PL_LOG -Value ("call " + ($args -join ' ') + " | $env:PSEUDOLIFE_SUITE_LEASE | $env:PSEUDOLIFE_SUITE_LOCK_DIR")
    $sequence = ConvertFrom-Json $env:PL_SEQUENCE -NoEnumerate
    $calls = @(Get-Content -LiteralPath $env:PL_LOG | Where-Object { $_ -like 'call *' }).Count
    $reply = $sequence[[math]::Min($calls, $sequence.Count) - 1]
    ConvertTo-Json -Compress @{ name = $args[-1]; held = ($reply[0] -eq 1); local = @{ state = $reply[1] } }
    $global:LASTEXITCODE = $reply[0]
}
'''


@pytest.mark.parametrize("case, sequence, overrides, accepted, calls, sleeps", [
    ("free", [[0, "free"]], {}, True, 1, 0),
    ("waits for the suite", [[1, "held"], [1, "held"], [0, "free"]], {}, True, 3, 2),
    ("yields", [[1, "held"]], {"PARITY_YIELD_MINUTES": "0"}, False, 1, 0),
    ("check failed", [[70, None]], {}, False, 1, 0),
    ("no lock file reads free", [[0, None]], {}, False, 1, 0),
    ("the host's lease", [[0, "free"]], {"PSEUDOLIFE_PARITY_LEASE": "full-suite"}, False, 0, 0),
    ("no lock directory", [[0, "free"]], {"PSEUDOLIFE_PARITY_LOCK_DIR": ""}, False, 0, 0),
    ("no cli", [[0, "free"]], {"PL_NO_CLI": "1"}, False, 0, 0),
])
def test_selfhosted_gate_runs_only_on_a_free_lease(tmp_path, case, sequence, overrides,
                                                   accepted, calls, sleeps):
    import os
    gate = next(step for step in workflow()["jobs"]["parity-checks"]["steps"] if step.get("name") == GATE_STEP)
    log, summary = tmp_path / "calls.log", tmp_path / "summary.md"
    log.write_text("", encoding="utf-8")
    env = dict(os.environ, PL_LOG=str(log), PL_SEQUENCE=json.dumps(sequence),
               GITHUB_WORKSPACE=str(tmp_path), GITHUB_STEP_SUMMARY=str(summary),
               PSEUDOLIFE_PARITY_LEASE="full-suite@fixture",
               PSEUDOLIFE_PARITY_LOCK_DIR=str(tmp_path / "locks"),
               **workflow()["jobs"]["parity-selfhosted"]["env"])
    env.pop("PSEUDOLIFE_SUITE_LEASE", None)
    env.pop("PSEUDOLIFE_SUITE_LOCK_DIR", None)
    env.update(overrides)
    result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-Command",
                             GATE_STUBS + gate["run"]], env=env, capture_output=True, text=True)
    assert (result.returncode == 0) == accepted, case + result.stdout + result.stderr
    lines = log.read_text(encoding="utf-8").splitlines()
    made = [line for line in lines if line.startswith("call ")]
    assert len(made) == calls, lines
    assert lines.count("sleep") == sleeps, lines
    for line in made:
        assert line == f"call lease check --json full-suite@fixture | full-suite@fixture | {tmp_path / 'locks'}"
    yielded = summary.exists() and "Yielded" in summary.read_text(encoding="utf-8")
    assert yielded == (case == "yields")


@pytest.mark.parametrize("floor, accepted", [("0", True), ("1000000", False)])
def test_selfhosted_disk_check_names_a_full_disk_before_the_lease(tmp_path, floor, accepted):
    import os
    disk = workflow()["jobs"]["parity-checks"]["steps"][0]
    assert disk["name"] == DISK_STEP
    summary = tmp_path / "summary.md"
    env = dict(os.environ, GITHUB_WORKSPACE=str(tmp_path), GITHUB_STEP_SUMMARY=str(summary),
               RUNNER_TEMP=str(tmp_path), GITHUB_ENV=str(tmp_path / "environment"),
               **workflow()["jobs"]["parity-selfhosted"]["env"])
    env["PARITY_MIN_FREE_GB"] = floor
    result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-Command",
                             "$ErrorActionPreference = 'stop'\n" + disk["run"]],
                            env=env, capture_output=True, text=True)
    assert (result.returncode == 0) == accepted, result.stdout + result.stderr
    # Every shard records its free disk, the comparison week's disk figure.
    assert f"GB free on the runner's work drive (floor {floor} GB)" in summary.read_text(encoding="utf-8")
    if not accepted:
        assert "so the shard did not run" in result.stderr + result.stdout
        assert '"Disk use"' in result.stderr + result.stdout


@pytest.mark.skipif(sys.platform != "linux", reason="Linux-only temporary-directory adapter")
@pytest.mark.parametrize("system", ["Linux", "Windows"])
def test_selfhosted_linux_temp_files_use_the_job_work_drive(tmp_path, system):
    import os

    disk = workflow()["jobs"]["parity-checks"]["steps"][0]
    original = tmp_path / "original temp"
    original.mkdir()
    job = tmp_path / "job temp"
    job.mkdir()
    environment = tmp_path / "environment"
    env = dict(os.environ, GITHUB_WORKSPACE=str(tmp_path),
               GITHUB_STEP_SUMMARY=str(tmp_path / "summary.md"), GITHUB_ENV=str(environment),
               RUNNER_OS=system, RUNNER_TEMP=str(job), TMPDIR=str(original),
               PARITY_MIN_FREE_GB="0")
    result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-Command",
                             "$ErrorActionPreference = 'stop'\n" + disk["run"]],
                            env=env, capture_output=True, text=True)
    assert result.returncode == 0, result.stdout + result.stderr
    exported = dict(line.split("=", 1) for line in environment.read_text(encoding="utf-8").splitlines()
                    if "=" in line) if environment.exists() else {}
    if system == "Linux":
        assert exported.get("TMPDIR") == str(job / "parity-tmp")
        assert (job / "parity-tmp").is_dir()
    else:
        assert "TMPDIR" not in exported
        assert not (job / "parity-tmp").exists()
    # Follow GITHUB_ENV into the next process, as the runner does: changing
    # only PowerShell's current environment would leave pytest on /tmp.
    child = subprocess.run([sys.executable, "-c", "import tempfile; print(tempfile.gettempdir())"],
                           env={**env, **exported}, capture_output=True, text=True, check=True)
    expected = job / "parity-tmp" if system == "Linux" else original
    assert Path(child.stdout.strip()).resolve() == expected.resolve()


# --- the required gate holds only deterministic Windows work ---

# --- Rust caches: one key per compiling suite, saved on failure, no image toolchain ---

TOOLCHAIN_STEP = "Keep only the pinned Rust toolchain"
# The parity suites that compile (sent-YAML mutants in cli, which_comparison
# in eval; the cli-daemon shards run the fixtures job's storage test binary);
# the rest restored a 71 MB registry they never read (master run
# 39236836263, 2026-10-19).
CACHED_SUITES = {"eval", "cli"}
CACHED_IF = "matrix.suite == 'eval' || matrix.suite == 'cli'"


def pinned_channel():
    text = (ROOT / "rust/rust-toolchain.toml").read_text(encoding="utf-8")
    return re.search(r'^channel = "([^"]+)"$', text, re.M).group(1)


def cached_jobs():
    jobs = workflow()["jobs"]
    return {name: job for name, job in jobs.items()
            if any(uses_action(step, "Swatinem/rust-cache") for step in job.get("steps", []))}


def test_every_rust_cache_is_saved_on_failure_and_keeps_the_lockfile_hash():
    jobs = cached_jobs()
    assert set(jobs) >= {"rust", "fixtures", "candidate", "candidate-harness", "parity-checks"}
    for name, job in jobs.items():
        cache = next(step for step in job["steps"] if uses_action(step, "Swatinem/rust-cache"))
        # The fixtures and frozen-probes jobs only read the Rust job's cache
        # and never save.
        if name in ("fixtures", "frozen-probes"):
            assert cache["with"]["save-if"] is False
            continue
        assert cache["with"]["cache-on-failure"] is True, name
        # Turning the environment hash off also drops the Cargo.lock hash:
        # the key would never change, and rust-cache skips the save on an
        # exact hit, so the cache would freeze at its first save.
        assert "add-rust-environment-hash-key" not in cache["with"], name


MASTER_SAVES = "${{ github.ref == 'refs/heads/master' }}"
MASTER_SAVED = {("rust.yml", "rust"), ("rust.yml", "rust-lint"), ("rust.yml", "candidate"),
                ("rust.yml", "candidate-harness"), ("ci.yml", "test-lite-macos")}
# The jobs that also save under a pull request's or a branch's own ref, and
# what they save there: about 75 MB per suite (the self-hosted twin shares the
# steps and never saves), and one stress loop's test binaries.
OWN_REF_SAVERS = {("rust.yml", "parity-checks"): "${{ runner.environment != 'self-hosted' }}",
                  ("rust.yml", "parity-selfhosted"): "${{ runner.environment != 'self-hosted' }}",
                  ("rust.yml", "stress-build"): None}


def rust_cache_savers():
    """Every rust-cache step that can save, in every workflow: its save-if, or
    None where the step has none (rust-cache then always saves)."""
    found = {}
    for path in sorted((ROOT / ".github/workflows").glob("*.y*ml")):
        for name, job in (yaml.safe_load(path.read_text(encoding="utf-8")).get("jobs") or {}).items():
            for step in job.get("steps") or []:
                if uses_action(step, "Swatinem/rust-cache") and step["with"].get("save-if") is not False:
                    found.setdefault((path.name, name), []).append(step["with"].get("save-if"))
    return found


def test_only_master_saves_the_rust_and_release_caches():
    # A copy saved under a pull request is read by nobody else, and the 10 GB
    # store drops what was read longest ago: on 2026-12-25 such copies pushed
    # out master's release caches and five batches compiled from nothing.
    expected = dict.fromkeys(MASTER_SAVED, [MASTER_SAVES]) | {job: [saves] for job, saves in OWN_REF_SAVERS.items()}
    found = rust_cache_savers()
    differ = sorted(job for job in found.keys() | expected.keys() if found.get(job) != expected.get(job))
    assert not differ, (
        f"{differ}: the save-if of a rust-cache step changed, or the step is new or gone. Use save-if: {MASTER_SAVES} "
        "and add the job to MASTER_SAVED, or save-if: false when another job saves the same key")


def test_master_runs_every_job_that_saves_its_caches():
    """Master must fill what only it may save. A push runs the Rust jobs and
    the nightly the release builds: a nightly that reuses a passed push skips
    the Rust jobs, never the release builds."""
    jobs = workflow()["jobs"]
    for name in ("candidate", "candidate-harness"):
        assert "push_passed" not in jobs[name]["if"] and "schedule" not in jobs[name]["if"], name
    for name in ("rust", "rust-lint"):
        # Skipped only for a change that needs no Rust lane, or by the nightly.
        assert "batch_passed" not in jobs[name]["if"] and "builds" not in jobs[name]["if"], name
    assert workflow()["concurrency"]["group"].startswith("${{ github.event_name == 'pull_request' && ")


def test_every_rust_cache_hashes_only_the_pinned_toolchain():
    for name, job in cached_jobs().items():
        steps = job["steps"]
        toolchain = next(step for step in steps if uses_action(step, "dtolnay/rust-toolchain"))
        assert toolchain["with"]["toolchain"] == pinned_channel(), name
        keep = next(step for step in steps if step.get("name") == TOOLCHAIN_STEP)
        cache = next(step for step in steps if uses_action(step, "Swatinem/rust-cache"))
        assert steps.index(toolchain) < steps.index(keep) < steps.index(cache), name
        # Never on a self-hosted runner: its toolchains belong to its owner.
        expected = "runner.environment != 'self-hosted'"
        if cache.get("if"):
            expected += f" && ({cache['if']})"
        assert keep["if"] == expected, name
        assert keep["shell"] == "pwsh" and keep["run"] == steps_by_name("parity-checks")[TOOLCHAIN_STEP]["run"]


# What both halves of the Rust checks install into the job's own Python, in
# their shared setup. A package either half needs is added here and there.
RUST_PYTHON = ["rust/ci/requirements-mcp.txt", "rust/ci/requirements-rust-checks.txt"]


def test_both_rust_halves_have_the_same_python_before_repository_code_runs():
    """The one job these halves came from installed its packages once, for
    every later step. A half that installs its own share breaks steps that
    never say what they need: the early golden replay's environment inherits
    psutil, PyYAML and psycopg (review round 1), and the ignored-tests check
    needs pytest."""
    fix = "install a new package in both halves' shared setup, and add it to RUST_PYTHON"
    for name in ("rust", "rust-lint"):
        installed = []
        for step in workflow()["jobs"][name]["steps"]:
            script = step.get("run") or ""
            # Whatever the flags: every requirement file and package named.
            own = [word for line in re.findall(r"^\s*python -m pip install (.*)$", script, re.M)
                   for word in line.split() if not word.startswith("-")]
            if own:
                assert "if" not in step and "continue-on-error" not in step, (
                    f"{name}: {step['name']!r} installs {own} only sometimes; both halves need the same packages always")
                installed += own
            elif re.search(r"^\s*(?:& )?(?:python|\$\S*[Pp]ython\S*) (?:-m (?:pytest|rust|ops)\b|\S+\.py\b|-m venv\b)", script, re.M):
                assert installed == RUST_PYTHON, (
                    f"{name}: {step['name']!r} runs with {installed} installed, not {RUST_PYTHON}: {fix}")
        assert installed == RUST_PYTHON, f"{name} installs {installed}, not {RUST_PYTHON}: {fix}"


def test_a_job_installs_pytest_before_it_runs_pytest():
    # Splitting the Rust job left its tests half without the step that had
    # installed it (probe run 51883978352: "No module named pytest"). An
    # install counts when it reaches the job's own Python and its step runs
    # whenever the pytest step does.
    seen = 0
    for name, job in workflow()["jobs"].items():
        installed = set()
        for step in job.get("steps") or []:
            condition = str(step.get("if", ""))
            for line in map(str.strip, (step.get("run") or "").splitlines()):
                if line.startswith("python -m pip install "):
                    for file in re.findall(r"-r (rust/ci/requirements-[a-z-]+\.txt)", line):
                        if re.search(r"^pytest==", (ROOT / file).read_text(encoding="utf-8"), re.M):
                            installed.add(condition)
                if line.startswith("python -m pytest "):
                    seen += 1
                    assert installed & {"", condition}, (name, step.get("name"), condition)
    assert seen > 20


WEEKLY_PREFIX = "v0-rust-${{ steps.cache_week.outputs.week }}"


def test_every_rust_cache_key_starts_with_the_week():
    # An exact hit never saves again and a partial match deletes target
    # files older than a week (issue #1520): every entry is rebuilt weekly,
    # and the readers name the same week as the jobs that save.
    for path in sorted((ROOT / ".github/workflows").glob("*.y*ml")):
        for name, job in (yaml.safe_load(path.read_text(encoding="utf-8")).get("jobs") or {}).items():
            steps = job.get("steps") or []
            caches = [step for step in steps if str(step.get("uses", "")).startswith("Swatinem/rust-cache")]
            for cache in caches:
                assert cache["with"]["prefix-key"] == WEEKLY_PREFIX, (path.name, name)
                week = [step for step in steps if step.get("id") == "cache_week"]
                assert len(week) == 1 and steps.index(week[0]) < steps.index(cache), (path.name, name)
                assert "if" not in week[0] and week[0]["shell"] == "pwsh", (path.name, name)
                assert "[DateTime]::UtcNow" in week[0]["run"] and "ISOWeek]::GetYear" in week[0]["run"]
                assert week[0]["run"] == steps_by_name("rust")["Name this week's Rust cache"]["run"]


def steps_by_name(job):
    return {step.get("name"): step for step in workflow()["jobs"][job]["steps"]}


def test_parity_suites_cache_under_their_own_keys():
    cache = next(step for step in workflow()["jobs"]["parity-checks"]["steps"]
                 if uses_action(step, "Swatinem/rust-cache"))
    # Nine suites shared one key: the first to save fixed it, and on an
    # exact hit no later suite's compile was ever saved.
    assert cache["with"]["key"] == "${{ matrix.suite }}"
    assert "shared-key" not in cache["with"]
    assert cache["if"] == CACHED_IF
    assert CACHED_SUITES <= set(PARITY_SUITES)


TOOLCHAIN_STUBS = r'''$ErrorActionPreference = 'stop'
function rustup {
    Add-Content -LiteralPath $env:PL_LOG -Value ($args -join ' ')
    if ($args[0] -eq 'toolchain' -and $args[1] -eq 'list') {
        $env:PL_TOOLCHAINS -split ';'
        $global:LASTEXITCODE = 0
    } elseif ($args[1] -eq 'uninstall') {
        $global:LASTEXITCODE = [int]$env:PL_UNINSTALL_EXIT
    } else { $global:LASTEXITCODE = 0 }
}
'''


@pytest.mark.parametrize("toolchains, removed, exit_code, accepted", [
    (["stable-x86_64-pc-windows-msvc", "1.94.0-x86_64-pc-windows-msvc (active, default)"],
     ["stable-x86_64-pc-windows-msvc"], 0, True),
    (["1.94.0-x86_64-unknown-linux-gnu (default)"], [], 0, True),
    (["stable-x86_64-unknown-linux-gnu", "1.99.0-x86_64-unknown-linux-gnu",
      "1.94.0-x86_64-unknown-linux-gnu (default)"],
     ["stable-x86_64-unknown-linux-gnu", "1.99.0-x86_64-unknown-linux-gnu"], 0, True),
    (["stable-x86_64-pc-windows-msvc", "1.94.0-x86_64-pc-windows-msvc (default)"],
     ["stable-x86_64-pc-windows-msvc"], 1, False),
    # A near miss: 1.94.0 as a prefix of another release is not the pin.
    (["1.94.01-x86_64-pc-windows-msvc", "1.94.0-x86_64-pc-windows-msvc (default)"],
     ["1.94.01-x86_64-pc-windows-msvc"], 0, True),
])
def test_toolchain_cleanup_removes_only_unpinned_toolchains(tmp_path, toolchains, removed, exit_code, accepted):
    import os
    step = steps_by_name("parity-checks")[TOOLCHAIN_STEP]
    log = tmp_path / "rustup.log"
    log.write_text("", encoding="utf-8")
    env = dict(os.environ, PL_LOG=str(log), PL_TOOLCHAINS=";".join(toolchains),
               PL_UNINSTALL_EXIT=str(exit_code), GITHUB_WORKSPACE=str(ROOT))
    result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-Command", TOOLCHAIN_STUBS + step["run"]],
                            env=env, capture_output=True, text=True)
    assert (result.returncode == 0) == accepted, result.stdout + result.stderr
    calls = log.read_text(encoding="utf-8").splitlines()
    uninstalled = [call.split()[-1] for call in calls if call.startswith("toolchain uninstall")]
    assert uninstalled == (removed if accepted else removed[:1])


def test_toolchain_cleanup_refuses_without_a_pinned_channel(tmp_path):
    import os
    step = steps_by_name("parity-checks")[TOOLCHAIN_STEP]
    (tmp_path / "rust").mkdir()
    (tmp_path / "rust/rust-toolchain.toml").write_text("[toolchain]\n", encoding="utf-8")
    log = tmp_path / "rustup.log"
    log.write_text("", encoding="utf-8")
    env = dict(os.environ, PL_LOG=str(log), PL_TOOLCHAINS="stable-x86_64-pc-windows-msvc",
               PL_UNINSTALL_EXIT="0", GITHUB_WORKSPACE=str(tmp_path))
    result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-Command", TOOLCHAIN_STUBS + step["run"]],
                            env=env, capture_output=True, text=True)
    assert result.returncode != 0
    assert "uninstall" not in log.read_text(encoding="utf-8")


# --- observability: runner facts, failure names, durations and junit ---

FACTS_STEP = "Record the runner image and CPU count"
CONTROL_RUN = "admitted_commit_survives_cancel_and_next_pull"


def pytest_lines(script):
    return [line.strip() for line in script.splitlines()
            if re.match(r"(& \$oraclePython|python) -m pytest\b", line.strip())]


def test_parity_shards_record_their_runner():
    steps = workflow()["jobs"]["parity-checks"]["steps"]
    facts = steps[3]
    assert facts["name"] == FACTS_STEP and "if" not in facts and facts["shell"] == "pwsh"
    assert uses_action(steps[2], "actions/checkout")


def test_parity_pytest_runs_name_failures_and_keep_reports():
    steps = workflow()["jobs"]["parity-checks"]["steps"]
    reports = []
    for step in steps:
        for line in pytest_lines(step.get("run", "")):
            if CONTROL_RUN in line:
                # The mutant control must fail; its report would read as a failure.
                assert "--junitxml" not in line
                continue
            assert " -ra " in f" {line} " and "--durations=30" in line, (step["name"], line)
            # pwsh steps name the report with Join-Path; a default-shell step
            # (bash on Linux) with the runner.temp expression.
            joined = re.search(r"--junitxml \(Join-Path \$env:RUNNER_TEMP '(junit/[^']+)'\)", line)
            reports.append("${{ runner.temp }}/" + joined.group(1) if joined else
                           re.search(r"--junitxml (\$\{\{ runner\.temp \}\}\S+|\S+)", line).group(1))
    assert len(reports) >= 12 and len(set(reports)) == len(reports), reports
    upload = next(step for step in steps if step.get("name") == "Retain parity pytest reports")
    assert upload["if"] == "always()"
    assert upload["with"]["path"] == "${{ runner.temp }}/junit/*.xml"
    assert upload["with"]["name"] == ARTIFACT_PREFIX + "parity-junit-${{ runner.os }}-${{ matrix.suite }}"
    own = [path for path in reports if path.startswith("${{ runner.temp }}/junit/")]
    # Every report lands in the shared upload (the eval harness's own report
    # left with its differential tests).
    assert set(reports) == set(own)


def test_runner_facts_name_cpus_and_image(tmp_path):
    import os
    step = next(s for s in workflow()["jobs"]["parity-checks"]["steps"] if s.get("name") == FACTS_STEP)
    summary = tmp_path / "summary.md"
    env = dict(os.environ, ImageOS="win25", ImageVersion="20261012.1.0", RUNNER_OS="Windows",
               RUNNER_ARCH="X64", RUNNER_ENVIRONMENT="github-hosted", GITHUB_STEP_SUMMARY=str(summary))
    result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-Command", step["run"]],
                            env=env, capture_output=True, text=True)
    assert result.returncode == 0, result.stderr
    assert f"image win25 20261012.1.0, {os.cpu_count()} logical CPUs" in result.stdout
    assert result.stdout.strip() in summary.read_text(encoding="utf-8-sig")


def test_job_environments_use_only_pre_runner_contexts():
    # GitHub rejects the entire workflow before dispatch when runner.temp
    # is used in job-level env; it is available only after a runner starts.
    for name, job in workflow()["jobs"].items():
        assert not re.search(r"\brunner[.\[]", json.dumps(job.get("env", {}))), name


def test_no_ordinary_ci_job_selects_or_exports_a_python_oracle():
    # The Python freeze (14 November 2026): nothing a pull request, a batch,
    # a master push or a schedule starts binds an event oracle, and since the
    # stress loop's live selections were retired, neither does a stress loop.
    jobs = workflow()["jobs"]
    assert not any(s.get("id") == "ci_oracle" for s in jobs["scope"]["steps"])
    assert "oracle_base" not in jobs["scope"]["outputs"]
    assert "oracle_base" not in jobs["stress-plan"]["outputs"]
    for name, job in jobs.items():
        for step in job.get("steps", []):
            assert "oracle_selection" not in step.get("run", ""), (name, step.get("name"))
            assert "phase1_oracle" not in step.get("run", ""), (name, step.get("name"))
    # Nothing reads PSEUDOLIFE_PORT_ORACLE_ROOT any more: cli_version_contract
    # takes the native version from the crate itself (December 2026).
    for name, job in jobs.items():
        for step in job.get("steps", []):
            assert "PSEUDOLIFE_PORT_ORACLE_ROOT" not in step.get("run", ""), (name, step.get("name"))


@pytest.mark.parametrize("name", ["rust", "candidate", "candidate-harness", "fixtures", "daemon-image"])
def test_failed_manual_ci_scope_spends_no_build_slots(name):
    from ci_budget import Evaluator
    job = workflow()["jobs"][name]
    condition = job["if"][3:-2].replace("inputs.mode", "'ci'").replace("needs.scope.result", "'failure'")
    assert Evaluator("workflow_dispatch", ["scope"], set()).run(condition) is False
    # Every other event retains its scope-failure fail-safe, so a failed
    # classifier cannot suppress valid PR, merge-group, push or nightly work.
    for event in ("pull_request", "merge_group", "push", "schedule"):
        assert Evaluator(event, ["scope"], set()).run(condition) is not False
