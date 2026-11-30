"""The early replay selects owners conservatively without loading product code."""
import json
from types import SimpleNamespace

import pytest

import pr_precheck as precheck
from parity_scope import SHIM_COMMANDS, reached


def test_transitive_relative_and_function_local_imports_are_owners():
    sources = {
        "pseudolife_memory/__init__.py": "",
        "pseudolife_memory/doctor_cli.py": "def main():\n from .health import probe\n",
        "pseudolife_memory/health.py": "from .platform import paths\n",
        "pseudolife_memory/platform/__init__.py": "",
        "pseudolife_memory/platform/paths.py": "raise RuntimeError('never import me')\n",
    }
    graph = precheck.import_graph(sources)
    paths = precheck.dependencies(graph, ["pseudolife_memory/doctor_cli.py"])
    assert paths == set(sources)


def test_a_literal_product_module_name_is_not_an_import():
    graph = precheck.import_graph({"pseudolife_memory/a.py": "label = 'pseudolife_memory.b'\n",
                                  "pseudolife_memory/b.py": ""})
    assert precheck.dependencies(graph, ["pseudolife_memory/a.py"]) == {"pseudolife_memory/a.py"}


def test_source_owners_follow_each_rows_transitive_imports(tmp_path):
    package = tmp_path / "pseudolife_memory"
    package.mkdir()
    (package / "doctor_cli.py").write_text("from . import health\n")
    (package / "health.py").write_text("value = 1\n")
    (package / "lease_cli.py").write_text("value = 2\n")
    owners = precheck.python_owners(tmp_path)
    assert owners["pseudolife_memory/doctor_cli.py"] == ("doctor",)
    assert owners["pseudolife_memory/health.py"] == ("doctor",)
    assert owners["pseudolife_memory/lease_cli.py"] == ("lease", "lease_operator")


@pytest.mark.parametrize("path", ["pseudolife_memory/new_helper.py", "rust/shim/src/new_shared.rs",
                                  "rust/shared/src/lib.rs", "rust/ci/pr_precheck.py", "ops/new-runtime.py"])
def test_unknown_runtime_inputs_select_every_row(path):
    assert precheck.rows_for(path, {}) == precheck.ROWS


def test_a_mapped_doctor_source_reaches_its_row():
    assert precheck.rows_for("pseudolife_memory/doctor_cli.py", {"pseudolife_memory/doctor_cli.py": ("doctor",)}) == ("doctor",)
    assert precheck.rows_for("rust/shim/src/cli/doctor/mod.rs", {}) == ("doctor", "console")
    assert precheck.rows_for("rust/cli_harness/goldens/doctor.windows.json", {}) == ("doctor",)


@pytest.mark.parametrize("path, move", [
    # restore_cli's move_native answers the move row through the cli.rs
    # dispatcher, a link the import scan never sees.
    ("rust/shim/src/cli/restore_cli/move_native/mod.rs", True),
    ("rust/shim/src/cli/restore_cli/move_native/target.rs", True),
    # The near miss: a command that never reaches move.
    ("rust/shim/src/cli/transfer.rs", False),
])
def test_the_native_move_source_reaches_the_move_row(path, move):
    assert ("move" in precheck.rows_for(path, {})) is move


@pytest.mark.parametrize("path", ["README.md", "docs/guide/install.md", "changelog.d/2026-11-05-example.md"])
def test_document_changes_need_no_replay(path):
    assert precheck.rows_for(path, {}) == ()


def test_daemon_implementation_reaches_the_row_that_invokes_its_binary():
    import tomllib
    manifest = tomllib.loads((precheck.ROOT / "rust/shim/Cargo.toml").read_text())
    workspace = tomllib.loads((precheck.ROOT / "rust/Cargo.toml").read_text())["workspace"]["dependencies"]
    resolved = [workspace[name] if isinstance(value, dict) and value.get("workspace") else value
                for name, value in manifest["dependencies"].items()]
    assert not any("path" in value for value in resolved if isinstance(value, dict))
    assert precheck.rows_for("rust/daemon/src/service.rs", {}) == ("migrate_flat",)
    assert precheck.rows_for("rust/daemon/harness/shared.py", {}) == precheck.ROWS


@pytest.mark.parametrize("path", ["rust/ci/ci_budget.json", "rust/ci/ci_budget.py",
                                  "rust/ci/ci_budget_accept/reason.json", "rust/ci/ci_budget_fingerprints.json"])
def test_budget_metadata_changes_do_not_replay_runtime_cases(path):
    assert precheck.rows_for(path, {}) == ()
    assert precheck.judges_for(path, {}, {}) == ()


@pytest.mark.parametrize("path", ["rust/Cargo.toml", "rust/Cargo.lock", "rust/rust-toolchain.toml",
                                  ".cargo/config.toml", "rust/.cargo/config.toml", "tests/__init__.py"])
