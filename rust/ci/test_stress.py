"""rust.yml's stress mode: one selection on N fresh hosted runners, one row each."""

import json
import os
import re
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest
import yaml

import stress
from workflow_pins import parse_requirements, uses_action

ROOT = Path(__file__).resolve().parents[2]
CI_ONLY = "(github.event_name != 'workflow_dispatch' || inputs.mode == 'ci')"
CI_OR_STRESS = "github.event_name != 'workflow_dispatch' || (inputs.mode == 'ci' || inputs.mode == 'stress')"


def raw_workflow():
    return yaml.safe_load((ROOT / ".github/workflows/rust.yml").read_text(encoding="utf-8"))


def candidates(directory: Path, names=None) -> str:
    """A candidates directory holding the named stand-in binaries (default
    every binary a stress kind needs), as the stress job's downloads leave it."""
    directory.mkdir(parents=True, exist_ok=True)
    for name in names if names is not None else {n for b in stress.BUILDS.values() for n in b}:
        stress.binary(directory, name).write_bytes(b"")
    return str(directory)


PLAN_BOTH = "candidate=true\ncandidate_harness=true\n"
PLAN_NONE = "candidate=false\ncandidate_harness=false\n"


@pytest.mark.parametrize("selection, parsed", [
    ("tests/test_wait_mail_cli.py::test_ring_wakes", ("pytest", ["tests/test_wait_mail_cli.py::test_ring_wakes"])),
    ("tests/test_a.py::test_x[1-2] rust/daemon/harness/test_mcp_wire.py",
     ("pytest", ["tests/test_a.py::test_x[1-2]", "rust/daemon/harness/test_mcp_wire.py"])),
])
def test_a_selection_names_pytest_nodes(selection, parsed):
    assert stress.parse(selection) == parsed


@pytest.mark.parametrize("selection", [
    "row:hook", " row:hook/briefing-https-hook-json ", "scenario:security-open",
    "row:mail row:hook", "tests/test_a.py row:hook", "cargo:pseudolife-stdio/board scenario:tokenless",
    "row:", "scenario:",
])
def test_the_retired_row_and_scenario_selections_name_their_replacements(selection):
    # They ran live comparisons against the frozen Python oracle; the
    # refusal names the golden replay of the same item, which replaces it.
    with pytest.raises(ValueError, match="retired with it") as refused:
        stress.parse(selection)
    retired = next(token for token in selection.split() if token.split(":")[0] in ("row", "scenario"))
    message = str(refused.value)
    assert repr("golden-" + retired) in message and stress.CARGO_FORM in message
    # The suggestion is checked first: one that would be refused too says so.
    try:
        stress.parse("golden-" + retired)
    except ValueError:
        assert "has no golden replay either" in message
    else:
        assert "replay its committed golden with" in message and stress.GOLDEN_ROW_FORM in message


@pytest.mark.parametrize("selection, why", [("row:audit", "not a row a parity shard replays"),
                                            ("scenario:trust-bind", "not a scenario a parity step replays")])
def test_a_retired_item_with_no_golden_replay_is_told_so_at_once(selection, why):
    with pytest.raises(ValueError, match="has no golden replay either") as refused:
        stress.parse(selection)
    assert why in str(refused.value) and "replay its committed golden" not in str(refused.value)


@pytest.mark.parametrize("selection", [
    "",
    # Options and paths outside the tree are not a named selection.
    "-k wait", "tests/test_a.py -x", "../outside.py", "tests/test_a.py;rm", "tests/",
])
def test_anything_else_is_refused_with_the_accepted_forms(selection):
    with pytest.raises(ValueError, match="pytest node ids"):
        stress.parse(selection)


@pytest.mark.parametrize("selection, parsed", [
    ("cargo:pseudolife-stdio/board_retry_contract", ("cargo", ["pseudolife-stdio/board_retry_contract"])),
    (" cargo:pseudolife-stdio/board_retry_contract::board_identity_check_rides_out_one_failure ",
     ("cargo", ["pseudolife-stdio/board_retry_contract::board_identity_check_rides_out_one_failure"])),
    # A test inside a module keeps its libtest path.
    ("cargo:pseudolife-daemon/http_contract::tests::Inner_case",
     ("cargo", ["pseudolife-daemon/http_contract::tests::Inner_case"])),
    # #844's four binaries in one loop.
    ("cargo:pseudolife-stdio/board_retry_contract cargo:pseudolife-stdio/board_codex_recovery",
     ("cargo", ["pseudolife-stdio/board_retry_contract", "pseudolife-stdio/board_codex_recovery"])),
])
def test_a_selection_can_name_cargo_integration_test_binaries(selection, parsed):
    assert stress.parse(selection) == parsed


@pytest.mark.parametrize("selection", [
    "cargo:", "cargo:pseudolife-stdio", "cargo:pseudolife-stdio/", "cargo:/board_retry_contract",
    "cargo:Pseudolife/board", "cargo:pseudolife-stdio/board::", "cargo:pseudolife-stdio/board::a::",
    "cargo:pseudolife-stdio/board::a-b", "cargo:pseudolife-stdio/board::a;rm",
    "cargo:pseudolife-stdio/board -E all()", "cargo:pseudolife-stdio/../board",
    # One kind per loop: the build and the evidence differ by kind.
    "cargo:pseudolife-stdio/board tests/test_a.py", "tests/test_a.py cargo:pseudolife-stdio/board",
])
def test_a_malformed_or_mixed_cargo_selection_is_refused(selection):
    with pytest.raises(ValueError, match=r"cargo:<package>/\[bin/\]<test binary>\[::<test>\]"):
        stress.parse(selection)


DAEMON_BIN = "pseudolife-daemon/bin/pseudolife-daemon"
SHUTDOWN = "background::tests::shutdown_ends_within_its_deadlines_when_work_is_stuck"


def test_a_selection_can_name_a_binary_targets_unit_tests():
    # A binary crate has no library for an integration test to import, so its
    # timing-sensitive tests are unit tests in the bin target's test binary.
    assert stress.parse(f"cargo:{DAEMON_BIN}::{SHUTDOWN}") == ("cargo", [f"{DAEMON_BIN}::{SHUTDOWN}"])
    assert stress.cargo_item(f"{DAEMON_BIN}::{SHUTDOWN}") == (
        "pseudolife-daemon", "bin/pseudolife-daemon", SHUTDOWN)


@pytest.mark.parametrize("target", ["lib", "lib::runtime::tests::launch", "test/lib::integration_case",
                                   "bin/library"])
def test_a_library_selection_and_nearby_target_names_parse(target):
    name = f"pseudolife-stdio/{target}"
    assert stress.parse(f"cargo:{name}") == ("cargo", [name])


@pytest.mark.parametrize("suffix", ["", "::case"])
def test_the_reserved_library_name_cannot_be_combined_with_bin(suffix):
    with pytest.raises(ValueError, match="lib is reserved"):
        stress.parse(f"cargo:pseudolife-stdio/bin/lib{suffix}")


def test_a_library_selection_uses_the_packages_binary_id_and_keeps_exact_tests(tmp_path):
    names = ["pseudolife-stdio/lib::runtime::tests::launch", "pseudolife-stdio/lib",
             "pseudolife-stdio/test/lib::integration_case"]
    assert stress.cargo_item(names[0]) == ("pseudolife-stdio", "lib", "runtime::tests::launch")
    assert stress.filterset(names) == (
        "(binary_id(=pseudolife-stdio) & test(=runtime::tests::launch))"
        " | (binary_id(=pseudolife-stdio))"
        " | (binary_id(=pseudolife-stdio::lib) & test(=integration_case))")
    argv = stress.archive_command(names, tmp_path / "a.tar.zst")
    assert argv.count("--lib") == 1
    assert [argv[i + 1] for i, a in enumerate(argv) if a == "--test"] == ["lib"]
    assert "--bin" not in argv
    assert argv[argv.index("-E") + 1] == "binary_id(=pseudolife-stdio) | binary_id(=pseudolife-stdio::lib)"


def test_library_and_bin_targets_can_share_an_archive(tmp_path):
    argv = stress.archive_command(["pseudolife-stdio/lib::case", f"{DAEMON_BIN}::{SHUTDOWN}"],
                                 tmp_path / "a.tar.zst")
    assert argv.count("--lib") == 1
    assert [argv[i + 1] for i, a in enumerate(argv) if a == "--bin"] == ["pseudolife-daemon"]
    assert "--test" not in argv


@pytest.mark.parametrize("selection", [
    "cargo:pseudolife-daemon/bin/", "cargo:pseudolife-daemon/bin/../x", "cargo:pseudolife-daemon/bin/bin/x",
    "cargo:pseudolife-daemon/lib/x", "cargo:pseudolife-daemon/bin//x", "cargo:pseudolife-daemon/bin/X",
    "cargo:pseudolife-daemon/lib/bin/x", "cargo:pseudolife-daemon/test/library",
])
def test_a_malformed_bin_selection_is_refused(selection):
    with pytest.raises(ValueError, match=r"cargo:<package>/\[bin/\]<test binary>"):
        stress.parse(selection)


def test_a_bin_item_is_archived_with_bin_and_filtered_by_nextests_binary_id(tmp_path):
    names = [f"{DAEMON_BIN}::{SHUTDOWN}", "pseudolife-daemon/pdfium_provision"]
    # nextest names a bin target's test binary <package>::bin/<name>.
    assert stress.filterset(names) == (
        f"(binary_id(=pseudolife-daemon::bin/pseudolife-daemon) & test(={SHUTDOWN}))"
        " | (binary_id(=pseudolife-daemon::pdfium_provision))")
    argv = stress.archive_command(names, tmp_path / "a.tar.zst")
    assert [argv[i + 1] for i, a in enumerate(argv) if a == "--bin"] == ["pseudolife-daemon"]
    assert [argv[i + 1] for i, a in enumerate(argv) if a == "--test"] == ["pdfium_provision"]
    assert argv[argv.index("-E") + 1] == (
        "binary_id(=pseudolife-daemon::bin/pseudolife-daemon) | binary_id(=pseudolife-daemon::pdfium_provision)")


def test_cargo_items_become_one_nextest_filterset():
    names = ["pseudolife-stdio/board_retry_contract::a::b", "pseudolife-stdio/board_codex_recovery"]
    assert stress.filterset(names) == ("(binary_id(=pseudolife-stdio::board_retry_contract) & test(=a::b))"
                                       " | (binary_id(=pseudolife-stdio::board_codex_recovery))")
    # The archive holds whole binaries; test() is a run-time choice.
    assert stress.filterset(names, binaries_only=True) == (
        "binary_id(=pseudolife-stdio::board_retry_contract) | binary_id(=pseudolife-stdio::board_codex_recovery)")


def test_the_build_archives_only_the_selected_binaries_from_the_rust_workspace(tmp_path):
    archive = tmp_path / "stress-tests.tar.zst"
    argv = stress.archive_command(["pseudolife-stdio/board_retry_contract::x",
                                   "pseudolife-stdio/board_codex_recovery"], archive)
    # The Rust job's profile and lockfile: `cargo nextest` from rust/, so
    # rust-toolchain.toml pins the compiler, --locked, the test profile.
    assert argv[:4] == ["cargo", "nextest", "archive", "--locked"]
    assert argv[argv.index("--archive-file") + 1] == str(archive)
    assert [argv[i + 1] for i, a in enumerate(argv) if a == "-p"] == ["pseudolife-stdio"]
    assert [argv[i + 1] for i, a in enumerate(argv) if a == "--test"] == ["board_retry_contract",
                                                                          "board_codex_recovery"]
    assert argv[argv.index("-E") + 1] == stress.filterset(
        ["pseudolife-stdio/board_retry_contract::x", "pseudolife-stdio/board_codex_recovery"], binaries_only=True)
    assert "--release" not in argv and "--no-default-features" not in argv


@pytest.mark.parametrize("target", ["board_retry_contract", "lib::runtime::tests::launch", "test/lib"])
def test_archive_runs_cargo_in_the_rust_workspace(tmp_path, monkeypatch, target):
    calls = []
    monkeypatch.setattr(stress.subprocess, "run",
                        lambda argv, cwd: calls.append((argv, cwd)) or SimpleNamespace(returncode=0))
    archive = tmp_path / "a.tar.zst"
    assert stress.main(["archive", "--selection", f"cargo:pseudolife-stdio/{target}",
                        "--archive-file", str(archive)]) == 0
    assert calls[0][1] == "rust" and calls[0][0][:3] == ["cargo", "nextest", "archive"]


