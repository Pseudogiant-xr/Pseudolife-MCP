"""The precheck retains IDs and continues independent failures."""
import json
import os
import subprocess
from contextlib import contextmanager
from pathlib import Path

import pytest

import pr_precheck_run as replay


def plan(**updates):
    return {"schema": 1, "linux": ["doctor"], "windows": ["doctor"], "judges": [], **updates}


def mock_summary_replace(monkeypatch):
    # These tests check summary data, not native filesystem replacement.
    monkeypatch.setattr(Path, "replace", lambda source, target: target.write_bytes(source.read_bytes()))


@pytest.mark.parametrize("updates", [{"schema": True}, {"linux": ["unknown"]}, {"judges": ["unknown"]},
                                     {"judges": ["cli-argv"]}, {"windows": ["lease"]},
                                     {"linux": ["doctor", "doctor"]}])
def test_invalid_plans_are_rejected(updates):
    with pytest.raises(ValueError):
        replay.plan_value(json.dumps(plan(**updates)))


def test_golden_replay_uses_the_existing_case_selector():
    command = replay.golden_command("doctor", Path("candidate"), Path("receipt"))
    assert command[1:] == ["rust/cli_harness", "--row", "doctor", "--golden", "--candidate", "candidate", "--out", "receipt"]
    assert not {"--skip-bank", "--case", "--record", "--mutants"} & set(command)


def test_golden_failures_expose_case_ids_without_raw_differences(tmp_path):
    receipt = tmp_path / "golden.json"
    receipt.write_text(json.dumps({"complete": True, "rows": {"doctor": {
        "diffs": ["stale-output"], "results": {"stale-output": {"detail": ["private raw stream"]}}}}}))
    assert replay.case_ids("golden/doctor", receipt) == (["doctor/stale-output"], [])


def test_failures_do_not_skip_later_rows(tmp_path, monkeypatch):
    mock_summary_replace(monkeypatch)
    calls = []
    def execute(phase, command, private, receipt, **kwargs):
        calls.append(phase)
        return {"phase": phase, "exit_code": int(phase == "golden/doctor"),
                "failed_cases": [phase + "/case"] if phase == "golden/doctor" else [],
                "seconds": 0, "diagnostic_errors": []}
    monkeypatch.setattr(replay, "execute", execute)
    value = plan(linux=["doctor", "mail"], windows=["doctor", "mail"])
    assert replay.run(value, Path("candidate"), tmp_path / "private", tmp_path / "public") == 1
    assert calls == ["golden/doctor", "golden/mail"]
    summary = json.loads((tmp_path / "public/summary.json").read_text())
    assert summary["failed"] == ["golden/doctor"] and summary["complete"] is True
    assert summary["phases"][0]["failed_cases"] == ["golden/doctor/case"]


def test_incomplete_records_remain_visible(tmp_path, monkeypatch):
    mock_summary_replace(monkeypatch)
    replay.write_summary(tmp_path, [{"phase": "golden/doctor", "exit_code": None}])
    assert json.loads((tmp_path / "summary.json").read_text())["complete"] is False


def test_setup_failure_keeps_unrun_rows_visible(tmp_path, monkeypatch):
    mock_summary_replace(monkeypatch)
    @contextmanager
    def postgres(private, candidate):
        raise RuntimeError("private connection detail")
        yield
    monkeypatch.setattr(replay, "golden_postgres", postgres)
    monkeypatch.setattr(replay, "execute", lambda phase, *args, **kwargs: {
        "phase": phase, "exit_code": 0, "seconds": 0, "failed_cases": [], "diagnostic_errors": []})
    value = plan(linux=["lease"], windows=["lease"])
    assert replay.run(value, Path("candidate"), tmp_path / "private", tmp_path / "public") == 1
    text = (tmp_path / "public/summary.json").read_text()
    summary = json.loads(text)
    assert summary["complete"] is False
    phases = {row["phase"]: row for row in summary["phases"]}
    assert phases["golden/lease"]["exit_code"] is None
    assert phases["golden-postgres"]["diagnostic_errors"] == ["owned PostgreSQL setup failed (RuntimeError)"]
    assert "private connection detail" not in text