def test_shared_build_inputs_and_test_package_initializer_replay_every_golden_row(path):
    from parity_scope import UNREPLAYED_ROWS
    selected = precheck.select([path])
    assert selected["linux"] == [row for row in precheck.ROWS if row not in UNREPLAYED_ROWS]
    # The frozen judge probes left CI with the Python freeze (14 November 2026).
    assert selected["judges"] == []


@pytest.mark.parametrize("path", [*[f"rust/shim/src/cli/{entry}" for entry in SHIM_COMMANDS],
    "rust/shim/src/cli/doctor/mod.rs", "rust/shim/src/cli/lease/mod.rs", "rust/shim/src/cli/wait_mail.rs",
    "rust/shim/src/shared.rs", "rust/shim/README.md"])
def test_no_shim_change_selects_a_frozen_judge(path):
    # The judges left CI with the Python freeze: no path reaches them.
    assert "judges" not in reached(path)
    assert precheck.select([path])["judges"] == []


def test_report_artifact_upload_is_not_a_pr_gate():
    import yaml
    jobs = yaml.safe_load((precheck.ROOT / ".github/workflows/rust.yml").read_text())["jobs"]
    upload = next(step for step in jobs["rust"]["steps"] if step.get("name") == "Retain ordinary PR parity precheck case IDs")
    assert upload["continue-on-error"] is True


# Two pull requests whose Windows-only recordings went red on the Windows
# precheck before 30 November 2026, each fixed by a Windows re-record: #1644
# (tunnel junction cases, runs 43800870616 and 43805234190) and #1957 (three
# connect cases, run 45409067877 at dadfe45d1). Their whole diffs, from
# `gh pr view <n> --json files`, plus the narrowest such diff: one Windows
# recording alone.
PR_1644 = [
    ".github/workflows/ci.yml", "changelog.d/2026-11-16-private-files-behind-a-trusted-link.md",
    "docs/guide/configuration.md", "llms-full.txt", "plugin/hooks/coordination-start.sh",
    "plugin/hooks/session-end.sh", "plugin/hooks/session-start.sh", "plugin/hooks/stop-wake.sh",
    "plugin/hooks/subagent-board.sh", "rust/ci/ci_budget_accept/2026-11-16-d587b435e17e446eac1f5ffebd611241.json",
    "rust/cli_harness/goldens/tunnel.windows.json", "rust/cli_harness/rows/tunnel.py",
    "rust/shared/windows_security.rs", "rust/shim/src/board/state.rs", "rust/shim/src/cli.rs",
    "rust/shim/src/cli/doctor/mod.rs", "rust/shim/src/cli/doorbell_files.rs", "rust/shim/src/cli/update/seams.rs",
    "rust/shim/src/cli/update/tests.rs", "rust/shim/src/credentials.rs", "rust/shim/src/errors.rs",
    "rust/shim/src/lib.rs", "rust/shim/src/lifecycle.rs", "rust/shim/src/private_path.rs",
    "rust/shim/src/private_path_tests.rs", "rust/shim/src/raw_http.rs", "rust/shim/src/runtime/launch.rs",
    "rust/shim/src/runtime/tests.rs", "rust/shim/src/upstream.rs", "rust/shim/tests/auth_credentials.rs",
    "rust/shim/tests/auth_windows_security.rs", "rust/shim/tests/private_files_behind_links.rs",
    "tests/suite_classes.txt", "tests/test_private_path_hooks.py", "tests/test_stop_wake_hook.py"]
PR_1957 = [
    "changelog.d/2026-11-24-messages-name-native-steps.md", "evals/rust_port/test_cli_dispatch_lane.py",
    "ops/install-hook-native.sh", "plugin/README.md", "rust/cli_harness/goldens/connect.linux.json",
    "rust/cli_harness/goldens/connect.windows.json", "rust/cli_harness/goldens/doctor.linux.json",
    "rust/cli_harness/goldens/doctor.windows.json", "rust/cli_harness/rows/doctor.py",
    "rust/shim/src/cli/connect/discover.rs", "rust/shim/src/cli/doctor/mod.rs",
    "rust/shim/src/cli/installer/claude_desktop_tests.rs", "rust/shim/src/cli/transfer/import.rs",
    "rust/shim/src/cli_help.txt", "rust/shim/src/lifecycle.rs", "rust/shim/tests/auth_lifecycle_updates.rs",
    "rust/shim/tests/cli_connect_contract.rs", "rust/shim/tests/cli_dispatch_contract.rs",
    "rust/shim/tests/nonboard_final_assertions.rs", "tests/test_client_install_ux_native.py",
    "tests/test_installer_legacy_hooks_native.py"]