def test_no_default_features_apply_to_the_whole_archive(tmp_path, monkeypatch):
    names = ["pseudolife-stdio/board_without_delivery", "pseudolife-stdio/lib::case"]
    selection = " " + " ".join("cargo-no-default:" + name for name in names)
    assert stress.token_kind(selection.split()[0]) == "cargo"
    assert stress.parse(selection) == ("cargo", names)
    with pytest.raises(ValueError, match="separately"):
        stress.parse(selection + " cargo:pseudolife-stdio/lib")
    for suffix in ("", "/../bad", "/bin/lib"):
        with pytest.raises(ValueError, match="cargo-no-default:<package>/") as error:
            stress.parse("cargo-no-default:pseudolife-stdio" + suffix)
        assert "cargo:<package>/" not in str(error.value)
    calls = []
    monkeypatch.setattr(stress.subprocess, "run",
                        lambda argv, cwd: calls.append(argv) or SimpleNamespace(returncode=0))
    archive = tmp_path / "no-default.tar.zst"
    assert stress.main(["archive", "--selection", selection, "--archive-file", str(archive)]) == 0
    default = stress.archive_command(names, archive)
    assert calls == [default[:4] + ["--no-default-features"] + default[4:]]


def test_archive_refuses_a_selection_that_is_not_cargo(tmp_path, capsys):
    assert stress.main(["archive", "--selection", "tests/test_a.py", "--archive-file", str(tmp_path / "a")]) == 2
    assert "only cargo: selections" in capsys.readouterr().err