@pytest.mark.parametrize("row", ["lease", "lease_operator", "transfer", "maintainer", "invite", "test_login"])
def test_bank_rows_prepare_owned_pg_before_their_existing_cases(tmp_path, monkeypatch, row):
    mock_summary_replace(monkeypatch)
    events = []
    commands = {}
    @contextmanager
    def postgres(private, candidate):
        events.append("pg-open")
        assert candidate == Path("candidate")
        yield {"owned": "fixture"}
        events.append("pg-close")
    def execute(phase, command, *args, env=None, **kwargs):
        events.append(phase)
        commands[phase] = command
        if phase == f"golden/{row}":
            assert env == {"owned": "fixture"}
        return {"phase": phase, "exit_code": 0, "seconds": 0, "failed_cases": [], "diagnostic_errors": []}
    monkeypatch.setattr(replay, "golden_postgres", postgres)
    monkeypatch.setattr(replay, "execute", execute)
    value = plan(linux=[row], windows=[row])
    assert replay.run(value, Path("candidate"), tmp_path / "private", tmp_path / "public") == 0
    assert events == ["golden-lease-check", "pg-open", f"golden/{row}", "pg-close"]
    # The suite-lease check is the candidate's own native command now.
    assert commands["golden-lease-check"] == ["candidate", "lease", "check", "full-suite"]


class _Server:
    host, port, password = "127.0.0.1", 55432, "synthetic-secret"
    data_dir = Path("pl-precheck-postgres-fixture")

    def __init__(self, events, stops=True):
        self.events, self.stops = events, stops

    def stop(self):
        self.events.append("stop")
        if isinstance(self.stops, BaseException):
            raise self.stops
        return self.stops


def test_owned_golden_fixture_does_not_inherit_a_configured_bank(tmp_path, monkeypatch):
    """The cluster comes from disposable_postgres and the login from the
    candidate's native test-login; the daemon's bank never reaches the rows."""
    import disposable_postgres
    configured = "postgresql://fixture.invalid/configured-bank"
    monkeypatch.setenv("PSEUDOLIFE_MCP_DATABASE_URL", configured)
    events = []
    def start(parent, prefix):
        events.append(("start", parent, prefix))
        return _Server(events)
    def create_test_login(candidate, server, login):
        events.append(("login", candidate, login))
        return subprocess.CompletedProcess([], 0, "", "")
    monkeypatch.setattr(disposable_postgres, "start", start)
    monkeypatch.setattr(disposable_postgres, "create_test_login", create_test_login)
    with replay.golden_postgres(tmp_path, Path("candidate")) as env:
        assert "PSEUDOLIFE_MCP_DATABASE_URL" not in env
        assert env["PSEUDOLIFE_TEST_PG_HOST_PORT"] == "127.0.0.1:55432"
        assert env["PSEUDOLIFE_TEST_PG_LOGIN_FILE"] == str(tmp_path / "test-pg.env")
    assert events == [("start", Path.home(), "pl-precheck-postgres-"),
                      ("login", Path("candidate"), tmp_path / "test-pg.env"), "stop"]


def test_owned_golden_fixture_stops_its_cluster_when_the_login_fails(tmp_path, monkeypatch):
    import disposable_postgres
    events = []
    monkeypatch.setattr(disposable_postgres, "start", lambda parent, prefix: _Server(events))
    monkeypatch.setattr(disposable_postgres, "create_test_login",
                        lambda candidate, server, login: subprocess.CompletedProcess([], 3, "", ""))
    with pytest.raises(RuntimeError, match="test-role provisioning failed"):
        with replay.golden_postgres(tmp_path, Path("candidate")):
            pass
    assert events == ["stop"]