WINDOWS_RECORDING_DIFFS = [pytest.param(PR_1644, id="pr-1644"), pytest.param(PR_1957, id="pr-1957"),
                           pytest.param(["rust/cli_harness/goldens/connect.windows.json"], id="windows-recording-only")]


@pytest.mark.parametrize("files", WINDOWS_RECORDING_DIFFS)
def test_an_ordinary_pr_replays_no_golden_on_windows(files):
    # Maintainer ruling, 30 November 2026: an ordinary pull request replays
    # the goldens on Linux only, even when it edits a Windows recording.
    plan = precheck.select(files)
    assert plan["linux"] and plan["windows"] == []


def batch_replays_on_both_systems(files):
    """The suites a batch with this diff runs in its parity matrix (a
    pull_request from integrate/*, never the ordinary precheck), after
    checking that matrix crosses every suite with both hosted systems."""
    import yaml
    from parity_scope import EXCLUDE_EXPRESSION, SYSTEMS, matrix, select
    jobs = yaml.safe_load((precheck.ROOT / ".github/workflows/rust.yml").read_text(encoding="utf-8"))["jobs"]
    axes = jobs["parity-checks"]["strategy"]["matrix"]
    assert axes["os"] == list(SYSTEMS) == ["ubuntu-latest", "windows-latest"]
    assert axes["exclude"] == EXCLUDE_EXPRESSION
    suites, _ = select("pull_request", files)
    assert matrix(suites)["exclude"] == []
    return suites


@pytest.mark.parametrize("files", WINDOWS_RECORDING_DIFFS)
def test_the_batch_replays_these_diffs_rows_on_both_systems(files):
    # A Windows-only recording difference now shows at the batch: for each
    # of these diffs, its parity matrix runs, on both hosted systems, the
    # shard of every row the ordinary PR replays on Linux.
    from parity_scope import ROW_SUITES
    suites = batch_replays_on_both_systems(files)
    for row in precheck.select(files)["linux"]:
        assert ROW_SUITES[row] in suites, row


def test_a_windows_recording_edit_reaches_its_rows_batch_shard():
    # Every replayable row: a diff of its Windows recording alone, the kind
    # only the Windows replay used to read, runs that row's shard in the batch.
    from parity_scope import ROW_SUITES, UNREPLAYED_ROWS
    rows = [row for row in precheck.ROWS if row not in UNREPLAYED_ROWS]
    assert rows
    for row in rows:
        files = [f"rust/cli_harness/goldens/{row}.windows.json"]
        assert precheck.select(files) == {"schema": 1, "linux": [row], "windows": [], "judges": []}
        assert ROW_SUITES[row] in batch_replays_on_both_systems(files), row


def test_every_replayable_row_has_a_batch_shard_and_full_runs_take_them_all():
    # Rows a batch diff does not reach replay on both systems on the master
    # push that merges it (every suite less the pairs the batch passed) and
    # on the nightly.
    from parity_scope import ALL, ROW_SUITES, UNREPLAYED_ROWS, select
    assert {row for row in precheck.ROWS if row not in UNREPLAYED_ROWS} <= set(ROW_SUITES)
    for event in ("push", "schedule", "workflow_dispatch"):
        assert select(event, None)[0] == list(ALL)


def test_missing_diff_selects_all_linux_rows_and_no_windows_rows(tmp_path, monkeypatch):
    monkeypatch.setattr(precheck, "python_owners", lambda root: {})
    from parity_scope import UNREPLAYED_ROWS
    plan = precheck.select(None, tmp_path)
    assert plan["linux"] == [row for row in precheck.ROWS if row not in UNREPLAYED_ROWS]
    assert plan["windows"] == [] and plan["judges"] == []


@pytest.mark.parametrize("files", WINDOWS_RECORDING_DIFFS)
def test_windows_outputs_skip_every_precheck_step(tmp_path, monkeypatch, files):
    # Were the selector to run on Windows, its outputs would still gate
    # every precheck step off there.
    monkeypatch.setattr(precheck, "changed_files", lambda: files)
    monkeypatch.setattr(precheck, "os", SimpleNamespace(name="nt"))
    output = tmp_path / "output"
    assert precheck.main(["--github-output", str(output)]) == 0
    fields = dict(line.split("=", 1) for line in output.read_text().splitlines())
    assert {key: fields[key] for key in ("enabled", "golden", "judges", "full_runtime", "test_login")} == dict.fromkeys(
        ("enabled", "golden", "judges", "full_runtime", "test_login"), "false")


@pytest.mark.parametrize("path", ["rust/cli_harness/goldens/audit.linux.json", "rust/cli_harness/rows/backup.py",
                                  "rust/shim/src/cli/migrate_flat.rs", "pyproject.toml"])