def test_a_cargo_iteration_runs_the_archive_as_the_rust_job_runs_nextest(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    archive = tmp_path / "stress-tests.tar.zst"
    names = ["pseudolife-stdio/board_retry_contract"]
    argv = stress.command("cargo", names, tmp_path / "bin", tmp_path / "scratch", archive)
    assert argv[:3] == ["cargo-nextest", "nextest", "run"]
    assert argv[argv.index("--archive-file") + 1] == str(archive)
    # Extracted where the build put its target dir, so the env!() paths the
    # tests compiled in (CARGO_BIN_EXE_pseudolife-stdio) still resolve.
    workspace = str((tmp_path / "rust").resolve())
    assert argv[argv.index("--workspace-remap") + 1] == workspace
    assert argv[argv.index("--extract-to") + 1] == workspace and "--extract-overwrite" in argv
    assert argv[argv.index("--profile") + 1] == "stress"
    # A retry would turn a flake into a pass.
    assert argv[argv.index("--retries") + 1] == "0" and "--no-fail-fast" in argv
    # The Rust job's `cargo nextest run -j 4`: nextest reads -j as test threads.
    assert argv[argv.index("--test-threads") + 1] == "4"
    assert argv[argv.index("-E") + 1] == stress.filterset(names)


def test_a_cargo_iteration_needs_its_archive(tmp_path):
    with pytest.raises(ValueError, match="--archive-file"):
        stress.command("cargo", ["pseudolife-stdio/board"], tmp_path, tmp_path, None)


def test_a_cargo_iteration_gets_the_rust_jobs_environment_not_the_parity_candidates(tmp_path):
    env = stress.environment("cargo", ["pseudolife-stdio/board"], tmp_path / "bin", tmp_path)
    # The Rust job binds the selected interpreter for the Python fixtures.
    assert env == {"PSEUDOLIFE_MCP_PYTHON": sys.executable}


def test_the_stress_nextest_profile_reports_every_skip_and_never_retries():
    import tomllib
    config = tomllib.loads((ROOT / "rust/.config/nextest.toml").read_text(encoding="utf-8"))
    profile = config["profile"]["stress"]
    assert profile["retries"] == 0 and profile["fail-fast"] is False
    assert profile["junit"] == {"path": "junit.xml", "report-skipped": "all"}
    # The stress profile inherits the default's slow-timeout, as it must.
    assert "slow-timeout" not in profile and "slow-timeout" in config["profile"]["default"]
    assert stress.cargo_junit(Path("rust")) == Path("rust/target/nextest/stress/junit.xml")


def nextest_junit(suites):
    """A nextest JUnit report: {binary id: [(test, child element or "")]}."""
    body = "".join(
        f'<testsuite name="{suite}" tests="{len(cases)}">'
        + "".join(f'<testcase name="{name}" classname="{suite}">{child}</testcase>' for name, child in cases)
        + "</testsuite>" for suite, cases in suites.items())
    return f'<?xml version="1.0"?><testsuites name="nextest-run">{body}</testsuites>'


FILTERED = '<skipped message="Skipped: test does not match the provided expression filters"/>'
IGNORED = '<skipped message="Skipped: test does not match the run-ignored option"/>'
RETRY = "board_retry_contract"


@pytest.mark.parametrize("names, suites, note", [
    (["pseudolife-stdio/board_retry_contract"],
     {f"pseudolife-stdio::{RETRY}": [("a", ""), ("m::b", "")]}, ""),
    # A named test: the rest of its binary is filtered out, which is not a skip of the selection.
    (["pseudolife-stdio/board_retry_contract::m::b"],
     {f"pseudolife-stdio::{RETRY}": [("a", FILTERED), ("c", IGNORED), ("m::b", "")]}, ""),
    (["pseudolife-stdio/board_retry_contract"],
     {f"pseudolife-stdio::{RETRY}": [("a", ""), ("c", IGNORED)]}, ""),
    (["pseudolife-stdio/board_retry_contract::c"],
     {f"pseudolife-stdio::{RETRY}": [("a", FILTERED), ("c", IGNORED)]}, "no test ran for pseudolife-stdio/board_retry_contract::c"),
    (["pseudolife-stdio/board_retry_contract"],
     {f"pseudolife-stdio::{RETRY}": [("a", '<failure message="x"/>')]}, "1 of 1 selected tests did not pass"),
    (["pseudolife-stdio/board_retry_contract"],
     {f"pseudolife-stdio::{RETRY}": [("a", '<flakyFailure message="x"/>')]}, "1 of 1 selected tests did not pass"),
    # A wrong binary or test name must not pass as "nothing failed".
    (["pseudolife-stdio/board_retry_contract", "pseudolife-stdio/board_codex_recovery"],
     {f"pseudolife-stdio::{RETRY}": [("a", "")]}, "no test ran for pseudolife-stdio/board_codex_recovery"),
    (["pseudolife-stdio/board_retry_contract::missing"],
     {f"pseudolife-stdio::{RETRY}": [("a", FILTERED)]}, "no test ran for pseudolife-stdio/board_retry_contract::missing"),
    (["pseudolife-stdio/board_retry_contract"], {}, "no test ran for pseudolife-stdio/board_retry_contract"),
])
def test_a_cargo_iteration_needs_every_selected_test_to_run_and_pass(tmp_path, names, suites, note):
    (tmp_path / "junit.xml").write_text(nextest_junit(suites), encoding="utf-8")
    found = stress.evidence("cargo", names, tmp_path)
    assert found.startswith(note) and bool(found) == bool(note), found


def test_a_whole_bin_and_one_of_its_tests_archive_the_bin_once(tmp_path):
    names = [DAEMON_BIN, f"{DAEMON_BIN}::{SHUTDOWN}"]
    assert stress.parse(" ".join(f"cargo:{n}" for n in names)) == ("cargo", names)
    assert stress.cargo_item(DAEMON_BIN) == ("pseudolife-daemon", "bin/pseudolife-daemon", None)
    argv = stress.archive_command(names, tmp_path / "a.tar.zst")
    assert [argv[i + 1] for i, a in enumerate(argv) if a == "--bin"] == ["pseudolife-daemon"]
    assert "--test" not in argv
    assert stress.filterset(names) == ("(binary_id(=pseudolife-daemon::bin/pseudolife-daemon))"
                                       " | (binary_id(=pseudolife-daemon::bin/pseudolife-daemon)"
                                       f" & test(={SHUTDOWN}))")


def test_a_bin_items_evidence_reads_its_binary_id_suite(tmp_path):
    suite = "pseudolife-daemon::bin/pseudolife-daemon"
    (tmp_path / "junit.xml").write_text(nextest_junit({suite: [("other", FILTERED), (SHUTDOWN, "")]}),
                                        encoding="utf-8")
    assert stress.evidence("cargo", [f"{DAEMON_BIN}::{SHUTDOWN}"], tmp_path) == ""
    # The integration-test binary of the same name is not the bin target's.
    (tmp_path / "junit.xml").write_text(nextest_junit({"pseudolife-daemon::pseudolife-daemon": [(SHUTDOWN, "")]}),
                                        encoding="utf-8")
    assert stress.evidence("cargo", [f"{DAEMON_BIN}::{SHUTDOWN}"], tmp_path).startswith("no test ran for")


@pytest.mark.parametrize("target, suite", [("lib", "pseudolife-stdio"),
                                          ("test/lib", "pseudolife-stdio::lib")])
def test_library_and_integration_lib_evidence_use_distinct_suites(tmp_path, target, suite):
    other = "pseudolife-stdio::lib" if target == "lib" else "pseudolife-stdio"
    names = [f"pseudolife-stdio/{target}::runtime::tests::launch"]
    report = tmp_path / "junit.xml"
    report.write_text(nextest_junit({suite: [("unselected", FILTERED), ("runtime::tests::launch", "")],
                                    other: [("runtime::tests::launch", IGNORED)]}).replace(
                                        'name="runtime::tests::launch"',
                                        'name="runtime::tests::launch" time="1.250"'), encoding="utf-8")
    assert stress.evidence("cargo", names, tmp_path) == ""
    assert stress.cargo_times(names, report) == {f"{suite}::runtime::tests::launch": 1.25}
    report.write_text(nextest_junit({other: [("runtime::tests::launch", "")]}), encoding="utf-8")
    assert stress.evidence("cargo", names, tmp_path) == "no test ran for " + names[0]


@pytest.mark.parametrize("cases, note", [
    ([("a", ""), ("b", "")], ""),
    ([("a", ""), ("b", IGNORED)], ""),
    ([("a", IGNORED)], "no test ran for pseudolife-stdio/lib"),
    ([("a", '<failure message="x"/>')], "1 of 1 selected tests did not pass"),
    ([], "no test ran for pseudolife-stdio/lib"),
])
def test_whole_library_evidence_requires_every_selected_test(tmp_path, cases, note):
    (tmp_path / "junit.xml").write_text(nextest_junit({"pseudolife-stdio": cases}), encoding="utf-8")
    assert stress.evidence("cargo", ["pseudolife-stdio/lib"], tmp_path) == note


@pytest.mark.parametrize("child", [
    '<skipped message="runtime dependency unavailable"/>',
    '<skipped message="test does not match the run-ignored option"/>',
    '<skipped/>',
    FILTERED,
    IGNORED + '<failure message="failed before exclusion"/>',
])
def test_runtime_or_unrecognized_skips_still_fail_a_whole_binary(tmp_path, child):
    (tmp_path / "junit.xml").write_text(nextest_junit({
        f"pseudolife-stdio::{RETRY}": [("passed", ""), ("skipped", child)],
    }), encoding="utf-8")
    assert stress.evidence("cargo", [f"pseudolife-stdio/{RETRY}"], tmp_path) == (
        "1 of 2 selected tests skipped; a skip is not evidence")


def test_default_ignored_tests_do_not_appear_as_executed_timings(tmp_path):
    report = tmp_path / "junit.xml"
    report.write_text(nextest_junit({f"pseudolife-stdio::{RETRY}": [
        ("passed", ""), ("ignored", IGNORED),
    ]}), encoding="utf-8")
    assert stress.cargo_times([f"pseudolife-stdio/{RETRY}"], report) == {
        f"pseudolife-stdio::{RETRY}::passed": 0.0,
    }


def test_a_cargo_iteration_without_a_junit_report_is_no_evidence(tmp_path):
    assert stress.evidence("cargo", ["pseudolife-stdio/board"], tmp_path) == "no JUnit report from nextest"


def built_here(tmp_path, workspace=None):
    """An archive path whose workspace record names this checkout (or another)."""
    archive = tmp_path / "a.tar.zst"
    Path(str(archive) + ".workspace").write_text(workspace or str((tmp_path / "rust").resolve()), encoding="utf-8")
    return archive


def cargo_run(out, archive, target=RETRY):
    return stress.main(["run", "--selection", f"cargo:pseudolife-stdio/{target}", "--iteration", "1",
                        "--candidates", "rust/target/release", "--archive-file", str(archive), "--out", str(out)])


@pytest.mark.parametrize("target, suite", [(RETRY, f"pseudolife-stdio::{RETRY}"),
                                          ("lib::a", "pseudolife-stdio"),
                                          ("test/lib::a", "pseudolife-stdio::lib")])
def test_a_cargo_run_keeps_this_iterations_junit_report(tmp_path, monkeypatch, target, suite):
    # The report lands under the remapped workspace's target dir; a stale one
    # from an earlier run must never count, and the row keeps a copy.
    monkeypatch.chdir(tmp_path)
    junit = stress.cargo_junit(Path("rust"))
    junit.parent.mkdir(parents=True)
    junit.write_text(nextest_junit({suite: [("stale", "")]}), encoding="utf-8")

    def fresh(argv, env):
        assert not junit.exists(), "a stale report survived into the run"
        junit.write_text(nextest_junit({suite: [("a", "")]}).replace(
            'name="a"', 'name="a" time="1.250"'), encoding="utf-8")
        return SimpleNamespace(returncode=0)
    monkeypatch.setattr(stress.subprocess, "run", fresh)
    out = tmp_path / "stress" / "stress-row-1.json"
    assert cargo_run(out, built_here(tmp_path), target) == 0
    assert 'name="a"' in (out.parent / "junit.xml").read_text(encoding="utf-8")
    row = json.loads(out.read_text(encoding="utf-8"))
    # Each selected test's time, so a test that returned at once (an
    # env-gated child helper) shows as 0 s rather than hiding in "pass".
    assert row["outcome"] == "pass" and row["tests"] == {f"{suite}::a": 1.25}


def test_a_cargo_run_that_left_no_report_fails(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(stress.subprocess, "run", lambda argv, env: SimpleNamespace(returncode=0))
    out = tmp_path / "stress" / "stress-row-1.json"
    assert cargo_run(out, built_here(tmp_path)) == 1
    assert json.loads(out.read_text(encoding="utf-8"))["note"] == "no JUnit report from nextest"


@pytest.mark.parametrize("workspace", ["D:\\a\\other\\other\\rust", None])
def test_a_cargo_run_refuses_an_archive_built_in_another_checkout_path(tmp_path, monkeypatch, workspace):
    # The tests compiled in env!() paths under the build job's checkout; on a
    # runner whose path differs they would fail to spawn and read as flakes
    # (reviewer, 2026-10-23). A missing record is refused too.
    monkeypatch.chdir(tmp_path)
    archive = built_here(tmp_path, workspace) if workspace else tmp_path / "a.tar.zst"
    calls = []
    monkeypatch.setattr(stress.subprocess, "run", lambda argv, env: calls.append(argv))
    out = tmp_path / "stress" / "stress-row-1.json"
    assert cargo_run(out, archive) == 1
    assert not calls
    row = json.loads(out.read_text(encoding="utf-8"))
    assert row["outcome"] == "fail" and "checkout path" in row["note"]


def test_archive_records_the_checkout_path_it_was_built_in(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(stress.subprocess, "run", lambda argv, cwd: SimpleNamespace(returncode=0))
    archive = tmp_path / "out" / "a.tar.zst"
    archive.parent.mkdir()
    assert stress.main(["archive", "--selection", f"cargo:pseudolife-stdio/{RETRY}",
                        "--archive-file", str(archive)]) == 0
    assert Path(str(archive) + ".workspace").read_text(encoding="utf-8") == str((tmp_path / "rust").resolve())


def test_a_failed_archive_build_records_nothing(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(stress.subprocess, "run", lambda argv, cwd: SimpleNamespace(returncode=101))
    archive = tmp_path / "a.tar.zst"
    assert stress.main(["archive", "--selection", f"cargo:pseudolife-stdio/{RETRY}",
                        "--archive-file", str(archive)]) == 101
    assert not Path(str(archive) + ".workspace").exists()


# nextest 0.9.146's report-skipped = "all" JUnit, verbatim from a toy
# workspace run (2026-10-23): one named test of probe_one, all of probe_two.
NEXTEST_0_9_146 = """<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="nextest-run" tests="5" skipped="3" failures="0" errors="0" uuid="ed590db6-d378-40b9-bb1e-358db7a7b697" timestamp="2026-10-23T19:46:47.034+11:00" time="0.018">
    <testsuite name="app-x::probe_one" tests="4" skipped="3" errors="0" failures="0">
        <testcase name="ignored" classname="app-x::probe_one" time="0.000">
            <skipped message="Skipped: test does not match the run-ignored option"/>
        </testcase>
        <testcase name="plain" classname="app-x::probe_one" time="0.000">
            <skipped message="Skipped: test does not match the provided expression filters"/>
        </testcase>
        <testcase name="uses_bin" classname="app-x::probe_one" time="0.000">
            <skipped message="Skipped: test does not match the provided expression filters"/>
        </testcase>
        <testcase name="inner::nested" classname="app-x::probe_one" timestamp="2026-10-23T19:46:47.035+11:00" time="0.012"/>
    </testsuite>
    <testsuite name="app-x::probe_two" tests="1" skipped="0" errors="0" failures="0">
        <testcase name="other" classname="app-x::probe_two" timestamp="2026-10-23T19:46:47.035+11:00" time="0.018"/>
    </testsuite>
</testsuites>
"""


@pytest.mark.parametrize("names, note", [
    (["app-x/probe_one::inner::nested", "app-x/probe_two"], ""),
    # Whole probe_one: the two expression-filtered tests were requested but did not run.
    (["app-x/probe_one"], "2 of 3 selected tests skipped"),
    (["app-x/probe_one::ignored"], "no test ran for app-x/probe_one::ignored"),
])
def test_cargo_evidence_reads_a_real_nextest_report(tmp_path, names, note):
    (tmp_path / "junit.xml").write_text(NEXTEST_0_9_146, encoding="utf-8")
    found = stress.evidence("cargo", names, tmp_path)
    assert found.startswith(note) and bool(found) == bool(note), found


@pytest.mark.parametrize("child, ok", [
    ("<system-out>log</system-out><system-err>log</system-err>", True),
    ('<error message="x"/>', False),
    ('<rerunFailure message="x"/>', False),
])
def test_captured_output_is_not_a_failure_but_an_error_is(tmp_path, child, ok):
    (tmp_path / "junit.xml").write_text(nextest_junit({f"pseudolife-stdio::{RETRY}": [("a", child)]}),
                                        encoding="utf-8")
    assert (stress.evidence("cargo", [f"pseudolife-stdio/{RETRY}"], tmp_path) == "") == ok


@pytest.mark.parametrize("value, ok", [("1", True), ("20", True), ("50", True), ("0", False), ("51", False)])
def test_iterations_are_bounded(value, ok):
    if ok:
        assert stress.iterations(value) == int(value)
    else:
        with pytest.raises(ValueError, match="choose 1 to 50"):
            stress.iterations(value)


def test_each_kind_runs_the_existing_harness(tmp_path):
    candidates = tmp_path / "bin"
    tests = stress.command("pytest", ["tests/test_a.py"], candidates, tmp_path)
    assert tests[1:4] == ["-m", "pytest", "tests/test_a.py"] and "-ra" in tests and "--junitxml" in tests


def test_pytest_selections_get_the_parity_steps_candidates(tmp_path):
    env = stress.environment("pytest", ["rust/daemon/harness/test_static.py"], tmp_path / "bin", tmp_path)
    for name, binary in (("PL_STATIC_DEFAULT_BIN", "pseudolife-daemon-static"),
                         ("PL_SECURITY_DEFAULT_BIN", "pseudolife-daemon-static"),
                         ("PL_SECURITY_RELEASE_MUTANTS_BIN", "pseudolife-daemon"),
                         ("PL_DREAM_CONTRACT_BINARY", "dream-contract"),
                         ("PSEUDOLIFE_SENT_YAML_BIN", "pseudolife-stdio"),
                         ("PSEUDOLIFE_RUST_BINARY", "pseudolife-stdio")):
        assert Path(env[name]).stem == binary and Path(env[name]).parent == tmp_path / "bin", name
    assert env["PSEUDOLIFE_BACKUP_NATIVE_REQUIRED"] == "1"
    # The eval shard's episode executable nodes skip without it (batch #868
    # review): a JSON list holding the absolute stdio candidate path.
    episode = json.loads(env["PSEUDOLIFE_PORT_EPISODE_JSON"])
    assert len(episode) == 1 and Path(episode[0]).is_absolute()
    assert Path(episode[0]).stem == "pseudolife-stdio"


def test_the_episode_candidate_is_absolute_from_a_relative_candidates_dir(tmp_path, monkeypatch):
    # The workflow passes rust/target/release; the tests resolve it from
    # their own working directory, so the path must not stay relative.
    monkeypatch.chdir(tmp_path)
    env = stress.environment("pytest", ["rust/cli_harness/test_cli_harness.py"],
                             Path("rust/target/release"), tmp_path)
    assert json.loads(env["PSEUDOLIFE_PORT_EPISODE_JSON"]) == [
        str((tmp_path / "rust/target/release" / Path(env["PSEUDOLIFE_RUST_BINARY"]).name).resolve())]


def test_a_pytest_selection_gets_the_native_client_its_tests_ask_for(tmp_path, monkeypatch):
    """The tests under tests/ that need a built client read these two names
    (tests/native_client_stub.py), as ci.yml sets them. Without them they
    skip, and a skip is no evidence: a loop over them could never pass."""
    monkeypatch.chdir(tmp_path)
    env = stress.environment("pytest", ["tests/test_a.py"], Path("rust/target/release"), tmp_path)
    client = Path(env["PSEUDOLIFE_NATIVE_TEST_BINARY"])
    assert client == (tmp_path / env["PSEUDOLIFE_RUST_BINARY"]).resolve()
    assert env["PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED"] == "1"
    assert "pseudolife-stdio" in stress.needed_binaries("pytest", ["tests/test_a.py"])


JUNIT = '<?xml version="1.0"?><testsuites><testsuite name="pytest" errors="0" failures="0" skipped="{skipped}" tests="{tests}"></testsuite></testsuites>'


@pytest.mark.parametrize("tests, skipped, note", [
    (2, 0, ""),
    # Any skip, not only all of them: a skipped live test beside passing unit
    # tests would pass 20 of 20 without its timing-sensitive part (reviewer).
    (2, 1, "1 of 2 selected tests skipped"),
    (2, 2, "2 of 2 selected tests skipped"),
    (0, 0, "no selected test was collected"),
])
def test_a_pytest_iteration_needs_every_selected_test_to_run(tmp_path, tests, skipped, note):
    (tmp_path / "junit.xml").write_text(JUNIT.format(tests=tests, skipped=skipped), encoding="utf-8")
    assert stress.evidence("pytest", ["tests/test_a.py"], tmp_path).startswith(note)
    assert bool(stress.evidence("pytest", ["tests/test_a.py"], tmp_path)) == bool(note)


def test_a_missing_junit_report_is_no_evidence(tmp_path):
    assert stress.evidence("pytest", ["tests/test_a.py"], tmp_path) == "no selected test was collected"


def test_an_all_skipped_pytest_iteration_fails(tmp_path, monkeypatch):
    # pytest exits 0 when every selected test skips; that is no evidence
    # (Codex review of e56fe0f6: test_fork.py on Windows, 2 skipped, "pass").
    out = tmp_path / "stress" / "stress-row-1.json"

    def skipped(argv, env):
        Path(argv[argv.index("--junitxml") + 1]).write_text(JUNIT.format(tests=2, skipped=2), encoding="utf-8")
        return SimpleNamespace(returncode=0)
    monkeypatch.setattr(stress.subprocess, "run", skipped)
    assert stress.main(["run", "--selection", "rust/cli_harness/test_fork.py", "--iteration", "1",
                        "--candidates", candidates(tmp_path), "--out", str(out)]) == 1
    row = json.loads(out.read_text(encoding="utf-8"))
    assert row["outcome"] == "fail" and "skipped" in row["note"]


@pytest.mark.parametrize("selection, kind", [("tests/test_a.py::test_x", "pytest"),
                                             ("cargo:pseudolife-stdio/board", "cargo")])
def test_plan_lists_the_iterations_and_the_kind(tmp_path, selection, kind):
    output = tmp_path / "out"
    assert stress.main(["plan", "--os", "windows-latest", "--selection", selection, "--iterations", "3", "--github-output", str(output)]) == 0
    # Only a cargo selection with a database profile says postgres=true; the
    # other kinds always get PostgreSQL (the workflow's step condition).
    builds = PLAN_NONE if kind == "cargo" else PLAN_BOTH
    assert output.read_text(encoding="utf-8") == f"iterations=[1, 2, 3]\nkind={kind}\npostgres=false\n{builds}"


@pytest.mark.parametrize("selection, count", [("-k x", "20"), ("row:hook", "20"),
                                              ("tests/test_a.py", "0")])
def test_plan_refuses_before_starting_anything(tmp_path, capsys, selection, count):
    output = tmp_path / "out"
    assert stress.main(["plan", "--os", "windows-latest", "--selection", selection, "--iterations", count,
                        "--github-output", str(output)]) == 2
    assert not output.exists()
    assert "nothing was started" in capsys.readouterr().err


@pytest.mark.parametrize("code, outcome", [(0, "pass"), (1, "fail"), (5, "fail")])
def test_run_writes_its_row_whatever_the_outcome(tmp_path, monkeypatch, code, outcome):
    calls = []

    def fake(argv, env):
        calls.append((argv, env))
        Path(argv[argv.index("--junitxml") + 1]).write_text(
            '<testsuites><testsuite tests="2" skipped="0"></testsuite></testsuites>', encoding="utf-8")
        return SimpleNamespace(returncode=code)
    monkeypatch.setattr(stress.subprocess, "run", fake)
    monkeypatch.setenv("ImageOS", "win25")
    monkeypatch.setenv("ImageVersion", "20261012.1.0")
    monkeypatch.setenv("GITHUB_RUN_ATTEMPT", "2")
    out = tmp_path / "stress" / "stress-row-4.json"
    assert stress.main(["run", "--selection", "tests/test_a.py::test_x", "--iteration", "4",
                        "--candidates", candidates(tmp_path / "bin"), "--out", str(out)]) == code
    row = json.loads(out.read_text(encoding="utf-8"))
    assert row["iteration"] == 4 and row["outcome"] == outcome and row["exit_code"] == code
    assert row["attempt"] == 2
    assert row["runner"]["image"] == "win25 20261012.1.0" and row["seconds"] >= 0
    assert calls[0][1]["PSEUDOLIFE_RUST_BINARY"].startswith(str(tmp_path / "bin"))


def test_run_writes_a_failed_row_when_the_command_cannot_start(tmp_path, monkeypatch):
    def missing(argv, env):
        raise FileNotFoundError(argv[0])
    monkeypatch.setattr(stress.subprocess, "run", missing)
    out = tmp_path / "stress-row-1.json"
    with pytest.raises(FileNotFoundError):
        stress.main(["run", "--selection", "tests/test_a.py", "--iteration", "1",
                     "--candidates", candidates(tmp_path), "--out", str(out)])
    assert json.loads(out.read_text(encoding="utf-8"))["outcome"] == "fail"


def write_row(directory, iteration, outcome, attempt=1):
    path = directory / f"stress-row-{iteration}" / f"stress-row-{iteration}.json"
    path.parent.mkdir(parents=True)
    path.write_text(json.dumps({"iteration": iteration, "attempt": attempt, "outcome": outcome,
                                "exit_code": 0 if outcome == "pass" else 1,
                                "seconds": 12.5, "runner": {"image": "win25 1", "cpus": 4}}), encoding="utf-8")


@pytest.mark.parametrize("outcomes, attempts, accepted", [
    (["pass", "pass", "pass"], [1, 1, 1], True),
    (["pass", "fail", "pass"], [1, 1, 1], False),
    (["pass", None, "pass"], [1, 1, 1], False),  # an iteration that never wrote its row
    # "Re-run all jobs": one fresh attempt throughout, still evidence.
    (["pass", "pass", "pass"], [2, 2, 2], True),
    # "Re-run failed jobs": a retry replaced iteration 2's failure (reviewer).
    (["pass", "pass", "pass"], [1, 2, 1], False),
])
def test_the_report_has_one_row_per_iteration_and_passes_only_when_all_pass_at_once(
        tmp_path, outcomes, attempts, accepted):
    rows = tmp_path / "rows"
    rows.mkdir()
    for index, (outcome, attempt) in enumerate(zip(outcomes, attempts), 1):
        if outcome:
            write_row(rows, index, outcome, attempt)
    out, summary = tmp_path / "stress-report.json", tmp_path / "summary.md"
    code = stress.main(["report", "--selection", "tests/test_a.py", "--iterations", "3", "--os", "windows-latest",
                        "--rows", str(rows), "--out", str(out), "--summary", str(summary)])
    assert (code == 0) == accepted
    report = json.loads(out.read_text(encoding="utf-8"))
    assert report["clean"] == accepted
    assert [row["iteration"] for row in report["rows"]] == [1, 2, 3]
    assert [row["outcome"] for row in report["rows"]] == [o or "no result" for o in outcomes]
    assert report["passed"] == outcomes.count("pass")
    text = summary.read_text(encoding="utf-8")
    assert f"{outcomes.count('pass')} of 3 iterations passed." in text
    assert ("Not clean" in text) == (len(set(attempts)) > 1)


def test_dispatch_inputs():
    inputs = raw_workflow().get("on", raw_workflow().get(True))["workflow_dispatch"]["inputs"]
    # The wait-mail capture and body-evidence modes left with the Python
    # freeze (14 November 2026).
    assert inputs["mode"]["options"] == ["ci", "stress"]
    assert inputs["selection"]["type"] == "string"
    assert inputs["iterations"] == {**inputs["iterations"], "type": "number", "default": 10}
    assert inputs["os"]["options"] == ["windows-latest", "ubuntu-latest"]
    assert inputs["os"]["default"] == "windows-latest"


def test_stress_jobs_run_only_in_stress_mode_and_build_only_what_the_plan_names():
    jobs = raw_workflow()["jobs"]
    plan, loop, report = jobs["stress-plan"], jobs["stress"], jobs["stress-report"]
    assert plan["if"] == "github.event_name == 'workflow_dispatch' && inputs.mode == 'stress'"
    assert plan["outputs"] == {"iterations": "${{ steps.plan.outputs.iterations }}",
                               "kind": "${{ steps.plan.outputs.kind }}",
                               "postgres": "${{ steps.plan.outputs.postgres }}",
                               "candidate": "${{ steps.plan.outputs.candidate }}",
                               "candidate_harness": "${{ steps.plan.outputs.candidate_harness }}"}
    # The plan reads the loop's OS (each replay needs a golden for it).
    planned = step_named(plan, "Check the selection and list the iterations")
    assert planned["env"]["STRESS_OS"] == "${{ inputs.os }}" and '--os "$STRESS_OS"' in planned["run"]
    assert loop["needs"] == ["stress-plan", "stress-candidate", "stress-candidate-harness", "stress-build"]
    # A build gates the loop only when the plan asked for it, so a cargo
    # loop waits for no candidate and a replay for only its own.
    assert loop["if"] == ("${{ !cancelled() && needs.stress-plan.result == 'success' "
                          "&& (needs.stress-plan.outputs.candidate != 'true' || needs.stress-candidate.result == 'success') "
                          "&& (needs.stress-plan.outputs.candidate_harness != 'true' "
                          "|| needs.stress-candidate-harness.result == 'success') "
                          "&& (needs.stress-plan.outputs.kind != 'cargo' || needs.stress-build.result == 'success') }}")
    assert loop["strategy"] == {"fail-fast": False, "max-parallel": 10,
                                "matrix": {"iteration": "${{ fromJSON(needs.stress-plan.outputs.iterations) }}"}}
    assert loop["runs-on"] == "${{ inputs.os }}"
    assert loop["name"] == "Stress / ${{ inputs.os }} / ${{ matrix.iteration }}"
    download = step_named(loop, "Download candidate")
    assert download["if"] == "needs.stress-plan.outputs.candidate == 'true'"
    assert download["with"] == {"name": "rust-shim-${{ runner.os }}", "path": "rust/target/release"}
    harness = step_named(loop, "Download harness candidate")
    assert harness["if"] == "needs.stress-plan.outputs.candidate_harness == 'true'"
    assert harness["with"] == {"name": "rust-shim-harness-${{ runner.os }}", "path": "rust/target/release"}
    # chmod of an empty glob would fail a cargo loop on Linux.
    permission = step_named(loop, "Restore executable permission")
    assert permission["if"] == ("runner.os == 'Linux' && (needs.stress-plan.outputs.candidate == 'true' "
                                "|| needs.stress-plan.outputs.candidate_harness == 'true')")
    # An iteration never compiles: a cargo selection runs stress-build's archive.
    for step in loop["steps"]:
        assert not re.search(r"\bcargo (build|test|nextest (archive|run))\b|\bcargo \+", step.get("run", "")), \
            step.get("name")
    # No step binds a Python oracle (the live selections that needed one
    # were retired with it).
    assert not [step for step in loop["steps"] if "oracle_selection" in step.get("run", "")]
    # test_login's container cases need the image the W1-C connection shard
    # builds on Linux (batch #868 review); hosted Windows runs Windows
    # containers only, so the row skips them there.
    image = next(step for step in loop["steps"] if step.get("name") == "Build the test_login container image")
    w1c = next(step for step in raw_workflow()["jobs"]["parity-checks"]["steps"]
               if step.get("name") == "Build the test_login container image")
    assert image["run"] == w1c["run"] == "docker build -t pseudolife-pg:18 -f ops/Dockerfile.pg ops"
    assert image["if"] == "runner.os == 'Linux' && contains(env.STRESS_SELECTION, 'test_login')"
    assert image["timeout-minutes"] == w1c["timeout-minutes"]
    names = [step.get("name") for step in loop["steps"]]
    assert names.index(image["name"]) < names.index("Run the selection once")
    assert report["needs"] == ["stress-plan", "stress"]
    assert report["if"] == "${{ always() && needs.stress-plan.result == 'success' }}"
    upload = next(step for step in report["steps"] if step.get("name") == "Retain the stress report")
    assert upload["if"] == "always()" and upload["with"]["path"] == "stress-report.json"
    # Scope still runs for a stress loop; the ordinary candidate builds do not.
    assert CI_OR_STRESS in jobs["scope"]["if"]
    for name in ("candidate", "candidate-harness"):
        assert CI_ONLY in jobs[name]["if"] and "'stress'" not in jobs[name]["if"], name


@pytest.mark.parametrize("build, ordinary, output", [("stress-candidate", "candidate", "candidate"),
                                                     ("stress-candidate-harness", "candidate-harness",
                                                      "candidate_harness")])
def test_a_stress_candidate_build_is_the_ordinary_build_on_the_loops_os_only(build, ordinary, output):
    jobs = raw_workflow()["jobs"]
    job, base = jobs[build], jobs[ordinary]
    assert job["needs"] == "stress-plan"
    assert job["if"] == (f"${{{{ !cancelled() && needs.stress-plan.result == 'success' "
                         f"&& needs.stress-plan.outputs.{output} == 'true' }}}}")
    assert job["runs-on"] == "${{ inputs.os }}" and "strategy" not in job
    assert job["timeout-minutes"] == base["timeout-minutes"] and job["defaults"] == base["defaults"]
    # The same steps, so the loop runs the binaries the parity shards run,
    # except that it restores the ordinary build's cache and never saves one
    # (two jobs saving one key race; ci_budget.py refuses it), and it skips
    # the Windows DLL-import guard: the ordinary candidate runs it on every
    # tree, and the batch controller classifies only master's guard sites.
    guard = "Check Windows release client DLL imports"
    steps = [dict(step) for step in job["steps"]]
    assert guard not in [step.get("name") for step in steps]
    cache = next(step for step in steps if uses_action(step, "Swatinem/rust-cache"))
    assert cache["with"].pop("save-if") is False
    ordinary_steps = [dict(step) for step in base["steps"] if step.get("name") != guard]
    base_cache = next(step for step in ordinary_steps if uses_action(step, "Swatinem/rust-cache"))
    base_cache["with"] = {key: value for key, value in base_cache["with"].items() if key != "save-if"}
    assert steps == ordinary_steps
    # The upload names the artifact stress.BUILD_ARTIFACTS gives as the fix.
    upload = next(step for step in base["steps"] if uses_action(step, "actions/upload-artifact"))
    assert upload["with"]["name"] == stress.BUILD_ARTIFACTS[ordinary].replace("<OS>", "${{ runner.os }}")
    for binary in stress.BUILDS[ordinary]:
        assert f"rust/target/release/{binary}" in upload["with"]["path"].splitlines(), binary


def step_named(job, name):
    return next(step for step in job["steps"] if step.get("name") == name)


def test_a_cargo_loop_builds_its_test_binaries_once_as_the_rust_job_does():
    jobs = raw_workflow()["jobs"]
    build, rust = jobs["stress-build"], jobs["rust"]
    assert build["needs"] == "stress-plan"
    assert build["if"] == ("${{ !cancelled() && needs.stress-plan.result == 'success' "
                           "&& needs.stress-plan.outputs.kind == 'cargo' }}")
    # Same OS as the iterations: the archive's env!() paths are this job's.
    assert build["runs-on"] == "${{ inputs.os }}" and build["env"] == {"STRESS_SELECTION": "${{ inputs.selection }}"}
    toolchain = next(step for step in build["steps"] if step.get("uses", "").startswith("dtolnay/rust-toolchain"))
    rust_toolchain = next(step for step in rust["steps"] if step.get("uses", "").startswith("dtolnay/rust-toolchain"))
    assert toolchain["with"]["toolchain"] == rust_toolchain["with"]["toolchain"]
    for name in ("Keep only the pinned Rust toolchain", "Install pinned nextest in the runner temporary directory"):
        # Nextest must be the same version where the archive is built and run.
        assert step_named(build, name)["run"] == step_named(rust, name)["run"], name
    cache = next(step for step in build["steps"] if uses_action(step, "Swatinem/rust-cache"))
    assert cache["with"] == {"prefix-key": "v0-rust-${{ steps.cache_week.outputs.week }}", "workspaces": "rust",
                             "shared-key": "stress-tests", "cache-on-failure": True}
    archive = step_named(build, "Build the selected test binaries into a nextest archive")
    assert "rust/ci/stress.py archive --selection $env:STRESS_SELECTION" in archive["run"]
    assert "stress-tests.tar.zst" in archive["run"]
    upload = next(step for step in build["steps"] if uses_action(step, "actions/upload-artifact"))
    # The archive and the checkout path it was built in, which every
    # iteration checks before running it.
    assert upload["with"] == {"name": "stress-tests-${{ runner.os }}",
                              "path": "${{ runner.temp }}/stress-tests.tar.zst\n"
                                      "${{ runner.temp }}/stress-tests.tar.zst.workspace\n",
                              "if-no-files-found": "error"}


def test_a_cargo_iteration_gets_the_rust_jobs_setup_and_not_the_parity_lanes():
    loop = raw_workflow()["jobs"]["stress"]
    assert loop["env"] == {"STRESS_SELECTION": "${{ inputs.selection }}",
                           "STRESS_KIND": "${{ needs.stress-plan.outputs.kind }}"}
    # The Rust job runs nextest with no PostgreSQL and only the Python SDK
    # fixture dependency; a cargo iteration matches it, except a selection
    # with a database profile (stress.CARGO_DATABASE_PROFILES).
    for name in ("Install checkout and test dependencies", "Prepare disposable PostgreSQL"):
        assert step_named(loop, name)["if"] == CARGO_POSTGRES, name
    rust = raw_workflow()["jobs"]["rust"]
    fixture = step_named(loop, "Install the Python SDK fixture dependency")
    assert fixture["if"] == "env.STRESS_KIND == 'cargo'"
    assert fixture["run"] == step_named(rust, "Install the Python SDK fixture dependency")["run"]
    nextest = step_named(loop, "Install pinned nextest in the runner temporary directory")
    assert nextest["if"] == "env.STRESS_KIND == 'cargo'"
    assert nextest["run"] == step_named(rust, "Install pinned nextest in the runner temporary directory")["run"]
    archive = next(step for step in loop["steps"] if uses_action(step, "actions/download-artifact")
                   and step["with"]["name"].startswith("stress-tests-"))
    assert archive["if"] == "env.STRESS_KIND == 'cargo'"
    assert archive["with"] == {"name": "stress-tests-${{ runner.os }}", "path": "${{ runner.temp }}/stress-tests"}
    names = [step.get("name") for step in loop["steps"]]
    run = step_named(loop, "Run the selection once")
    assert "--archive-file (Join-Path $env:RUNNER_TEMP 'stress-tests/stress-tests.tar.zst')" in run["run"]
    for step in (fixture, nextest, archive):
        assert names.index(step.get("name")) < names.index("Run the selection once")


def test_the_selection_input_lists_every_kind():
    description = raw_workflow().get("on", raw_workflow().get(True))["workflow_dispatch"]["inputs"]["selection"][
        "description"]
    for kind in (stress.CARGO_FORM, stress.GOLDEN_ROW_FORM, stress.GOLDEN_SCENARIO_FORM, "pytest node ids"):
        assert kind in description, kind
    # The retired live kinds are named nowhere but as part of their replays.
    assert not re.search(r"(?<!golden-)\b(row|scenario):", description)


def test_a_stress_loop_runs_no_ordinary_ci_job():
    jobs = raw_workflow()["jobs"]
    for name in ("rust", "daemon-image", "parity-checks", "parity"):
        assert CI_ONLY in jobs[name]["if"] and "wait-mail" not in jobs[name]["if"], name
    for name in ("parity-selfhosted",):
        assert "inputs.mode == 'ci'" in jobs[name]["if"] and "pull_request" not in jobs[name]["if"], name


def test_inputs_reach_scripts_only_through_env():
    # A dispatcher-supplied string inlined into a script would run as code.
    jobs = raw_workflow()["jobs"]
    for name, job in jobs.items():
        for step in job.get("steps", []):
            assert not re.search(r"\$\{\{\s*inputs\.", step.get("run", "")), (name, step.get("name"))


def test_stress_loops_get_a_concurrency_group_per_run():
    from test_workflow import concurrency_group
    first = concurrency_group("workflow_dispatch", mode="stress", run_id="7")
    assert first != concurrency_group("workflow_dispatch", mode="stress", run_id="8")
    assert first not in (concurrency_group("workflow_dispatch", mode="ci"), concurrency_group("push"),
                         concurrency_group("schedule"))


# Several rows or several scenarios in one dispatch: each runs as its own
# harness process, as a one-item selection would, in every iteration.


def run_row(tmp_path, selection):
    out = tmp_path / "stress" / "stress-row-1.json"
    code = stress.main(["run", "--selection", selection, "--iteration", "1",
                        "--candidates", candidates(tmp_path / "bin"), "--out", str(out)])
    return code, json.loads(out.read_text(encoding="utf-8"))


# Ids without spaces: a stress dispatch names pytest nodes space-separated.
@pytest.mark.parametrize("selection", ["tests/test_a.py"])
def test_the_row_is_replaced_atomically(tmp_path, monkeypatch, selection):
    # A kill mid-write must not leave a torn row: the row is written to a
    # temporary file beside it, then moved over it (review of 68e97311).
    replaced = []
    real = stress.os.replace

    def replace(source, target):
        replaced.append((Path(source), Path(target)))
        return real(source, target)
    monkeypatch.setattr(stress.os, "replace", replace)
    def pytest_run(argv, env):
        Path(argv[argv.index("--junitxml") + 1]).write_text(
            '<testsuites><testsuite tests="1" skipped="0"></testsuite></testsuites>', encoding="utf-8")
        return SimpleNamespace(returncode=0)
    monkeypatch.setattr(stress.subprocess, "run", pytest_run)
    code, row = run_row(tmp_path, selection)
    out = tmp_path / "stress" / "stress-row-1.json"
    assert code == 0 and replaced and all(target == out and source.parent == out.parent and source != out
                                          for source, target in replaced)
    assert out.is_file() and not list(out.parent.rglob("*.tmp"))


@pytest.mark.parametrize("content, reason", [
    ('{"iteration": 2, "attempt": 1, "outc', "unreadable"),  # torn mid-write
    ('{"iteration": 2, "attempt": 1}', "incomplete"),  # no outcome, runner or seconds
    ('[2]', "incomplete"),
    ('{"iteration": 2, "attempt": 1, "outcome": "pass", "exit_code": 0, "seconds": 1, "runner": {},'
     ' "items": [{"outcome": "pass"}]}', "incomplete"),  # an item without its name
])
def test_the_report_counts_an_unreadable_row_as_that_iterations_failure(tmp_path, content, reason):
    rows = tmp_path / "rows"
    rows.mkdir()
    write_row(rows, 1, "pass")
    write_row(rows, 3, "pass")
    broken = rows / "stress-row-2" / "stress-row-2.json"
    broken.parent.mkdir()
    broken.write_text(content, encoding="utf-8")
    out, summary = tmp_path / "stress-report.json", tmp_path / "summary.md"
    code = stress.main(["report", "--selection", "tests/test_a.py", "--iterations", "3", "--os", "windows-latest",
                        "--rows", str(rows), "--out", str(out), "--summary", str(summary)])
    assert code == 1
    report = json.loads(out.read_text(encoding="utf-8"))
    assert [row["outcome"] for row in report["rows"]] == ["pass", "fail", "pass"]
    assert report["passed"] == 2 and report["failed"] == 1
    second = report["rows"][1]
    assert second["iteration"] == 2 and reason in second["note"] and "stress-row-2.json" in second["note"]
    assert "stress-row-2.json" in summary.read_text(encoding="utf-8")


@pytest.mark.parametrize("selection", ["tests/test_a.py"])
def test_a_single_item_whose_evidence_check_raises_fails(tmp_path, monkeypatch, selection):
    monkeypatch.setattr(stress.subprocess, "run", lambda argv, env: SimpleNamespace(returncode=0))

    def broken(kind, names, scratch):
        raise RuntimeError("summary unreadable")
    monkeypatch.setattr(stress, "evidence", broken)
    code, row = run_row(tmp_path, selection)
    assert code == 1 and row["outcome"] == "fail" and row["exit_code"] == 1
    assert row["note"] == "RuntimeError: summary unreadable"


@pytest.mark.parametrize("selection", ["tests/test_a.py"])
def test_an_interrupt_before_evidence_is_judged_leaves_a_failed_row(tmp_path, monkeypatch, selection):
    # A job timeout or cancel (SIGINT) while evidence() runs: the harness
    # exited 0, but nothing was judged, so the row the always() upload
    # delivers must say fail, and the interrupt still ends the step
    # (review of 3280332b).
    monkeypatch.setattr(stress.subprocess, "run", lambda argv, env: SimpleNamespace(returncode=0))

    def interrupted(kind, names, scratch):
        raise KeyboardInterrupt
    monkeypatch.setattr(stress, "evidence", interrupted)
    out = tmp_path / "stress" / "stress-row-1.json"
    with pytest.raises(KeyboardInterrupt):
        stress.main(["run", "--selection", selection, "--iteration", "1",
                     "--candidates", candidates(tmp_path / "bin"), "--out", str(out)])
    row = json.loads(out.read_text(encoding="utf-8"))
    assert row["outcome"] == "fail" and row["note"] == "interrupted before evidence was judged"


@pytest.mark.parametrize("failing", ["write", "replace"])
def test_a_failed_row_write_leaves_no_temporary_file_and_keeps_the_previous_row(tmp_path, monkeypatch, failing):
    out = tmp_path / "stress-row-1.json"
    stress.write_row(out, {"iteration": 1, "outcome": "fail"})
    previous = out.read_text(encoding="utf-8")

    def boom(*args, **kwargs):
        raise PermissionError("denied")

    def torn(self, text, *args, **kwargs):
        # A disk-full write: part of the temporary file lands, then it fails.
        with open(self, "w", encoding="utf-8") as handle:
            handle.write(text[:5])
        raise PermissionError("no space left")
    if failing == "replace":
        monkeypatch.setattr(stress.os, "replace", boom)
    else:
        monkeypatch.setattr(stress.Path, "write_text", torn)
    with pytest.raises(PermissionError):
        stress.write_row(out, {"iteration": 1, "outcome": "pass"})
    assert out.read_text(encoding="utf-8") == previous
    assert sorted(path.name for path in tmp_path.iterdir()) == ["stress-row-1.json"]


def test_a_single_item_report_is_unchanged(tmp_path):
    rows = tmp_path / "rows"
    rows.mkdir()
    write_row(rows, 1, "pass")
    out, summary = tmp_path / "stress-report.json", tmp_path / "summary.md"
    assert stress.main(["report", "--selection", "tests/test_a.py", "--iterations", "1", "--os", "windows-latest",
                        "--rows", str(rows), "--out", str(out), "--summary", str(summary)]) == 0
    assert "items" not in json.loads(out.read_text(encoding="utf-8"))
    assert summary.read_text(encoding="utf-8") == (
        "### Stress: tests/test_a.py on windows-latest\n1 of 1 iterations passed.\n\n"
        "| Iteration | Attempt | Outcome | Seconds | Image | CPUs | Note |\n"
        "| --- | --- | --- | --- | --- | --- | --- |\n"
        "| 1 | 1 | pass | 12.5 | win25 1 | 4 |  |\n")


# ---- cargo selections whose tests need a disposable PostgreSQL ------------

SHADOW_SERVICE = [f"{DAEMON_BIN}::service::shadow_refresh_tests::db_{name}" for name in (
    "dropped_request_cannot_let_two_refreshes_overlap", "failed_preread_records_not_ready_and_backs_off",
    "meta_commit_during_service_init_is_refreshed")]
SHADOW_STORE = f"{DAEMON_BIN}::shadow::tests::db_added_entry_is_appended_and_searchable"
DAEMON_SUITE = "pseudolife-daemon::bin/pseudolife-daemon"
CARGO_POSTGRES = "env.STRESS_KIND != 'cargo' || needs.stress-plan.outputs.postgres == 'true'"


def cargo_selection(names):
    return " ".join(f"cargo:{name}" for name in names)


@pytest.mark.parametrize("names, profile", [
    (SHADOW_SERVICE, "shadow-refresh"),
    ([SHADOW_STORE, *SHADOW_SERVICE], "shadow-refresh"),
    # Near misses: not a db_ test, or no exact test at all, need no database.
    ([f"{DAEMON_BIN}::shadow::tests::planner_patches_only_what_changed"], None),
    ([f"{DAEMON_BIN}::{SHUTDOWN}"], None),
    ([DAEMON_BIN], None),
    (["pseudolife-stdio/board_retry_contract"], None),
])
def test_a_cargo_selection_names_the_database_profile_its_tests_need(names, profile):
    assert stress.parse(cargo_selection(names)) == ("cargo", names)
    assert stress.database_profile(names) == profile


@pytest.mark.parametrize("names, profile", [(SHADOW_SERVICE, "true"), ([f"{DAEMON_BIN}::{SHUTDOWN}"], "false")])
def test_plan_says_whether_a_cargo_selection_needs_postgres(tmp_path, capsys, names, profile):
    output = tmp_path / "out"
    assert stress.main(["plan", "--os", "windows-latest", "--selection", cargo_selection(names), "--iterations", "20",
                        "--github-output", str(output)]) == 0
    # A database profile's PostgreSQL is prepared with the stdio candidate.
    builds = "candidate=true\ncandidate_harness=false\n" if profile == "true" else PLAN_NONE
    assert output.read_text(encoding="utf-8") == (
        f"iterations={json.dumps(list(range(1, 21)))}\nkind=cargo\npostgres={profile}\n{builds}")
    if profile == "true":
        assert "shadow-refresh" in capsys.readouterr().out


@pytest.mark.parametrize("item", [
    # A db_ test no profile covers: it is #[ignore], so nextest would not run it.
    f"{DAEMON_BIN}::bank::startup_tests::db_seating_recovers_an_abandoned_writer_transaction",
    # A profile's prefix in another target is not that profile's test.
    "pseudolife-stdio/bin/pseudolife-stdio::shadow::tests::db_added_entry_is_appended_and_searchable",
    "pseudolife-daemon/lib::service::shadow_refresh_tests::db_meta_commit_during_service_init_is_refreshed",
])
def test_plan_refuses_a_database_test_no_profile_covers(tmp_path, capsys, item):
    with pytest.raises(ValueError, match="CARGO_DATABASE_PROFILES"):
        stress.parse(f"cargo:{item}")
    output = tmp_path / "out"
    assert stress.main(["plan", "--os", "windows-latest", "--selection", f"cargo:{item}", "--iterations", "20",
                        "--github-output", str(output)]) == 2
    assert not output.exists()
    error = capsys.readouterr().err
    assert "nothing was started" in error and "rust/ci/stress.py" in error and item in error


@pytest.mark.parametrize("other", [f"{DAEMON_BIN}::{SHUTDOWN}", DAEMON_BIN, "pseudolife-stdio/board_retry_contract"])
def test_plan_refuses_database_tests_mixed_with_tests_of_another_profile(tmp_path, capsys, other):
    # One loop prepares one profile's database and runs its tests serially:
    # anything else would run under that setup, not its own lane's.
    selection = cargo_selection([SHADOW_SERVICE[0], other])
    with pytest.raises(ValueError, match="dispatch .* separately"):
        stress.parse(selection)
    assert stress.main(["plan", "--os", "windows-latest", "--selection", selection, "--iterations", "20",
                        "--github-output", str(tmp_path / "out")]) == 2
    assert other in capsys.readouterr().err


def test_every_database_profile_names_its_setup():
    assert stress.CARGO_DATABASE_PROFILES["shadow-refresh"] == {
        "target": DAEMON_BIN,
        "prefixes": ("shadow::tests::db_", "service::shadow_refresh_tests::db_",
                     "service::shadow_refresh_tests::storable::db_", "service::shadow_refresh_tests::old_names::db_",
                     "service::shadow_refresh_tests::repeat::db_"),
        "slice": "pgs",
        "dsn_env": "PL_SHADOW_REFRESH_DSN",
        "env": {"CUDA_VISIBLE_DEVICES": "-1", "HF_HUB_OFFLINE": "1", "TRANSFORMERS_OFFLINE": "1"},
        "fixture": {"env": "PL_SHADOW_EMBED_FIXTURE", "dimension": 1024},
        "ort_env": "ORT_DYLIB_PATH",
    }
    for name, profile in stress.CARGO_DATABASE_PROFILES.items():
        assert stress.NAME.fullmatch(name) and stress.CARGO.fullmatch(f"cargo:{profile['target']}"), name
        assert all(prefix.rpartition("::")[2].startswith("db_") for prefix in profile["prefixes"]), name


def test_a_database_selection_runs_its_ignored_tests_serially(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    argv = stress.command("cargo", SHADOW_SERVICE, tmp_path / "bin", tmp_path / "scratch", tmp_path / "a.tar.zst")
    # nextest runs each test in its own process, so the tests' in-process
    # database mutex cannot keep them off one another's shared bank.
    assert argv[argv.index("--test-threads") + 1] == "1"
    assert argv[argv.index("-E") + 1] == stress.filterset(SHADOW_SERVICE)
    # They are #[ignore]: without this nextest selects none of them.
    assert argv[argv.index("--run-ignored") + 1] == "all"
    env = stress.environment("cargo", SHADOW_SERVICE, tmp_path / "bin", tmp_path)
    assert env == {"PSEUDOLIFE_MCP_PYTHON": sys.executable, "CUDA_VISIBLE_DEVICES": "-1", "HF_HUB_OFFLINE": "1", "TRANSFORMERS_OFFLINE": "1"}


@pytest.mark.parametrize("names, warned", [
    ([DAEMON_BIN], True),
    ([f"{DAEMON_BIN}::{SHUTDOWN}"], False),
    (["pseudolife-stdio/board_retry_contract"], False),
])
def test_plan_warns_that_a_whole_binary_skips_its_database_tests(tmp_path, capsys, names, warned):
    # A whole-binary item gets no database and its db_ tests, which are
    # #[ignore], do not run, so the dispatcher is told to name them.
    assert stress.main(["plan", "--os", "windows-latest", "--selection", cargo_selection(names), "--iterations", "20",
                        "--github-output", str(tmp_path / "out")]) == 0
    out = capsys.readouterr().out
    assert ("warning:" in out and "name them as exact tests" in out) is warned


@pytest.mark.parametrize("text", [
    "connection to postgresql://login:secret@127.0.0.1:5433/pl_cf_x failed",
    "connection failed: host=127.0.0.1 user=login password=secret dbname=pl_cf_x",
    "bad conninfo password = 'secret' port=5433",
])
def test_a_setup_error_never_carries_the_password(text):
    assert "secret" not in stress.redacted(RuntimeError(text))


class FakeSlice:
    """pgdisposable.Slice's create/drop, recorded."""

    def __init__(self, slice_id, events, fail=None):
        self.PREFIX, self.events, self.fail = f"pl_cf_{slice_id}_", events, fail or set()

    def name(self, label):
        return label + "_run"

    def create(self, name):
        self.events.append(("create", name))
        if "create" in self.fail:
            raise RuntimeError("could not connect")
        if "login" in self.fail:
            # pgdisposable's login check exits rather than raising.
            raise SystemExit("test login file is missing")
        return f"postgresql://login:secret@127.0.0.1:5433/{name}"

    def drop(self, name):
        self.events.append(("drop", name))
        if "drop" in self.fail:
            raise RuntimeError("drop refused")


def database_run(tmp_path, monkeypatch, events, nextest, fail=None, fixture=None):
    """Run the shadow Service selection once through stress.main with a fake
    slice, fixture and nextest; returns (exit code, row, nextest calls)."""
    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(stress, "database_slice", lambda profile: FakeSlice(profile["slice"], events, fail))

    def fake_fixture(profile, root):
        events.append(("fixture", root))
        if fixture:
            raise fixture
        return {"PL_SHADOW_EMBED_FIXTURE": str(root / "model"), "ORT_DYLIB_PATH": str(root / "onnxruntime.dll")}
    monkeypatch.setattr(stress, "fixture_environment", fake_fixture)
    calls = []

    def run(argv, env):
        calls.append((argv, env))
        events.append(("nextest", None))
        return nextest(argv, env)
    monkeypatch.setattr(stress.subprocess, "run", run)
    out = tmp_path / "stress" / "stress-row-1.json"
    code = stress.main(["run", "--selection", cargo_selection(SHADOW_SERVICE), "--iteration", "1",
                        # lease_ci.py's stdio candidate, which its PostgreSQL needs.
                        "--candidates", candidates(tmp_path / "bin", ("pseudolife-stdio",)),
                        "--archive-file", str(built_here(tmp_path)),
                        "--out", str(out)])
    return code, json.loads(out.read_text(encoding="utf-8")), calls


def nextest_passes(argv, env):
    junit = stress.cargo_junit(Path("rust"))
    junit.parent.mkdir(parents=True, exist_ok=True)
    junit.write_text(nextest_junit({DAEMON_SUITE: [(name.partition("::")[2], "") for name in SHADOW_SERVICE]}),
                     encoding="utf-8")
    return SimpleNamespace(returncode=0)


def test_a_database_iteration_gets_a_fresh_bank_fixture_and_runtime(tmp_path, monkeypatch):
    events = []
    code, row, calls = database_run(tmp_path, monkeypatch, events, nextest_passes)
    assert code == 0 and row["outcome"] == "pass"
    assert set(row["tests"]) == {f"{DAEMON_SUITE}::{name.partition('::')[2]}" for name in SHADOW_SERVICE}
    (argv, env), = calls
    name = events[0][1]
    # The tests assert the bank is a disposable pl_cf_ database.
    assert name.startswith("pl_cf_pgs_stress_")
    assert env["PL_SHADOW_REFRESH_DSN"] == f"postgresql://login:secret@127.0.0.1:5433/{name}"
    fixture_root = events[1][1]
    assert env["PL_SHADOW_EMBED_FIXTURE"] == str(fixture_root / "model")
    assert env["ORT_DYLIB_PATH"] == str(fixture_root / "onnxruntime.dll")
    # The fixture is not written into the scratch directory the job uploads.
    assert (tmp_path / "stress").resolve() not in Path(fixture_root).resolve().parents
    assert argv[argv.index("--test-threads") + 1] == "1"
    assert [event for event, _ in events] == ["create", "fixture", "nextest", "drop"]
    assert events[-1] == ("drop", name)
    # The DSN carries the test login's password: it never reaches the row.
    assert "secret" not in json.dumps(row)


def test_a_failed_database_iteration_still_drops_its_bank(tmp_path, monkeypatch):
    events = []
    code, row, _ = database_run(tmp_path, monkeypatch, events, lambda argv, env: SimpleNamespace(returncode=100))
    assert code == 100 and row["outcome"] == "fail"
    assert [event for event, _ in events] == ["create", "fixture", "nextest", "drop"]


def test_a_database_iteration_that_cannot_start_nextest_still_drops_its_bank(tmp_path, monkeypatch):
    events = []

    def missing(argv, env):
        raise FileNotFoundError(argv[0])
    with pytest.raises(FileNotFoundError):
        database_run(tmp_path, monkeypatch, events, missing)
    assert [event for event, _ in events] == ["create", "fixture", "nextest", "drop"]
    row = json.loads((tmp_path / "stress" / "stress-row-1.json").read_text(encoding="utf-8"))
    assert row["outcome"] == "fail"


@pytest.mark.parametrize("fail, fixture, expected", [
    ({"create"}, None, ["create", "drop"]),
    ({"login"}, None, ["create", "drop"]),
    (None, ModuleNotFoundError("No module named 'onnx'"), ["create", "fixture", "drop"]),
])
def test_a_database_setup_failure_is_a_failed_row_and_drops_the_bank(tmp_path, monkeypatch, fail, fixture,
                                                                      expected):
    events = []
    code, row, calls = database_run(tmp_path, monkeypatch, events, nextest_passes, fail, fixture)
    assert code == 1 and row["outcome"] == "fail" and not calls
    assert [event for event, _ in events] == expected
    assert row["note"].startswith("database profile shadow-refresh setup failed: ")
    assert "secret" not in json.dumps(row)


def test_a_drop_that_fails_is_reported_but_leaves_the_evidence_alone(tmp_path, monkeypatch, capsys):
    # The runner's embedded cluster ends with the job; the tests' verdict stands.
    events = []
    code, row, _ = database_run(tmp_path, monkeypatch, events, nextest_passes, {"drop"})
    assert code == 0 and row["outcome"] == "pass"
    assert "could not drop" in capsys.readouterr().err


@pytest.mark.parametrize("windows, library", [(True, "onnxruntime.dll"), (False, "libonnxruntime.so.1.27.0")])
def test_the_onnx_runtime_library_is_the_wheels_own(tmp_path, windows, library):
    # The wheel ships its shared library in onnxruntime/capi, as the
    # startup lane's shadow fixture finds it.
    (tmp_path / library).write_bytes(b"")
    (tmp_path / "onnxruntime_pybind11_state.pyd").write_bytes(b"")
    assert stress.onnx_runtime_library(tmp_path, windows) == tmp_path / library


def test_the_fixture_is_the_embedding_fixture_and_the_wheels_onnx_runtime(tmp_path, monkeypatch):
    capi = tmp_path / "site" / "onnxruntime" / "capi"
    capi.mkdir(parents=True)
    library = capi / ("onnxruntime.dll" if os.name == "nt" else "libonnxruntime.so.1.27.0")
    library.write_bytes(b"")
    created = []
    monkeypatch.setitem(sys.modules, "onnxruntime", SimpleNamespace(__file__=str(capi.parent / "__init__.py")))
    monkeypatch.setitem(sys.modules, "embedding_fixture",
                        SimpleNamespace(create=lambda path, dimension: created.append((path, dimension))))
    env = stress.fixture_environment(stress.CARGO_DATABASE_PROFILES["shadow-refresh"], tmp_path / "fixture")
    assert created == [(tmp_path / "fixture" / "model", 1024)]
    assert env == {"PL_SHADOW_EMBED_FIXTURE": str(tmp_path / "fixture" / "model"), "ORT_DYLIB_PATH": str(library)}


def test_a_missing_onnx_runtime_library_is_named(tmp_path, monkeypatch):
    capi = tmp_path / "onnxruntime" / "capi"
    capi.mkdir(parents=True)
    monkeypatch.setitem(sys.modules, "onnxruntime", SimpleNamespace(__file__=str(capi.parent / "__init__.py")))
    monkeypatch.setitem(sys.modules, "embedding_fixture", SimpleNamespace(create=lambda path, dimension: None))
    with pytest.raises(FileNotFoundError, match="onnxruntime==1.27.0"):
        stress.fixture_environment(stress.CARGO_DATABASE_PROFILES["shadow-refresh"], tmp_path)


def test_a_database_selection_gets_postgres_and_the_fixture_dependencies():
    jobs = raw_workflow()["jobs"]
    assert jobs["stress-plan"]["outputs"]["postgres"] == "${{ steps.plan.outputs.postgres }}"
    loop = jobs["stress"]
    install = step_named(loop, "Install checkout and test dependencies")
    prepare = step_named(loop, "Prepare disposable PostgreSQL")
    # lease_ci.py and pgdisposable need pg0 and psycopg; the harness file
    # brings the fixture's numpy and tokenizers, and the stress pins add onnx
    # and the wheel whose library ORT_DYLIB_PATH names. Never the checkout.
    assert install["if"] == prepare["if"] == CARGO_POSTGRES
    for requirements in ("tests", "postgres", "harness"):
        assert f"-r rust/ci/requirements-{requirements}.txt" in install["run"]
    assert "-e " not in install["run"] and "torch" not in install["run"]
    assert "--require-hashes --only-binary=:all: -r rust/ci/requirements-stress-fixtures.txt" in install["run"]
    fixtures = parse_requirements((ROOT / "rust/ci/requirements-stress-fixtures.txt").read_text(encoding="utf-8"))
    pins = {requirement.key: requirement.version for requirement in fixtures.requirements}
    assert pins["onnx"] == "1.22.0" and pins["onnxruntime"] == "1.27.0"
    assert "python rust/cli_harness/lease_ci.py" in prepare["run"]
    names = [step.get("name") for step in loop["steps"]]
    assert names.index(install["name"]) < names.index(prepare["name"]) < names.index("Run the selection once")


# The golden replay kinds (maintainer ruling, 30 November 2026, option A):
# a Windows run.py scenario or CLI row gets its 10 hosted runs by replaying
# its committed golden, as its parity shard does.


@pytest.mark.parametrize("selection, parsed", [
    ("golden-row:console", ("golden-row", ["console"])),
    (" golden-row:mail golden-row:hook ", ("golden-row", ["mail", "hook"])),
    ("golden-row:console/help golden-row:console/list", ("golden-row", ["console/help", "console/list"])),
    ("golden-scenario:sweep-pruning", ("golden-scenario", ["sweep-pruning"])),
    ("golden-scenario:static-build golden-scenario:security-open",
     ("golden-scenario", ["static-build", "security-open"])),
])
def test_a_selection_can_name_golden_replays(selection, parsed):
    assert stress.parse(selection) == parsed


def test_an_unknown_row_is_refused_with_the_rows_a_shard_replays():
    from parity_scope import LINUX_ONLY_ROWS, ROW_SUITES, UNREPLAYED_ROWS
    for row in ("nope", UNREPLAYED_ROWS[0]):
        with pytest.raises(ValueError, match="not a row a parity shard replays") as refused:
            stress.parse(f"golden-row:{row}")
        assert ", ".join(sorted(set(ROW_SUITES) - set(LINUX_ONLY_ROWS))) in str(refused.value)


@pytest.mark.parametrize("item", ["golden-row:migrate_flat", "golden-row:migrate_flat/flat-noop"])
def test_a_linux_only_row_is_refused_until_the_loop_can_set_it_up(item):
    # migrate_flat replays only in the Linux cli parity shard (#2115), which
    # puts pg0's pg_dump on PATH and downloads the harness daemon; the stress
    # loop does neither, so every iteration would fail on setup.
    with pytest.raises(ValueError, match="replays only in its Linux parity shard") as refused:
        stress.parse(item)
    assert "migrate_flat" in str(refused.value) and "pg_dump" in str(refused.value)


def test_an_unknown_scenario_is_refused_with_the_scenarios_a_step_replays():
    # trust-bind needed the debug loopback-bind build and has no golden replay.
    for scenario in ("nope", "trust-bind"):
        with pytest.raises(ValueError, match="not a scenario a parity step replays") as refused:
            stress.parse(f"golden-scenario:{scenario}")
        assert ", ".join(sorted(stress.GOLDEN_SCENARIOS)) in str(refused.value)


@pytest.mark.parametrize("selection, refusal", [
    ("golden-row:", "expected golden-row:<row>"),
    ("golden-row:Console", "expected golden-row:<row>"),
    ("golden-row:console/", "expected golden-row:<row>"),
    ("golden-row:mail golden-row:mail", "named twice"),
    ("golden-row:mail/a golden-row:hook/b", "cases of several rows"),
    ("golden-row:console golden-row:console/help", "whole and by case"),
    ("golden-row:mail golden-scenario:static-build", "a selection holds one kind"),
    ("golden-row:mail tests/test_a.py", "a selection holds one kind"),
    ("tests/test_a.py golden-row:mail", "a selection holds one kind"),
    ("cargo:pseudolife-stdio/board golden-scenario:static-build", "a selection holds one kind"),
    ("golden-scenario:static-build golden-scenario:sweep-pruning", "mixes replay profiles"),
])
def test_a_malformed_or_mixed_replay_selection_is_refused(selection, refusal):
    with pytest.raises(ValueError, match=re.escape(refusal)):
        stress.parse(selection)


def plan_lines(tmp_path, selection, os_name="windows-latest"):
    output = tmp_path / "out"
    code = stress.main(["plan", "--os", os_name, "--selection", selection, "--iterations", "2",
                        "--github-output", str(output)])
    return code, (dict(line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines())
                  if output.exists() else None)


@pytest.mark.parametrize("selection, candidate, harness", [
    # A cargo loop's archive holds its tests: no candidate build at all.
    ("cargo:pseudolife-daemon/security_startup::the_test_loopback_bind_switch_leaves_a_production_wildcard_bind_alone",
     "false", "false"),
    ("golden-row:console", "true", "false"),
    ("golden-scenario:security-open", "true", "false"),
    # Its harness daemon, plus the stdio candidate lease_ci.py prepares
    # PostgreSQL with (hosted run 46346998978 failed that step without it).
    ("golden-scenario:sweep-pruning", "true", "true"),
    # A database profile's PostgreSQL needs the stdio candidate too.
    ("cargo:" + " cargo:".join(SHADOW_SERVICE), "true", "false"),
    # A pytest selection may read any parity binary environment() exports.
    ("rust/daemon/harness/test_static.py", "true", "true"),
])
@pytest.mark.parametrize("os_name", ["windows-latest", "ubuntu-latest"])
def test_plan_names_only_the_candidate_builds_a_selection_opens(tmp_path, capsys, selection, candidate, harness,
                                                                 os_name):
    code, lines = plan_lines(tmp_path, selection, os_name)
    assert code == 0
    assert (lines["candidate"], lines["candidate_harness"]) == (candidate, harness)
    out = capsys.readouterr().out
    assert f"on {os_name}" in out
    assert ("candidate builds: none" in out) is (candidate == harness == "false")


def test_every_binary_a_kind_needs_comes_from_a_build_it_names():
    selections = {"pytest": ["tests/test_a.py"], "golden-row": ["console"],
                  "golden-scenario": ["static-build"], "cargo": ["pseudolife-stdio/board"]}
    selections.update({f"golden-scenario/{profile}": [next(s for s, p in stress.GOLDEN_SCENARIOS.items() if p == profile)]
                       for profile in stress.GOLDEN_SCENARIO_PROFILES})
    for label, names in selections.items():
        kind = label.partition("/")[0]
        made = {binary for build in stress.needed_builds(kind, names) for binary in stress.BUILDS[build]}
        assert set(stress.needed_binaries(kind, names)) <= made, label
    # pytest's binaries are exactly the ones environment() exports.
    exported = stress.environment("pytest", ["tests/test_a.py"], Path("bin"), Path("scratch"))
    named = {Path(value).stem for key, value in exported.items()
             if key != "PSEUDOLIFE_PORT_EPISODE_JSON" and Path(value).parent == Path("bin")}
    named |= {Path(v).stem for v in json.loads(exported["PSEUDOLIFE_PORT_EPISODE_JSON"])}
    assert named == set(stress.needed_binaries("pytest", ["tests/test_a.py"]))


@pytest.mark.parametrize("selection, missing", [
    ("golden-row:console", "console"),
    ("golden-scenario:static-build", "static-build"),
    ("golden-scenario:security-open", "security-open"),
])
def test_plan_refuses_a_replay_with_no_golden_for_the_loops_os(tmp_path, monkeypatch, capsys, selection, missing):
    rows, scenarios = tmp_path / "rows", tmp_path / "scenarios"
    rows.mkdir(), scenarios.mkdir()
    # Only the other OS's goldens exist.
    (rows / "console.linux.json").write_text('{"cases": {}}', encoding="utf-8")
    (scenarios / "static-build-linux.json").write_text("{}", encoding="utf-8")
    monkeypatch.setattr(stress, "ROW_GOLDENS", rows)
    monkeypatch.setattr(stress, "SCENARIO_GOLDENS", scenarios)
    code, lines = plan_lines(tmp_path, selection, "windows-latest")
    assert code == 2 and lines is None
    err = capsys.readouterr().err
    assert "no committed windows golden" in err and missing in err and "nothing was started" in err
    if selection == "golden-scenario:static-build":
        # The per-OS golden counts on its own OS.
        assert plan_lines(tmp_path, selection, "ubuntu-latest")[0] == 0


def test_plan_refuses_a_case_its_rows_golden_does_not_hold(tmp_path, capsys):
    code, lines = plan_lines(tmp_path, "golden-row:console/help golden-row:console/no-such-case")
    assert code == 2 and lines is None
    err = capsys.readouterr().err
    assert "has no case(s) no-such-case" in err and "console.windows.json" in err and "help" in err
    assert plan_lines(tmp_path, "golden-row:console/help")[0] == 0


def test_plan_refuses_an_os_it_does_not_know(tmp_path, capsys):
    code, lines = plan_lines(tmp_path, "golden-row:console", "macos-latest")
    assert code == 2 and lines is None
    assert "choose one of windows-latest, ubuntu-latest" in capsys.readouterr().err


def test_every_replayable_row_and_scenario_has_both_oss_goldens(tmp_path):
    # So the planner never refuses a lane's own replay on either hosted OS.
    for os_name, platform in stress.OS_PLATFORMS.items():
        assert stress.replay_problem("golden-row", stress.replay_rows(), platform) == "", os_name
        for profile in stress.GOLDEN_SCENARIO_PROFILES:
            names = [name for name, p in stress.GOLDEN_SCENARIOS.items() if p == profile]
            assert stress.replay_problem("golden-scenario", names, platform) == "", (os_name, profile)


def parity_replay_steps():
    """Each parity step's run.py golden replay: (scenarios, binary, slice,
    scratch, extra flags), read from its PowerShell the way it runs."""
    from test_workflow import commands
    found = []
    for step in raw_workflow()["jobs"]["parity-checks"]["steps"]:
        run = step.get("run", "")
        for words in commands(run):
            if words[:3] != ["python", "rust/daemon/harness/run.py", "golden"]:
                continue
            only = words[words.index("--only") + 1:]
            scenarios = [word for word in only if not word.startswith("-")][:len(only)]
            scenarios = scenarios[:next((i for i, w in enumerate(only) if w.startswith("-")), len(only))]
            variable = re.search(r"\$candidate = \(Resolve-Path \(Join-Path 'rust/target/release' \$(\w+)\)\)",
                                 run)[1]
            binary_name = re.search(rf"\${variable} = if \(\$IsWindows\) \{{ '([\w-]+)\.exe' \}}", run)[1]
            slice_id = (step.get("env") or {}).get("PL_HARNESS_SLICE") or re.search(
                r"\$env:PL_HARNESS_SLICE = '(\w+)'", run)[1]
            scratch = re.search(r"\$env:PL_HARNESS_SCRATCH = Join-Path \$env:RUNNER_TEMP '([\w-]+)'", run)
            flags = tuple(word for word in words[words.index("--rust-bin") + 2:]
                          if word.startswith("--") and word not in ("--only", "--out"))
            found.append((scenarios, binary_name, slice_id, scratch[1] if scratch else None, flags))
    return found


def test_the_golden_scenarios_are_the_ones_the_parity_steps_replay_as_they_replay_them():
    steps = parity_replay_steps()
    assert sorted(name for scenarios, *_ in steps for name in scenarios) == sorted(stress.GOLDEN_SCENARIOS)
    for scenarios, binary_name, slice_id, scratch, flags in steps:
        for name in scenarios:
            profile = stress.GOLDEN_SCENARIO_PROFILES[stress.GOLDEN_SCENARIOS[name]]
            assert profile["binary"] == binary_name, name
            assert profile["env"] == {"PL_HARNESS_SLICE": slice_id}, name
            assert profile.get("scratch") == scratch, name
            assert tuple(profile["args"]) == flags, name


def test_a_golden_row_iteration_runs_the_shards_replay(tmp_path):
    bin_dir = Path(candidates(tmp_path / "bin"))
    argv = stress.command("golden-row", ["mail", "hook"], bin_dir, tmp_path)
    assert argv[:2] == [sys.executable, "rust/cli_harness"]
    assert argv[2:] == ["--row", "mail", "--row", "hook", "--golden", "--candidate",
                        str(stress.binary(bin_dir, "pseudolife-stdio").resolve()), "-v",
                        "--out", str(tmp_path / "replay.json")]
    cases = stress.command("golden-row", ["console/help", "console/list"], bin_dir, tmp_path)
    assert cases[2:8] == ["--row", "console", "--case", "help", "--case", "list"]
    # A replay starts no oracle and records nothing.
    for words in (argv, cases):
        assert "--golden" in words and not {"--record", "--record-candidate", "--write"} & set(words)


@pytest.mark.parametrize("names, binary_name, slice_id, extra", [
    (["static-build", "body-limits"], "pseudolife-daemon-static", "http", []),
    (["sweep-pruning"], "pseudolife-daemon", "w3i", ["--no-refusals"]),
])
def test_a_golden_scenario_iteration_runs_the_steps_replay(tmp_path, names, binary_name, slice_id, extra):
    bin_dir = Path(candidates(tmp_path / "bin"))
    scratch = tmp_path / "stress"
    argv = stress.command("golden-scenario", names, bin_dir, scratch)
    assert argv == [sys.executable, "rust/daemon/harness/run.py", "golden", "--rust-bin",
                    str(stress.binary(bin_dir, binary_name).resolve()), "--only", *names, *extra,
                    "--out", str(scratch / "replay.json")]
    env = stress.environment("golden-scenario", names, bin_dir, scratch)
    assert env["PL_HARNESS_SLICE"] == slice_id
    assert ("PL_HARNESS_SCRATCH" in env) is (binary_name == "pseudolife-daemon")
    if "PL_HARNESS_SCRATCH" in env:
        # Beside the uploaded rows, never inside them.
        assert Path(env["PL_HARNESS_SCRATCH"]).parent == scratch.parent


ROW_SUMMARY = {"platform": "windows", "complete": True,
               "rows": {"mail": {"parity": "CLI-MAIL", "cases": 3, "diffs": [], "results": {}}}}
SCENARIO_SUMMARY = {"summary": {"cases": 2, "diff_cases": 0},
                    "scenarios": [{"scenario": "static-build", "cases": [{"case": "a", "diffs": []},
                                                                         {"case": "b", "diffs": []}],
                                   "db_diffs": []}]}


@pytest.mark.parametrize("kind, names, document, note", [
    ("golden-row", ["mail"], ROW_SUMMARY, ""),
    ("golden-row", ["mail"], {**ROW_SUMMARY, "complete": False}, "incomplete"),
    ("golden-row", ["mail"], {**ROW_SUMMARY, "rows": {"mail": {"cases": 0, "diffs": []}}}, "replayed no case"),
    ("golden-row", ["mail"], {**ROW_SUMMARY, "rows": {"mail": {"cases": 3, "diffs": ["x"]}}}, "1 case(s) differ"),
    ("golden-row", ["mail", "hook"], ROW_SUMMARY, "row hook has no result"),
    ("golden-row", ["mail"], [], "not a JSON object"),
    ("golden-scenario", ["static-build"], SCENARIO_SUMMARY, ""),
    # Golden mode skips a live-only scenario and exits 0.
    ("golden-scenario", ["static-build"], {"summary": {}, "scenarios": []}, "did not replay"),
    ("golden-scenario", ["static-build"],
     {"scenarios": [{"scenario": "static-build", "cases": [], "db_diffs": []}]}, "replayed no case"),
    ("golden-scenario", ["static-build"],
     {"scenarios": [{"scenario": "static-build", "cases": [{"case": "a", "diffs": ["status"]}], "db_diffs": []}]},
     "1 case(s) differ"),
    ("golden-scenario", ["static-build"],
     {"scenarios": [{"scenario": "static-build", "cases": [{"case": "a", "diffs": []}], "db_diffs": ["row"]}]},
     "bank state differs"),
])
def test_a_replay_passes_only_when_its_summary_shows_every_item_replayed_and_matched(tmp_path, kind, names,
                                                                                    document, note):
    (tmp_path / "replay.json").write_text(json.dumps(document), encoding="utf-8")
    found = stress.evidence(kind, names, tmp_path)
    assert (note in found and found != "") if note else found == ""


def test_a_replay_without_a_summary_is_no_evidence(tmp_path):
    assert "no readable replay summary" in stress.evidence("golden-row", ["mail"], tmp_path)


@pytest.mark.parametrize("selection, document, code", [
    ("golden-row:mail", ROW_SUMMARY, 0),
    ("golden-scenario:static-build", SCENARIO_SUMMARY, 0),
    # Exit 0 with nothing replayed is a failed iteration.
    ("golden-scenario:static-build", {"scenarios": []}, 1),
])
def test_a_replay_iteration_is_judged_by_its_summary(tmp_path, monkeypatch, selection, document, code):
    def fake(argv, env):
        Path(argv[argv.index("--out") + 1]).write_text(json.dumps(document), encoding="utf-8")
        return SimpleNamespace(returncode=0)
    monkeypatch.setattr(stress.subprocess, "run", fake)
    out = tmp_path / "stress" / "stress-row-1.json"
    assert stress.main(["run", "--selection", selection, "--iteration", "1",
                        "--candidates", candidates(tmp_path / "bin"), "--out", str(out)]) == code
    row = json.loads(out.read_text(encoding="utf-8"))
    assert row["outcome"] == ("pass" if code == 0 else "fail")
    if code == 0:
        assert row["tests"] == {"mail": 3} if selection.startswith("golden-row") else {"static-build": 2}


@pytest.mark.parametrize("selection, present, build", [
    ("golden-scenario:sweep-pruning", stress.BUILDS["candidate"], "Stress / candidate harness"),
    ("golden-row:mail", stress.BUILDS["candidate-harness"], "Stress / candidate"),
    ("golden-scenario:static-build", ("pseudolife-stdio",), "Stress / candidate"),
    ("tests/test_a.py", ("pseudolife-stdio", "pseudolife-daemon-static", "pseudolife-daemon"),
     "Stress / candidate harness"),
])
def test_an_iteration_whose_binaries_are_missing_refuses_naming_the_build(tmp_path, monkeypatch, selection,
                                                                          present, build):
    started = []
    monkeypatch.setattr(stress.subprocess, "run", lambda argv, env: started.append(argv))
    out = tmp_path / "stress" / "stress-row-1.json"
    assert stress.main(["run", "--selection", selection, "--iteration", "1",
                        "--candidates", candidates(tmp_path / "bin", present), "--out", str(out)]) == 1
    assert not started
    row = json.loads(out.read_text(encoding="utf-8"))
    assert row["outcome"] == "fail" and "missing from" in row["note"]
    assert f"needs {build}" in row["note"] and "needed_builds" in row["note"]


def test_a_cargo_iteration_needs_no_candidate_binary(tmp_path):
    assert stress.missing_binaries("cargo", ["pseudolife-stdio/board"], tmp_path / "empty") == ""


@pytest.mark.parametrize("kind, names", [("cargo", SHADOW_SERVICE), ("golden-scenario", ["sweep-pruning"]),
                                         ("golden-scenario", ["static-build"]), ("golden-row", ["mail"]),
                                         ("pytest", ["tests/test_a.py"])])
def test_every_selection_that_prepares_postgres_has_the_stdio_candidate(kind, names):
    # rust.yml's "Prepare disposable PostgreSQL" runs lease_ci.py, which
    # creates the test login with rust/target/release/pseudolife-stdio.
    loop = raw_workflow()["jobs"]["stress"]
    assert "python rust/cli_harness/lease_ci.py" in step_named(loop, "Prepare disposable PostgreSQL")["run"]
    lease_ci = (ROOT / "rust/cli_harness/lease_ci.py").read_text(encoding="utf-8")
    assert "pseudolife-stdio" in lease_ci
    assert stress.prepares_postgres(kind, names)
    assert "pseudolife-stdio" in stress.needed_binaries(kind, names)
    assert "candidate" in stress.needed_builds(kind, names)


def test_a_case_id_with_a_space_is_typed_as_it_is(tmp_path):
    # invite's and maintainer's goldens hold "container-<no value>".
    assert stress.parse("golden-row:invite/container-<no value>") == ("golden-row", ["invite/container-<no value>"])
    assert stress.parse("golden-row:invite/help golden-row:invite/container-<no value>") == (
        "golden-row", ["invite/help", "invite/container-<no value>"])
    for os_name in stress.OS_PLATFORMS:
        assert plan_lines(tmp_path, "golden-row:invite/container-<no value>", os_name)[0] == 0, os_name
    argv = stress.command("golden-row", ["invite/container-<no value>"], Path(candidates(tmp_path / "bin")), tmp_path)
    assert argv[argv.index("--case") + 1] == "container-<no value>"
    # A pytest node or another kind after a case still counts as itself.
    for selection in ("golden-row:invite/help tests/test_a.py", "golden-row:invite/help cargo:pseudolife-stdio/board",
                      "golden-row:mail value"):
        with pytest.raises(ValueError, match="a selection holds one kind"):
            stress.parse(selection)


def test_a_space_after_the_colon_is_named(tmp_path):
    for selection, form in (("golden-row: mail", stress.GOLDEN_ROW_FORM),
                            ("golden-scenario: static-build", stress.GOLDEN_SCENARIO_FORM)):
        with pytest.raises(ValueError, match="names nothing") as refused:
            stress.parse(selection)
        assert form in str(refused.value) and "no space after the colon" in str(refused.value)


def test_a_replay_selection_holds_at_most_one_jobs_worth_of_items():
    rows = stress.replay_rows()
    assert stress.parse(" ".join(f"golden-row:{row}" for row in rows[:stress.MAX_REPLAY_ITEMS]))[0] == "golden-row"
    with pytest.raises(ValueError, match=f"names {stress.MAX_REPLAY_ITEMS + 1} items"):
        stress.parse(" ".join(f"golden-row:{row}" for row in rows[:stress.MAX_REPLAY_ITEMS + 1]))
    http = [name for name, profile in stress.GOLDEN_SCENARIOS.items() if profile == "http"]
    with pytest.raises(ValueError, match="split the dispatch"):
        stress.parse(" ".join(f"golden-scenario:{name}" for name in http))


def test_plan_refuses_a_case_when_the_rows_golden_cannot_be_read(tmp_path, monkeypatch, capsys):
    rows = tmp_path / "rows"
    rows.mkdir()
    (rows / "console.windows.json").write_text("{not json", encoding="utf-8")
    monkeypatch.setattr(stress, "ROW_GOLDENS", rows)
    code, lines = plan_lines(tmp_path, "golden-row:console/help")
    assert code == 2 and lines is None
    assert "cannot read row console's windows golden" in capsys.readouterr().err


def test_a_retired_case_holding_a_space_suggests_the_whole_case():
    # The suggestion is built from the case-joined tokens, so it is one the
    # planner accepts, not golden-row:invite/container-<no.
    with pytest.raises(ValueError, match="retired with it") as refused:
        stress.parse("row:invite/container-<no value>")
    message = str(refused.value)
    assert repr("golden-row:invite/container-<no value>") in message
    assert "replay its committed golden with" in message and "has no golden replay either" not in message
    assert stress.parse("golden-row:invite/container-<no value>") == ("golden-row", ["invite/container-<no value>"])


def test_the_item_cap_does_not_promise_the_items_fit_the_job():
    rows = stress.replay_rows()
    with pytest.raises(ValueError) as refused:
        stress.parse(" ".join(f"golden-row:{row}" for row in rows[:stress.MAX_REPLAY_ITEMS + 1]))
    message = str(refused.value)
    assert "counts items, not minutes" in message and "20-36 minutes" in message
    assert "fit" not in message