def test_owned_golden_fixture_fails_its_cleanup_when_the_stop_is_unconfirmed(tmp_path, monkeypatch, capsys):
    """A cluster that could not be confirmed stopped fails the cleanup phase
    instead of passing it; a stop that fails during a setup error is
    reported beside that error, which stays the one raised."""
    import disposable_postgres
    events = []
    monkeypatch.setattr(disposable_postgres, "start", lambda parent, prefix: _Server(events, stops=False))
    monkeypatch.setattr(disposable_postgres, "create_test_login",
                        lambda candidate, server, login: subprocess.CompletedProcess([], 0, "", ""))
    with pytest.raises(RuntimeError, match="could not be confirmed stopped"):
        with replay.golden_postgres(tmp_path, Path("candidate")):
            pass
    # run() publishes the type only, so the directory to stop is in the step log.
    first = capsys.readouterr().err
    assert "left running" in first and "pl-precheck-postgres-fixture" in first
    monkeypatch.setattr(disposable_postgres, "create_test_login",
                        lambda candidate, server, login: subprocess.CompletedProcess([], 3, '{"exit": 3, "error": "refused"}', ""))
    with pytest.raises(RuntimeError, match="test-role provisioning failed"):
        with replay.golden_postgres(tmp_path, Path("candidate")):
            pass
    err = capsys.readouterr().err
    assert "test-login create failed (exit 3): refused" in err and "left running" in err


def test_a_stop_that_raises_keeps_the_setup_error(tmp_path, monkeypatch, capsys):
    import disposable_postgres
    events = []
    monkeypatch.setattr(disposable_postgres, "start",
                        lambda parent, prefix: _Server(events, stops=PermissionError("in use")))
    monkeypatch.setattr(disposable_postgres, "create_test_login",
                        lambda candidate, server, login: subprocess.CompletedProcess([], 3, "", ""))
    with pytest.raises(RuntimeError, match="test-role provisioning failed"):
        with replay.golden_postgres(tmp_path, Path("candidate")):
            pass
    err = capsys.readouterr().err
    assert events == ["stop"] and "cleanup failed (PermissionError)" in err and "left running" in err


def test_a_refused_start_names_its_reason_in_the_step_log(tmp_path, monkeypatch, capsys):
    import disposable_postgres
    def start(parent, prefix):
        raise disposable_postgres.SetupError("pg0 reported a server on another host; install the pinned pg0")
    monkeypatch.setattr(disposable_postgres, "start", start)
    with pytest.raises(disposable_postgres.SetupError):
        with replay.golden_postgres(tmp_path, Path("candidate")):
            pass
    assert "did not start: pg0 reported a server on another host; install the pinned pg0" in capsys.readouterr().err


def test_a_failed_login_without_a_report_never_logs_the_password(tmp_path, monkeypatch, capsys):
    """The child had the password in PGPASSWORD; its raw stderr is redacted."""
    import disposable_postgres
    events = []
    monkeypatch.setattr(disposable_postgres, "start", lambda parent, prefix: _Server(events))
    monkeypatch.setattr(disposable_postgres, "create_test_login", lambda candidate, server, login:
                        subprocess.CompletedProcess([], 101, "", "panicked: PGPASSWORD=synthetic-secret"))
    with pytest.raises(RuntimeError, match="test-role provisioning failed"):
        with replay.golden_postgres(tmp_path, Path("candidate")):
            pass
    err = capsys.readouterr().err
    assert "synthetic-secret" not in err and "test-login create failed (exit 101): panicked: PGPASSWORD=***" in err


def test_an_unconfirmed_stop_after_the_rows_fails_the_cleanup_phase(tmp_path, monkeypatch):
    mock_summary_replace(monkeypatch)
    @contextmanager
    def postgres(private, candidate):
        yield {"owned": "fixture"}
        raise RuntimeError("owned golden PostgreSQL in somewhere could not be confirmed stopped")
    monkeypatch.setattr(replay, "golden_postgres", postgres)
    monkeypatch.setattr(replay, "execute", lambda phase, *args, **kwargs: {
        "phase": phase, "exit_code": 0, "seconds": 0, "failed_cases": [], "diagnostic_errors": []})
    assert replay.run(plan(linux=["lease"], windows=["lease"]), Path("candidate"),
                      tmp_path / "private", tmp_path / "public") == 1
    text = (tmp_path / "public/summary.json").read_text()
    phases = {row["phase"]: row for row in json.loads(text)["phases"]}
    assert phases["golden-postgres"]["exit_code"] == 0 and phases["golden/lease"]["exit_code"] == 0
    assert phases["golden-postgres-cleanup"]["exit_code"] == 1
    assert phases["golden-postgres-cleanup"]["diagnostic_errors"] == ["owned PostgreSQL scope failed (RuntimeError)"]
    assert "somewhere" not in text