def test_rows_without_a_committed_golden_replay_are_never_recorded(path):
    # Their only CI replay recorded the Python oracle first (coverage_plan's
    # record/golden pairs); since the freeze the precheck never records.
    from parity_scope import UNREPLAYED_ROWS
    selected = precheck.select([path])
    assert not set(UNREPLAYED_ROWS) & set(selected["linux"])
    assert not set(UNREPLAYED_ROWS) & set(selected["windows"])


@pytest.mark.parametrize("row,full", [("doctor", False), ("transfer", True), ("test_login", True),
                                    ("lease", True), ("lease_operator", True), ("maintainer", True), ("invite", True)])
def test_scope_outputs_distinguish_light_and_seeder_runtimes(tmp_path, monkeypatch, row, full):
    value = {"schema": 1, "linux": [row], "windows": [row], "judges": []}
    monkeypatch.setattr(precheck, "select", lambda files: value)
    monkeypatch.setattr(precheck, "changed_files", lambda: [])
    output = tmp_path / "output"
    assert precheck.main(["--github-output", str(output)]) == 0
    fields = dict(line.split("=", 1) for line in output.read_text().splitlines())
    assert fields["enabled"] == "true" and fields["full_runtime"] == str(full).lower()


def test_prechecks_are_ordinary_pr_only_and_keep_python_dependencies_isolated():
    import yaml
    jobs = yaml.safe_load((precheck.ROOT / ".github/workflows/rust.yml").read_text())["jobs"]
    steps = {step.get("name"): step for step in jobs["rust"]["steps"]}
    selected = steps["Select ordinary PR parity prechecks"]
    # Linux only (30 November 2026): on Windows the selector is skipped, so
    # every step below that reads its outputs is skipped too, while the
    # replay step itself stays in both jobs for ops/integrate.py.
    assert selected["if"] == "runner.os == 'Linux' && github.event_name == 'pull_request' && needs.scope.outputs.full == 'false'"
    readers = [step for step in jobs["rust"]["steps"] if "steps.precheck." in json.dumps(step)]
    assert readers and all(str(step.get("if", "")).startswith(("steps.precheck.outputs.", "always() && steps.precheck.outputs.",
                                                                "runner.os == 'Linux' && steps.precheck.outputs."))
                           for step in readers)
    assert jobs["rust"]["timeout-minutes"] == "${{ github.event_name == 'pull_request' && needs.scope.outputs.full == 'false' && (matrix.os == 'windows-latest' && 127 || 100) || (matrix.os == 'windows-latest' && 101 || 75) }}"
    runtime = steps["Install the selected PR precheck dependencies"]
    assert "venv --system-site-packages" in runtime["run"] and "GITHUB_ENV" not in runtime["run"]
    replay = steps["Replay touched PR goldens"]
    assert replay["env"]["PRECHECK_PYTHON"] == "${{ steps.precheck_runtime.outputs.python }}"
    assert runtime["if"] == "steps.precheck.outputs.enabled == 'true'"
    assert replay["if"] == "steps.precheck.outputs.golden == 'true'"
    assert not replay.get("continue-on-error", False)
    assert "--only goldens" in replay["run"]
    assert "--publish --only goldens" in steps["Summarize PR golden replay"]["run"]
    ordered = [step.get("name") for step in jobs["rust"]["steps"]]
    assert ordered.index(replay["name"]) < ordered.index("Nextest")
    # The report-only frozen judge probes left CI with the Python freeze
    # (14 November 2026): no job runs them.
    assert not any("--only judges" in step.get("run", "") for job in jobs.values() for step in job.get("steps", []))
    assert "frozen-probes" not in jobs
    assert not any("precheck" in name for name in jobs)


def test_precheck_data_tests_join_the_native_windows_lite_selection():
    import yaml
    jobs = yaml.safe_load((precheck.ROOT / ".github/workflows/ci.yml").read_text())["jobs"]
    scripts = "\n".join(step.get("run", "") for step in jobs["test-lite-windows"]["steps"])
    assert "rust/ci/test_pr_precheck.py" in scripts and "rust/ci/test_pr_precheck_run.py" in scripts


def test_probe_only_selection_does_not_require_golden_setup(tmp_path, monkeypatch):
    value = {"schema": 1, "linux": [], "windows": [], "judges": ["cli-argv"]}
    monkeypatch.setattr(precheck, "select", lambda files: value)
    monkeypatch.setattr(precheck, "changed_files", lambda: [])
    output = tmp_path / "output"
    assert precheck.main(["--github-output", str(output)]) == 0
    fields = dict(line.split("=", 1) for line in output.read_text().splitlines())
    assert fields["enabled"] == "true" and fields["golden"] == "false" and fields["judges"] == "true"