def test_precheck_runner_imports_nothing_from_the_package():
    """The golden PostgreSQL, the lease check and the replay are package-free,
    and nothing the runner starts names the package."""
    import ast
    source = Path(replay.__file__).read_text(encoding="utf-8")
    imports = [node for node in ast.walk(ast.parse(source)) if isinstance(node, (ast.Import, ast.ImportFrom))]
    names = [alias.name for node in imports if isinstance(node, ast.Import) for alias in node.names]
    names += [node.module or "" for node in imports if isinstance(node, ast.ImportFrom)]
    assert not [name for name in names if name.split(".")[0] == "pseudolife_memory"]
    assert "pseudolife_memory" not in source and "evals.rust_port" not in source


def test_the_golden_job_publishes_its_group(tmp_path, monkeypatch):
    mock_summary_replace(monkeypatch)
    monkeypatch.setattr(replay, "execute", lambda phase, *args, **kwargs: {
        "phase": phase, "exit_code": 0, "seconds": 0, "failed_cases": [], "diagnostic_errors": []})
    value = plan()
    public = tmp_path / "public"
    assert replay.run(value, Path("candidate"), tmp_path / "private", public / "goldens", only="goldens") == 0
    target = tmp_path / "job-summary"
    assert replay.main(["--plan-json", json.dumps(value), "--publish", "--only", "goldens",
                        "--public", str(public), "--job-summary", str(target)]) == 0
    report = json.loads((public / "report.json").read_text())
    assert [group["name"] for group in report["groups"]] == ["goldens"]
    markdown = target.read_text()
    assert "not run" not in markdown and "did not produce" not in json.dumps(report)
    assert "Golden replay" in markdown and "report only" not in markdown


def test_the_retired_judges_group_is_refused():
    with pytest.raises(SystemExit):
        replay.main(["--plan-json", json.dumps(plan()), "--publish", "--only", "judges",
                     "--public", "public"])


def test_a_job_with_nothing_selected_writes_no_summary(tmp_path):
    target = tmp_path / "job-summary"
    replay.publish(plan(linux=[], windows=[]), tmp_path / "public", target, only="goldens")
    assert json.loads((tmp_path / "public/report.json").read_text())["groups"] == []
    assert not target.exists()


def test_golden_failure_remains_fatal_in_the_required_group(tmp_path, monkeypatch):
    mock_summary_replace(monkeypatch)
    monkeypatch.setattr(replay, "execute", lambda phase, *args, **kwargs: {
        "phase": phase, "exit_code": 3, "seconds": 0, "failed_cases": ["doctor/case"], "diagnostic_errors": []})
    assert replay.run(plan(), Path("candidate"), tmp_path / "private",
                      tmp_path / "public", only="goldens") == 1
    summary = json.loads((tmp_path / "public/summary.json").read_text())
    assert [row["phase"] for row in summary["phases"]] == ["golden/doctor"]


def test_invalid_probe_records_are_not_presented_as_case_identifiers(tmp_path):
    public = tmp_path / "public"
    (public / "goldens").mkdir(parents=True)
    (public / "goldens/summary.json").write_text(json.dumps({"schema": 1, "phases": [
        {"phase": "golden/doctor", "exit_code": "private-invalid-value", "seconds": 0,
         "failed_cases": "not-a-list", "diagnostic_errors": []}]}))
    target = tmp_path / "job-summary"
    replay.publish(plan(), public, target)
    assert "private-invalid-value" not in target.read_text()
    assert "not run" in target.read_text()


def test_published_ids_are_exact_in_json_and_safe_in_markdown(tmp_path):
    public = tmp_path / "public"
    (public / "goldens").mkdir(parents=True)
    case = "case|<id>`"
    (public / "goldens/summary.json").write_text(json.dumps({"schema": 1, "phases": [
        {"phase": "golden/doctor", "exit_code": 1, "seconds": 0, "failed_cases": [case],
         "diagnostic_errors": [], "raw": "private stream omitted"}]}))
    target = tmp_path / "job-summary"
    replay.publish(plan(), public, target)
    report = (public / "report.json").read_text()
    assert json.loads(report)["groups"][0]["phases"][0]["failed_cases"] == [case]
    assert "private stream omitted" not in report
    assert "case\\|&lt;id&gt;&#96;" in target.read_text()
