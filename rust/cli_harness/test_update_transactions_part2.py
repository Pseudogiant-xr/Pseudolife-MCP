"""Fault-injected updater acceptance, part 2.

The second half of test_update_transactions.py by test function, split so
two parity jobs each run about half the hosted Windows time;
the shared fixture is update_transactions_support.py. The native side of
what the deleted frozen-updater tests checked runs from the host state that
updater left (``fixtures/python-updater-hosts.json``).
"""
from contextlib import contextmanager, suppress
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import threading
import time

import signal

import pytest

from .update_transactions_support import (
    SERVICE,
    CHECKOUT_SCHEMA_PLAN,
    ARCHIVED_PYTHON,
    _native_binary,
    _await_file,
    _program,
    host,
    run_arm,
    stages,
    _labels,
    _accepted,
    _rust_host,
    _postgres_differs,
    pg_stages,
    update_record,
    way_back_text,
)


@pytest.mark.parametrize("cut", ["original still running", "removed"])
def test_interrupted_compose_replacement_keeps_pre_import_recovery(tmp_path, cut):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, rust_published=True,
                     rust_only_release=True, interrupted_recreate=cut)
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.25.0", "--daemon-only", "--json", "--health-retries", "1"]
        first = run_arm(repo, env, binary, [*args, "--engine", "rust", "--rollback-tag", "original-fixture"])
        assert first.returncode == 1 and "daemon recreate failed" in first.stdout, first.stdout
        point = json.loads(first.stdout)["rollback"]
        assert point["tag"].endswith("original-fixture-pre-import")
        state = json.loads(state_path.read_text())
        state.update(calls=[], interrupted_recreate=None)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, [*args, "--rollback-tag", "retry-fixture"])
        assert result.returncode != 0, result.stdout
        assert Path(point["backup"]["dump"]).name in result.stdout, result.stdout
        if cut == "original still running":
            report = json.loads(result.stdout)
            steps = "\n".join(report["steps"])
            assert "The original daemon is still running" in steps
            assert "after 1 February 2027 may" in steps
            assert "pending-import" in steps and "then rerun the update" in steps
            assert "--pull never" in steps and "pseudolife-mcp restore" not in steps
            assert report["rollback"]["restore_required"] is False
        assert "backup" not in stages(json.loads(state_path.read_text()))


def _kill_at(binary, args, repo, env, mark):
    """Runs `update` and kills it (SIGKILL; TerminateProcess on Windows) once
    the fixture reached ``mark``."""
    with subprocess.Popen([binary, "update", *args], cwd=repo, env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as child:
        try:
            _await_file(mark, child)
        finally:
            if child.poll() is None:
                _kill_with_unstarted(child)
            out, _ = child.communicate(timeout=15)
    return out


def _kill_with_unstarted(child):
    """On Windows `update` creates each Docker command suspended and lets it
    run once it is in the update's job. A kill between the two leaves a command
    that never runs and holds the output's pipe open, so it is ended here."""
    if os.name != "nt":
        child.kill()
        return
    import psutil
    started = psutil.Process(child.pid).create_time()
    child.kill()
    child.wait(timeout=15)
    # psutil's children() refuses a parent that is gone. No other process can
    # get its ID while `child` holds it, and an older orphan started earlier.
    for left in psutil.process_iter(["ppid", "create_time"]):
        if left.info["ppid"] == child.pid and (left.info["create_time"] or 0) >= started:
            with suppress(psutil.NoSuchProcess):
                left.kill()


def _update_notes(env):
    return list((Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine").glob("update-in-progress-*"))


def _no_stray_files(env):
    engine = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine"
    stray = [p.name for p in engine.iterdir()
             if p.name.startswith((".", "docker-compose.engine-candidate-", "update-in-progress-"))]
    assert not stray, stray


@pytest.mark.parametrize("unattended", [False, True], ids=["attended", "unattended"])
@pytest.mark.parametrize("cut", ["health", "apps"])
def test_a_killed_update_is_finished_by_the_next_run(tmp_path, cut, unattended):
    # Issue #2740. Killed in the health wait, the replaced server was never
    # accepted and the next run refused its activation; killed in the apps'
    # step, the next run said that there was nothing to do.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state.update(wait_for_rust=cut == "health", native_hold=cut == "apps",
                     replacement_id="replaced-daemon", no_board_peer=True)
        state_path.write_text(json.dumps(state))
        # Without the client hand-off, which the stand-in cannot answer.
        _newer_release(env, state_path, version="0.21.1", protocols=())
        # An app that runs the client, so that there is one to update.
        (Path(env["HOME"]) / ".claude.json").write_text(json.dumps({"mcpServers": {"pseudolife-memory": {
            "type": "stdio", "command": env["PSEUDOLIFE_SHIM_LAUNCHER"], "args": []}}}))
        args = ["--tag", "0.21.1", "--json"]
        _kill_at(binary, [*args, "--health-retries", "50"], repo, env,
                 state_path.with_name("rust-health-requested" if cut == "health" else "native-requests.log"))
        activation = _labels(state_path)["org.pseudolife.activation"]
        assert (activation in _accepted(env).read_text()) == (cut == "apps")
        killed = update_record(env)
        assert killed["run"]["ended_at"] is None and killed["run"]["outcome"] is None, killed
        assert killed["run"]["server"] == ("accepted" if cut == "apps" else "replacing"), killed
        assert killed["run"]["step"] == ("apps" if cut == "apps" else "check"), killed
        assert (killed["way_back"]["from"], killed["way_back"]["to"]) == ("0.21.0", "0.21.1"), killed
        assert not Path(env["PSEUDOLIFE_SHIM_LAUNCHER"]).exists()
        assert len(_update_notes(env)) == 1
        assert "fixture-bearer" not in _update_notes(env)[0].read_text()
        # `--check` says so and changes nothing.
        checked = run_arm(repo, env, binary, ["--check", *args])
        assert "an unfinished update to 0.21.1 waits: run pseudolife-mcp update" in checked.stdout, checked.stdout
        assert len(_update_notes(env)) == 1
        state = json.loads(state_path.read_text())
        state.update(calls=[], wait_for_rust=False, native_hold=False)
        if cut == "apps":
            # A download that fails leaves that step for another run.
            state_path.write_text(json.dumps({**state, "native": {}}))
            failed = run_arm(repo, env, binary, [*args, "--health-retries", "1"])
            assert failed.returncode == 5, failed.stdout + failed.stderr
            assert len(_update_notes(env)) == 1
            if unattended:
                # What the failed step names, done by hand, ends it as well.
                state_path.write_text(json.dumps(state))
                note = _update_notes(env)[0]
                kept = note.read_bytes()
                by_hand = run_arm(repo, env, binary, ["--clients-only", *args])
                assert by_hand.returncode == 0, by_hand.stdout + by_hand.stderr
                assert not _update_notes(env)
                note.write_bytes(kept)
                Path(env["PSEUDOLIFE_SHIM_LAUNCHER"]).unlink()
        state_path.write_text(json.dumps(state))

        again = run_arm(repo, env, binary, [*args, "--health-retries", "1", *(["--unattended"] if unattended else [])])

        said = again.stdout
        if unattended:
            said += Path(env["PSEUDOLIFE_MCP_DATA_DIR"], "unattended-update.log").read_text(encoding="utf-8")
        assert again.returncode == 0, said + again.stderr
        repaired = "finished the server step of the unfinished update to 0.21.1: the new server is healthy"
        assert (repaired in said) == (cut == "health"), said
        assert "finishing the unfinished update to 0.21.1: the server is done, this computer's apps are left" in said, said
        assert stages(json.loads(state_path.read_text())) == []
        assert activation in _accepted(env).read_text()
        assert Path(env["PSEUDOLIFE_SHIM_LAUNCHER"]).exists(), said
        _no_stray_files(env)
        finished = update_record(env)
        assert finished["run"]["outcome"] == "updated" and finished["run"]["exit_code"] == 0, finished
        assert finished["run"]["id"] != killed["run"]["id"]
        assert finished["run"]["started_by"] == ("schedule" if unattended else "command"), finished
        assert finished["way_back"]["lines"] == killed["way_back"]["lines"], finished


def _commands(text):
    return [line for line in text.splitlines() if line and not line.startswith("#")]


def test_an_update_writes_down_what_it_did_and_the_way_back(tmp_path):
    # Issue #2956: the commands that bring the previous server back were only
    # on the terminal, and the next night's run that found nothing to do must
    # not take them away again.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, lambda state: (_rust_host(state, env),
                                         state.update(target_schema=59, no_board_peer=True)))
        args = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"]
        assert update_record(env) is None
        checked = run_arm(repo, env, binary, ["--check", "--tag", "0.21.1", "--json"])
        assert checked.returncode == 0 and "the commands are in" not in checked.stdout, checked.stdout
        assert update_record(env) is None
        first = run_arm(repo, env, binary, args)
        assert first.returncode == 0, first.stdout + first.stderr
        record, text = update_record(env), way_back_text(env)
        run, back = record["run"], record["way_back"]
        assert record["format"] == 1
        assert (run["started_by"], run["deploy"], run["from"], run["to"]) == ("command", "release", "0.21.0", "0.21.1")
        assert [step["name"] for step in run["steps"]] == ["prepare", "backup", "server", "check"], run
        assert (run["server"], run["outcome"], run["exit_code"]) == ("accepted", "updated", 0), run
        assert run["started_at"] <= run["ended_at"]
        backup = json.loads(first.stdout)["rollback"]["backup"]
        assert run["backup"]["file"] == Path(backup["dump"]).name
        assert back["schema_moved"] is True
        # The server's commands, then the bank's restore, each a line to paste.
        commands = _commands(text)
        assert commands == [line for line in back["lines"] if not line.startswith("#")]
        assert "up -d --no-deps" in commands[-2] and commands[-1].startswith("pseudolife-mcp restore "), commands
        assert Path(backup["dump"]).name in commands[-1]
        # The stand-in's PostgreSQL has a name of its own; the server has the usual one.
        assert commands[-1].endswith(" --container 'fixture-pg'"), commands
        # Both readers name the file, and it is there.
        checked = run_arm(repo, env, binary, ["--check", "--tag", "0.21.1", "--json"])
        line = next(s for s in json.loads(checked.stdout)["steps"] if "the commands are in" in s)
        assert "release 0.21.0 back" in line and Path(line.split("the commands are in ")[1]).is_file(), line
        doctor = subprocess.run([binary, "doctor"], env=env, cwd=repo, capture_output=True, text=True, timeout=60)
        assert json.dumps(line)[1:-1] in doctor.stdout, doctor.stdout + doctor.stderr

        # A run that finds nothing to do, and nightly runs that do nothing.
        again = run_arm(repo, env, binary, args)
        assert again.returncode in (0, 3), again.stdout + again.stderr
        idle = update_record(env)
        assert idle["run"]["outcome"] == "current" and idle["run"]["id"] != run["id"], idle
        assert idle["way_back"] == back and way_back_text(env) == text
        _edit(state_path, lambda state: state.update(no_board_peer=False))
        for tag, code in (("0.21.1", 3), ("0.21.2", 4)):
            nightly = run_arm(repo, env, binary, ["--unattended", "--tag", tag, "--json", "--health-retries", "1"])
            assert nightly.returncode == code, nightly.stdout + nightly.stderr
            assert update_record(env) == idle and way_back_text(env) == text

        # Somebody went back: the commands no longer apply, and nobody says so.
        _edit(state_path, lambda state: state.update(target_version="0.21.0"))
        checked = run_arm(repo, env, binary, ["--check", "--tag", "0.21.1", "--json"])
        assert "the commands are in" not in checked.stdout, checked.stdout
        # Nor does a doctor that has no login for the server.
        env.pop("PSEUDOLIFE_MCP_TOKEN")
        doctor = subprocess.run([binary, "doctor"], env=env, cwd=repo, capture_output=True, text=True, timeout=60)
        assert "BearerMissing" in doctor.stdout, doctor.stdout + doctor.stderr
        assert "the commands are in" not in doctor.stdout, doctor.stdout


def test_the_way_back_works_from_any_folder(tmp_path):
    # The terminal's own folder is gone with the terminal.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        _edit(state_path, lambda state: _rust_host(state, env))
        given = Path("ops/.env")
        assert (repo / given).is_file()
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                                             "--env-file", str(given)])
        assert result.returncode == 0, result.stdout + result.stderr
        named = re.findall(r"--env-file' '([^']+)'", "\n".join(_commands(way_back_text(env))))
        assert named and all(Path(name).is_absolute() and Path(name).is_file() for name in named), way_back_text(env)


def test_a_nightly_run_that_finds_the_server_down_is_written_down(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, lambda state: _rust_host(state, env))
        idle = run_arm(repo, env, binary, ["--tag", "0.21.0", "--daemon-only", "--json"])
        assert idle.returncode in (0, 3), idle.stdout + idle.stderr
        before = update_record(env)
        assert before["run"]["outcome"] == "current", before
        _edit(state_path, lambda state: state.update(health_offline=True))
        args = ["--unattended", "--tag", "0.21.1", "--json"]
        # Another run's record is left alone.
        with _held_update_lock(env):
            assert run_arm(repo, env, binary, args).returncode == 2
        assert update_record(env) == before
        nightly = run_arm(repo, env, binary, args)
        assert nightly.returncode == 2, nightly.stdout + nightly.stderr
        run = update_record(env)["run"]
        assert run["id"] != before["run"]["id"], run
        assert (run["started_by"], run["outcome"], run["exit_code"], run["server"]) == (
            "schedule", "refused", 2, "unchanged"), run
        assert run["ended_at"] is not None and run["message"], run


def test_the_note_of_a_cut_update_is_the_same_without_a_record(tmp_path):
    # The next run repairs a cut update from its note alone.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    notes = []
    for name in ("record", "no-record"):
        root = tmp_path / name
        root.mkdir()
        with host(root) as (repo, env, state_path):
            env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
            _edit(state_path, lambda state: (_rust_host(state, env), state.update(wait_for_rust=True)))
            folder = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine"
            in_the_way = []
            if notes:
                engine = notes[0][0].removeprefix("update-in-progress-").removesuffix(".json")
                in_the_way = [folder / f"update-run-{engine}.json", folder / f"way-back-{engine}.txt"]
                for path in in_the_way:
                    path.mkdir()
            _kill_at(binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "50"], repo, env,
                     state_path.with_name("rust-health-requested"))
            for path in in_the_way:
                path.rmdir()
            assert (update_record(env) is None) == bool(in_the_way)
            note, = _update_notes(env)
            body = json.loads(note.read_text(encoding="utf-8"))
            assert body.pop("updater")
            text = json.dumps(body, sort_keys=True).replace(json.dumps(str(root))[1:-1], "ROOT")
            notes.append((note.name, re.sub(r"[0-9a-f]{32}|\d{8}-\d{6}", "#", text)))
    assert notes[0] == notes[1]


@pytest.mark.parametrize("known", [True, False], ids=["named", "unnamed"])
def test_the_way_back_of_another_project_restores_that_projects_bank(tmp_path, known):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        for name in ("backup.sh", "backup.ps1"):
            (repo / "ops" / name).unlink(missing_ok=True)
        _edit(state_path, lambda state: state.update(target_schema=59))
        _edit(state_path, lambda state: state["running"].update(Name="/fixture-daemon-1" if known else ""))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune"])
        assert result.returncode == 0, result.stdout + result.stderr
        lines = [line for line in way_back_text(env).splitlines() if "restore --backup-file" in line]
        assert len(lines) == 1, lines
        # Without the names the command would take another bank, so it is no command.
        assert lines[0].startswith("pseudolife-mcp restore " if known else "# pseudolife-mcp restore "), lines
        if known:
            assert lines[0].endswith(" --container 'fixture-pg' --daemon-container 'fixture-daemon-1'"), lines


@pytest.mark.parametrize("damage", ["folder", "newer-format", "half", "unknown"])
def test_a_record_that_cannot_be_used_never_changes_what_an_update_does(tmp_path, damage):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        _edit(state_path, lambda state: _rust_host(state, env))
        name = hashlib.sha256(b"ENGINE:FIXTURE").hexdigest()[:12]
        path = _accepted(env).with_name(f"update-run-{name}.json")
        args = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"]
        if damage == "folder":
            path.mkdir()
        else:
            # A file with the access rights that an update gives it.
            _edit(state_path, lambda state: state.update(failure="pull"))
            assert run_arm(repo, env, binary, args).returncode != 0
            assert update_record(env)["run"]["outcome"] == "failed"
            _edit(state_path, lambda state: state.update(failure="", calls=[]))
            path.write_text({
                "newer-format": json.dumps({"format": 2, "seq": [], "run": 7}),
                "half": '{"format": 1, "seq": 5, "run": {"id": "ab',
                "unknown": json.dumps({"format": 1, "seq": 5, "new": 1, "run": {"outcome": "new", "new": []},
                                       "way_back": None}),
            }[damage])
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 0, result.stdout + result.stderr
        assert stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "up"]
        said = [s for s in json.loads(result.stdout)["steps"] if "could not write down" in s]
        assert len(said) == (damage == "folder"), said
        if damage == "folder":
            path.rmdir()
        else:
            assert update_record(env)["run"]["outcome"] == "updated"


@pytest.mark.parametrize("report", [True, False], ids=["reported", "silent"])
def test_the_record_is_closed_when_the_newer_releases_updater_did_not(tmp_path, report):
    # The stand-in knows nothing of the record, like an updater that died.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        _edit(state_path, lambda state: _rust_host(state, env))
        _newer_release(env, state_path, code=1, report="default" if report else None)
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--daemon-only", "--json"])
        assert result.returncode == 1, result.stdout + result.stderr
        run = update_record(env)["run"]
        assert (run["outcome"], run["exit_code"]) == ("failed", 1), run
        assert f"release {NEWER}'s updater ended with exit 1" in run["message"], run
        assert run["ended_at"] is not None


def test_an_updater_handed_a_run_goes_on_with_its_record(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    for given in ("c" * 32, None, "../not-an-id"):
        with host(tmp_path / str(len(given or ""))) as (repo, env, state_path):
            _edit(state_path, lambda state: _rust_host(state, env))
            with _held_update_lock(env) as holder:
                env["PSEUDOLIFE_UPDATE_HANDOFF"] = holder
                if given:
                    env["PSEUDOLIFE_UPDATE_HANDOFF_RUN"] = given
                result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
            assert result.returncode == 0, result.stdout + result.stderr
            run = update_record(env)["run"]
            assert run["outcome"] == "updated"
            assert (run["id"] == given) == (given == "c" * 32), run
            assert len(run["id"]) == 32


def test_a_server_that_fails_its_check_is_written_down_as_replaced(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "health") as (repo, env, state_path):
        _edit(state_path, lambda state: _rust_host(state, env))
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 1, result.stdout + result.stderr
        record = update_record(env)
        assert (record["run"]["outcome"], record["run"]["server"]) == ("failed", "replacing"), record
        assert record["run"]["message"].startswith("the update failed at the check of the new server; "), record
        assert _commands(way_back_text(env)), record


@pytest.mark.skipif(sys.platform not in ("linux", "darwin"), reason="ARM server updates on Linux and macOS")
def test_a_killed_update_to_the_arm_images_is_accepted_with_their_platform(tmp_path):
    # The next run accepts the server the killed one started, so what it
    # records has to name the same platform as that run would have.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    with host(tmp_path, arm=True) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state["arm"] = {"pseudolife-daemon-rust": "sha256:" + "1" * 64, "pseudolife-pg": "sha256:" + "2" * 64}
        state["config"]["services"]["pseudolife-pg"]["image"] = "ghcr.io/pseudogiant-xr/pseudolife-pg:18-0.21.1"
        state.update(wait_for_rust=True, replacement_id="replaced-daemon")
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.21.1", "--daemon-only", "--json"]
        _kill_at(binary, [*args, "--health-retries", "50"], repo, env, state_path.with_name("rust-health-requested"))
        activation = _labels(state_path)["org.pseudolife.activation"]
        assert activation not in _accepted(env).read_text()
        _edit(state_path, lambda state: state.update(calls=[], wait_for_rust=False))
        again = run_arm(repo, env, binary, [*args, "--health-retries", "1"])
        assert again.returncode == 0, again.stdout + again.stderr
        assert "finished the server step of the unfinished update to 0.21.1" in again.stdout, again.stdout
        service = json.loads(_accepted(env).read_text())["services"][SERVICE]
        assert service["labels"]["org.pseudolife.activation"] == activation
        assert service["platform"] == "linux/arm64", service
        assert stages(json.loads(state_path.read_text())) == []
        _no_stray_files(env)


def test_an_apps_step_that_failed_is_finished_by_the_next_run(tmp_path):
    # The server is on the new release, an app's download failed: the next run
    # said that there was nothing to do.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        _edit(state_path, lambda state: _rust_host(state, env))
        _newer_release(env, state_path, version="0.21.1", protocols=())
        (Path(env["HOME"]) / ".claude.json").write_text(json.dumps({"mcpServers": {"pseudolife-memory": {
            "type": "stdio", "command": env["PSEUDOLIFE_SHIM_LAUNCHER"], "args": []}}}))
        served = {}
        _edit(state_path, lambda state: (served.update(state["native"]), state.update(native={})))
        args = ["--tag", "0.21.1", "--json", "--health-retries", "1"]
        failed = run_arm(repo, env, binary, args)
        assert failed.returncode == 5, failed.stdout + failed.stderr
        assert "the daemon update itself succeeded" in failed.stdout, failed.stdout
        assert len(_update_notes(env)) == 1
        _edit(state_path, lambda state: state.update(calls=[], native=served))
        again = run_arm(repo, env, binary, args)
        assert again.returncode == 0, again.stdout + again.stderr
        assert "finishing the unfinished update to 0.21.1" in again.stdout, again.stdout
        assert stages(json.loads(state_path.read_text())) == []
        assert Path(env["PSEUDOLIFE_SHIM_LAUNCHER"]).exists(), again.stdout
        _no_stray_files(env)


def test_an_interrupted_update_is_repaired_before_a_newer_release_is_installed(tmp_path):
    # The note is for 0.21.1 and the run asks for another release: first the
    # repair, then an update of its own with its own backup.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state.update(wait_for_rust=True, replacement_id="replaced-daemon")
        state_path.write_text(json.dumps(state))
        args = ["--daemon-only", "--json"]
        _kill_at(binary, ["--tag", "0.21.1", *args, "--health-retries", "50"], repo, env,
                 state_path.with_name("rust-health-requested"))
        first = _labels(state_path)["org.pseudolife.activation"]
        state = json.loads(state_path.read_text())
        # Each container answers as the release it was made from.
        state.update(calls=[], wait_for_rust=False, replacement_id="replaced-again",
                     answers={"replaced-daemon": "0.21.1", "replaced-again": "0.21.2"})
        state_path.write_text(json.dumps(state))
        again = run_arm(repo, env, binary, ["--tag", "0.21.2", *args, "--health-retries", "1"])
        assert again.returncode == 0, again.stdout + again.stderr
        steps = "\n".join(json.loads(again.stdout)["steps"])
        # In this order: the repair, then the newer release's own backup and server.
        repaired = steps.find("finished the server step of the unfinished update to 0.21.1")
        assert 0 <= repaired < steps.find("recreating the daemon container"), steps
        assert "healthy. version=0.21.2" in steps, steps
        assert stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "up"]
        second = _labels(state_path)["org.pseudolife.activation"]
        assert second != first and second in _accepted(env).read_text()
        _no_stray_files(env)


def test_an_update_killed_while_postgresql_starts_is_settled_by_the_next_run(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, lambda state: (_postgres_differs(state, "starting"), state.update(pg_hash_always=True)))
        args = ["--tag", "0.21.1", "--daemon-only", "--json"]
        _kill_at(_native_binary(), [*args, "--health-retries", "100", "--health-delay-ms", "100"], repo, env,
                 state_path.with_name("pg-up-requested"))
        # It does not come up: the refusal has the command, nothing else moves.
        _edit(state_path, lambda state: state.update(calls=[]))
        stuck = run_arm(repo, env, _native_binary(), [*args, "--health-retries", "1", "--health-delay-ms", "1"])
        assert stuck.returncode == 1, stuck.stdout + stuck.stderr
        assert "stopped while it replaced PostgreSQL" in stuck.stdout, stuck.stdout
        assert "--force-recreate pseudolife-pg" in stuck.stdout, stuck.stdout
        assert pg_stages(json.loads(state_path.read_text())) == []
        # It is healthy now: the update goes on from there.
        _edit(state_path, lambda state: (state.update(calls=[]), state["postgres"].update(health="healthy")))
        again = run_arm(repo, env, _native_binary(), [*args, "--health-retries", "1"])
        assert again.returncode == 0, again.stdout + again.stderr
        state = json.loads(state_path.read_text())
        assert "pg-up" not in pg_stages(state) and "daemon-up" in pg_stages(state), pg_stages(state)
        _no_stray_files(env)


@pytest.mark.parametrize("held_lock", [False, True], ids=["unverified-rust", "busy-update"])
def test_unattended_does_not_accept_a_matching_version_after_unverified_rust_recreate(tmp_path, held_lock):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, rust_only_release=True,
                     no_board_peer=True, wait_for_rust=True)
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.25.0", "--json", "--health-retries", "1"]
        if held_lock:
            with subprocess.Popen([binary, "update", "--tag", "0.25.0", "--json", "--engine", "rust",
                                   "--health-retries", "50", "--rollback-tag", "original-fixture"],
                                  cwd=repo, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
                try:
                    _await_file(state_path.with_name("rust-health-requested"), child)
                    before = stages(json.loads(state_path.read_text()))
                    held = run_arm(repo, env, binary, [*args, "--unattended"])
                    assert held.returncode == 4, held.stdout + held.stderr
                    assert "held off: another pseudolife-mcp update, restore, backup or move is running" in held.stdout
                    assert "after 1 February 2027 may" not in held.stdout
                    assert not state_path.with_name("notices.jsonl").exists()
                    assert stages(json.loads(state_path.read_text())) == before
                finally:
                    if child.poll() is None:
                        child.kill()
                    child.communicate(timeout=15)
            return
        first = run_arm(repo, env, binary, [*args, "--engine", "rust", "--rollback-tag", "original-fixture"])
        assert first.returncode == 1 and "health gate" in first.stdout, first.stdout
        original = json.loads(first.stdout)["rollback"]["before_import"]["backup"]["dump"]
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"
        state = json.loads(state_path.read_text())
        state.update(calls=[], wait_for_rust=False)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, [*args, "--unattended"])
        assert result.returncode == 1, result.stdout + result.stderr
        assert Path(original).name in result.stdout, result.stdout
        assert "to roll back to the imported bank" in result.stdout, result.stdout
        assert "backup" not in stages(json.loads(state_path.read_text()))


@pytest.mark.parametrize("mode", ["attended", "unattended", "checkout"])
def test_rollback_then_update_retires_the_pending_import_pointer(tmp_path, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        original = state["running"]
        state.update(target_version="0.25.0", target_schema=59, wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--engine", "rust", "--tag", "0.25.0", "--json",
                                             "--health-retries", "1", "--rollback-tag", "original"])
        assert result.returncode == 1 and "health gate" in result.stdout, result.stdout
        rollback = json.loads(result.stdout)["rollback"]
        pointer = _accepted(env).parent / "pending-import"
        original_record = pointer.parent / f"import-{pointer.read_text()}.json"
        assert original_record.is_file()
        state = json.loads(state_path.read_text())
        original["Id"] = "restored-daemon"
        original["Config"]["Image"] = rollback["tag"]
        state.update(running=original, archived_python=False, deployed=False,
                     wait_for_bridge=False, imported=True, running_schema=59, calls=[])
        if mode == "attended":
            # An attended update that refuses (no Rust image for the target)
            # after the pointer check: the Python host is not updated in place.
            state["rust_published"] = False
            args = ["--tag", "0.21.0", "--json"]
        elif mode == "unattended":
            # Compose recreated the daemon from the base image after rollback.
            original.update(Id="replaced-daemon", Image="sha256:later-release")
            original["Config"]["Image"] = "pseudolife-daemon:0.21.0"
            args = ["--unattended", "--tag", "0.21.0", "--json"]
        else:
            # A validated checkout can select the same image under a new activation.
            original["Config"]["Image"] = "pseudolife-daemon-rust:checkout"
            state["target_version"] = "0.21.1"
            (repo / CHECKOUT_SCHEMA_PLAN).write_text(json.dumps({"schema_version": 59}), encoding="utf-8")
            labels = original["Config"]["Labels"]
            labels.update({"org.pseudolife.engine": "rust", "org.pseudolife.checkout": str(repo),
                           "org.pseudolife.activation": "c" * 32})
            selection = repo / "data/update-engine/docker-compose.engine.json"
            selection.parent.mkdir(parents=True)
            selection.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
            args = ["--json", "--daemon-only", "--health-retries", "1"]
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, args)
        assert "cannot verify the legacy import recovery record" not in result.stdout, result.stdout
        assert not pointer.exists()
        assert original_record.is_file()
        assert Path(rollback["backup"]["dump"]).is_file()
        if mode != "checkout":
            # Unattended: a Python host already at the newest release holds
            # for an attended move instead of reporting nothing to do.
            assert result.returncode == (4 if mode == "unattended" else 2), result.stdout
            assert "backup" not in stages(json.loads(state_path.read_text()))
        else:
            assert result.returncode == 0, result.stdout
            assert json.loads(result.stdout)["mode"] == "checkout", result.stdout
        state = json.loads(state_path.read_text())
        state["canonical_missing"] = True
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--engine", "rust", "--tag", "0.21.0", "--json"])
        assert result.returncode == 2 and "--engine requires a Docker host" in result.stdout, result.stdout


def test_bridge_resume_matches_the_bank_after_a_password_change(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        args = ["--engine", "rust", "--tag", "0.25.0", "--json", "--health-retries", "1"]
        first = run_arm(repo, env, binary, [*args, "--rollback-tag", "original"])
        assert first.returncode == 1 and "health gate" in first.stdout, first.stdout
        state = json.loads(state_path.read_text())
        new_url = "postgresql://fixture:rotated-fixture@pseudolife-pg:5432/fixture"
        state["running"]["Config"]["Env"][0] = "PSEUDOLIFE_MCP_DATABASE_URL=" + new_url
        state["config"]["services"][SERVICE]["environment"]["PSEUDOLIFE_MCP_DATABASE_URL"] = new_url
        state.update(calls=[], wait_for_bridge=False)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, args)
        report = json.loads(result.stdout)
        assert result.returncode == 0, result.stdout
        assert report["rollback"]["before_import"] == json.loads(first.stdout)["rollback"]


@pytest.mark.parametrize("different_bank", [False, True])
def test_prior_accepted_source_does_not_retire_an_unfinished_import(tmp_path, different_bank):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        original = state["running"]
        labels = original["Config"]["Labels"]
        labels.update({"org.pseudolife.engine": "rust", "org.pseudolife.release": "0.21.0",
                       "org.pseudolife.activation": "a" * 32})
        accepted = _accepted(env)
        accepted.parent.mkdir(parents=True)
        accepted.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
        state.update(target_version="0.25.0", target_schema=59, wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        first = run_arm(repo, env, binary, ["--engine", "rust", "--tag", "0.25.0", "--json",
                                            "--health-retries", "1", "--rollback-tag", "original"])
        assert first.returncode == 1 and "health gate" in first.stdout, first.stdout
        state = json.loads(state_path.read_text())
        original["Id"] = "replacement-with-prior-activation"
        state.update(running=original, archived_python=False, deployed=False, wait_for_bridge=False, calls=[])
        if different_bank:
            new_url = "postgresql://fixture:fixture@pseudolife-pg:5432/different"
            original["Config"]["Env"][0] = "PSEUDOLIFE_MCP_DATABASE_URL=" + new_url
            state["config"]["services"][SERVICE]["environment"]["PSEUDOLIFE_MCP_DATABASE_URL"] = new_url
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.0", "--daemon-only", "--json"])
        assert result.returncode != 0, result.stdout
        assert "pending-import" in result.stdout, result.stdout
        assert (accepted.parent / "pending-import").is_file()
        assert "backup" not in stages(json.loads(state_path.read_text()))


def test_bridge_resume_refuses_a_changed_effective_database_host(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        def set_host(state, addr):
            url = f"postgresql://fixture:fixture@pseudolife-pg:5432/fixture?hostaddr={addr}"
            state["running"]["Config"]["Env"][0] = "PSEUDOLIFE_MCP_DATABASE_URL=" + url
            state["config"]["services"][SERVICE]["environment"]["PSEUDOLIFE_MCP_DATABASE_URL"] = url
            state["pg_address"] = addr

        state = json.loads(state_path.read_text())
        set_host(state, "192.0.2.10")
        state.update(target_version="0.25.0", target_schema=59, wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        args = ["--engine", "rust", "--tag", "0.25.0", "--json", "--health-retries", "1"]
        first = run_arm(repo, env, binary, [*args, "--rollback-tag", "original"])
        assert first.returncode == 1 and "health gate" in first.stdout, first.stdout
        state = json.loads(state_path.read_text())
        set_host(state, "192.0.2.11")
        state.update(calls=[], wait_for_bridge=False)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, args)
        assert "cannot verify the legacy import recovery record" in result.stdout, result.stdout
        assert "after 1 February 2027 may" not in result.stdout
        assert "backup" not in stages(json.loads(state_path.read_text()))


def test_schema_56_without_weights_needs_no_counter_row_after_import(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "old_schema") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59,
                     counters_missing=True, rust_only_release=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--engine", "rust", "--tag", "0.25.0", "--json",
                                             "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


def test_resume_cannot_force_the_original_rollback_tag_onto_the_bridge(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(running_version="0.23.1", running_schema=59, target_version="0.25.0",
                     target_schema=59, wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        args = ["--engine", "rust", "--tag", "0.25.0", "--daemon-only", "--json",
                "--health-retries", "1"]
        first = run_arm(repo, env, binary, [*args, "--rollback-tag", "original"])
        assert first.returncode == 1 and "health gate" in first.stdout, first.stdout
        point = json.loads(first.stdout)["rollback"]
        state = json.loads(state_path.read_text())
        assert state["images"][point["tag"]] == point["image_id"]
        state.update(calls=[], wait_for_bridge=False)
        state_path.write_text(json.dumps(state))
        resumed = run_arm(repo, env, binary, [*args, "--rollback-tag", "original-pre-import",
                                               "--force-rollback-tag"])
        assert resumed.returncode != 0, resumed.stdout
        assert "reserved for the original pre-import rollback" in resumed.stdout, resumed.stdout
        assert json.loads(state_path.read_text())["images"][point["tag"]] == point["image_id"]


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("outcome", ["moved", "rust-leg-fails"])
def test_an_import_leg_update_moves_the_clients_once_after_the_rust_gate(tmp_path, native, outcome):
    # Codex (review of the merge): an ordinary update that defaults to Rust
    # through the import leg updated the clients in the Python leg, before
    # the Rust leg's gate, and again at the end.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(rust_published=True, rust_only_release=True, target_schema=59)
        state["import_stuck"] = outcome == "rust-leg-fails"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--json", "--health-retries", "1", "--rollback-tag", "pre-clients"])
        report = json.loads(result.stdout)
        client_steps = [s for s in report["steps"] if s.startswith("updating the client side")]
        if outcome == "moved":
            assert result.returncode == 0, result.stdout + result.stderr
            assert len(client_steps) == 1, report["steps"]
            # After the Rust leg's recreation, not between the legs.
            assert report["steps"].index(client_steps[0]) > max(
                i for i, s in enumerate(report["steps"]) if "recreating the daemon container" in s)
        else:
            assert result.returncode == 1, result.stdout + result.stderr
            assert client_steps == [], report["steps"]


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("failure", ["python-leg", "rust-leg"])
def test_a_failed_import_leg_of_a_defaulted_move_is_the_updates_error(tmp_path, native, failure):
    # Once the import leg starts, the host is changing: a failure in either
    # leg is the update's error in both updaters, never a fallback, and the
    # leg's own --engine python is not recorded as the operator's choice.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(rust_published=True, rust_only_release=True, target_schema=59)
        if failure == "python-leg":
            state["python_pull_fails"] = True
        else:
            state["import_stuck"] = True
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "pre-leg-failure"])
        assert result.returncode == 1, result.stdout + result.stderr
        assert "not moving to the rust daemon this time" not in result.stdout
        choice = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/engine-choice.json"
        assert not choice.exists(), choice.read_text()
        assert bool(json.loads(result.stdout)["rollback"]) == (failure == "rust-leg")
        assert (_labels(state_path) or {}).get("org.pseudolife.engine", "python") == "python"


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_an_unreadable_choice_record_no_longer_keeps_python(tmp_path, native):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_published"] = True
        state_path.write_text(json.dumps(state))
        # A directory where the file belongs: present, but unreadable as a choice.
        (Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/engine-choice.json").mkdir(parents=True)
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1", "--rollback-tag", "pre-unread"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert "cannot read the engine choice" in result.stdout
        assert "no recorded choice keeps it" in result.stdout
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_a_recorded_python_choice_no_longer_keeps_python(tmp_path, native):
    # An earlier --engine python left this record; the retirement overrides it
    # and says so.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        choice = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/engine-choice.json"
        choice.parent.mkdir(parents=True, exist_ok=True)
        choice.write_text('{"engine": "python"}\n')
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1", "--rollback-tag", "pre-kept"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert "recorded a Python daemon choice" in result.stdout and "no longer applies" in result.stdout
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("failure", ["pending_import", "old_schema"])
def test_release_rust_imports_legacy_counters_on_python_first(tmp_path, native, failure):
    # G2-K: the Rust daemon never reads memory_state/weights.pt. Update first
    # moves to the archived Python daemon, whose startup imports it.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, failure) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(rust_only_release=True, target_schema=59, list_images=True, pg_name="fixture-pg-1")
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--keep-rollbacks", "0"])
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        # The Rust image is pulled first, before the Python leg changes anything.
        assert stages(state) == ["pull", "pull", "backup", "tag", "up", "backup", "tag", "up"]
        pulled = [a[-1] for a in state["calls"] if a[:1] == ["pull"]]
        assert pulled == ["ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1",
                          ARCHIVED_PYTHON]
        assert "archived Python daemon 0.23.1" in result.stdout
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"
        # The original image's rollback survives beside the second leg's.
        rollback = json.loads(result.stdout)["rollback"]
        assert rollback["state"] == "tagged"
        assert rollback["before_import"]["state"] == "tagged"
        assert rollback["before_import"]["tag"].endswith("-pre-import")
        assert rollback["tag"] != rollback["before_import"]["tag"]
        assert rollback["before_import"]["tag"] in state["images"] and rollback["tag"] in state["images"]
        for slot in ("dump", "state_archive"):
            original = Path(rollback["before_import"]["backup"][slot])
            assert original.is_file() and original != Path(rollback["backup"][slot])
            assert original.parent.name == "pre-import"
        # Printed with --yes; the saved line asks. It names PostgreSQL's
        # container, whose ID a later update can replace.
        text = way_back_text(env)
        assert any(line.startswith("pseudolife-mcp restore --container 'fixture-pg-1' ")
                   for line in _commands(text)), text
        assert "--yes" not in text, text


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_rust_refuses_an_unreadable_schema_without_an_import_leg(tmp_path, native):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "unreadable_schema") as (repo, env, state_path):
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "nothing was deployed" in result.stdout
        assert "schema version is unreadable" in result.stdout
        state = json.loads(state_path.read_text())
        assert "backup" not in stages(state) and "up" not in stages(state)


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_rust_stops_on_python_when_the_import_does_not_happen(tmp_path, native):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(import_stuck=True, target_schema=59)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "pre-stuck"])
        # The Python leg changed the host, so this is a failure, not a refusal.
        assert result.returncode == 1, result.stdout + result.stderr
        assert "did not finish importing the bank's schema and CMS counters" in result.stdout
        assert json.loads(result.stdout)["rollback"]["restore_required"] is True
        assert "pseudolife-mcp restore --container " in result.stdout and "fixture-pg" in result.stdout
        state = json.loads(state_path.read_text())
        assert stages(state) == ["pull", "pull", "backup", "tag", "up"]
        assert _labels(state_path)["org.pseudolife.engine"] == "python"



@pytest.mark.parametrize(("detail", "diagnostic"), [
    ("could not download https://example.invalid/model?token=fixture-secret (DNS error)", "DNS error"),
    ("could not write '/home/private-operator/model file': No space left on device", "No space left on device"),
    ("model checksum mismatch for /home/private-operator/model: expected fixture-secret", "model checksum mismatch"),
])
def test_failed_provision_before_import_keeps_the_original_daemon(tmp_path, detail, diagnostic):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_schema=59, target_version="0.24.0", provision_exit=47)
        state["provision_stderr"] = "read-only file system\n" + "x" * 8192 + "\n" + detail + "\n"
        state_path.write_text(json.dumps(state))
        args = ["--engine", "rust", "--tag", "0.24.0", "--daemon-only", "--json", "--health-retries", "1",
                "--rollback-tag", "pre-stuck"]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 1, result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert not report["rollback"]
        message = "\n".join(report["steps"])
        assert "nothing was deployed" in message.lower()
        assert "exit 47" in message and diagnostic in message
        assert "starting model provision (stdout)" not in message
        assert "fixture-secret" not in message and "private-operator" not in message
        assert "read-only file system" not in message

        state = json.loads(state_path.read_text())
        assert not state["deployed"]
        assert not {"backup", "tag", "up"}.intersection(stages(state))
        state.update(calls=[], provision_exit=0)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert stages(state) == ["pull", "pull", "backup", "tag", "up", "backup", "tag", "up"]


def test_failed_rust_recreate_after_import_reports_attempt_and_original_rollback(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_schema=59, fail_rust_recreate=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json",
                          "--health-retries", "1", "--rollback-tag", "pre-stuck"])
        assert result.returncode == 1, result.stdout + result.stderr
        report = json.loads(result.stdout)
        message = "\n".join(report["steps"])
        assert "The bank import completed on the Python 0.23.1 bridge at schema v59." in message
        assert "The Rust replacement was attempted and its health could not be verified." in message
        assert "The pre-import backups and rollback point are available." in message
        assert "restore the host and bank from before the import" in message
        assert "pseudolife-mcp restore --container " in message
        assert "rerun the same update to finish" not in message


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_rust_import_leg_checks_the_disk_before_pulling(tmp_path, native):
    # The Rust image is pulled before the Python leg; the 8 GiB floor must
    # hold first, as it does before every other pull.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["low_disk"] = True
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "8 GiB" in result.stdout, result.stdout
        calls = json.loads(state_path.read_text())["calls"]
        assert not any(a[:1] == ["pull"] for a in calls), calls
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_rust_without_an_image_refuses_before_the_import_leg(tmp_path, native):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_pull_fails"] = True
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 1, result.stdout + result.stderr
        assert "nothing was changed" in result.stdout
        assert stages(json.loads(state_path.read_text())) == ["pull"]


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_rust_import_uses_distinct_rollback_tags_when_target_already_runs_on_python(tmp_path, native):
    # The Python daemon already runs the selected release, but the archived
    # daemon still imports the bank before the Rust image starts.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_version="0.21.0", target_schema=59)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.0", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "fixed"])
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert stages(state) == ["pull", "pull", "backup", "tag", "up", "backup", "tag", "up"]
        tags = [a[-1] for a in state["calls"] if a[:1] == ["tag"]]
        assert len(tags) == 2 and tags[0] != tags[1], tags
        assert tags[0].endswith("-fixed-pre-import") and tags[1].endswith("-fixed")
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


def test_native_release_rollback_supplies_required_compose_image_tag(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, "health") as (repo, env, state_path):
        env.pop("PSEUDOLIFE_IMAGE_TAG", None)
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json",
                                           "--health-retries", "1", "--health-delay-ms", "0", "--rollback-tag", "pre-fixture"])
        assert result.returncode == 1, result.stdout + result.stderr
        assert stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "up"]
        report = json.loads(result.stdout)
        assert report["rollback"]["state"] == "tagged"
        assert "PSEUDOLIFE_IMAGE_TAG=" in result.stdout
        assert "--pull never" in result.stdout


PYTHON_UPDATER_HOSTS = json.loads(
    (Path(__file__).with_name("fixtures") / "python-updater-hosts.json").read_text(encoding="utf-8"))["hosts"]


def _as_python_updater_left_it(state_path, round_name, platform=None):
    """Make the fixture host what the frozen Python updater left after one
    release round (``round_name``, captured in python-updater-hosts.json):
    its changed fixture state and the files it wrote under the data
    directory, byte for byte. The calls it made are not replayed; the next
    updater starts a fresh call log."""
    platform = platform or ("windows" if os.name == "nt" else "linux")
    captured = PYTHON_UPDATER_HOSTS[platform][round_name]
    home = state_path.parent
    spelled = json.dumps(str(home))[1:-1]
    state = json.loads(state_path.read_text())
    state.update(json.loads(json.dumps(captured["state"]).replace("{HOME}", spelled)))
    state_path.write_text(json.dumps(state))
    for relative, body in captured["files"].items():
        target = home / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        # Inside a JSON file the home is spelled as a JSON string's content.
        # Bytes, not text: the captured bodies keep the line endings the
        # updater wrote (CRLF on Windows), which a text write would double.
        target.write_bytes(body.replace("{HOME}", spelled if relative.endswith(".json") else str(home))
                           .encode("utf-8"))
    return captured


@pytest.mark.parametrize("env_file", [False, True], ids=["plain", "env-file"])
def test_release_update_adopts_a_stack_deployed_rust_daemon(tmp_path, env_file):
    # ops/docker-compose.stack.yml (Portainer, Dockge, Komodo) labels its Rust
    # daemon with the engine alone: no activation, release or checkout label,
    # and no accepted record. A release update takes it as a Rust host, records
    # its activation, and is not refused as an unfinished activation.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_published"] = True
        state["running"]["Config"]["Labels"]["org.pseudolife.engine"] = "rust"
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1", "--rollback-tag", "pre-stack"]
        if env_file:
            args += ["--env-file", str(repo / "ops/.env")]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 0, result.stdout + result.stderr
        assert "no valid accepted activation" not in result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        pulled = [a[-1] for a in state["calls"] if a[:1] == ["pull"]]
        assert pulled == ["ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1"], pulled
        assert stages(state) == ["pull", "backup", "tag", "up"], stages(state)
        labels = _labels(state_path)
        assert labels["org.pseudolife.engine"] == "rust" and labels["org.pseudolife.release"] == "0.21.1"
        accepted = json.loads(_accepted(env).read_text())["services"][SERVICE]["labels"]
        assert accepted["org.pseudolife.activation"] == labels["org.pseudolife.activation"]


@pytest.mark.parametrize("label", ["activation", "release"])
def test_a_labelled_unaccepted_rust_daemon_is_still_refused(tmp_path, label):
    # The near miss: a Rust daemon that carries an activation or a release
    # label came from update or an installer, and without its accepted record
    # it is an unfinished activation, refused as before.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_published"] = True
        labels = state["running"]["Config"]["Labels"]
        labels["org.pseudolife.engine"] = "rust"
        labels["org.pseudolife." + label] = "a" * 32 if label == "activation" else "0.21.0"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "no valid accepted activation" in result.stdout + result.stderr
        assert not stages(json.loads(state_path.read_text()))


@pytest.mark.parametrize("platform", ["linux", "windows"])
@pytest.mark.parametrize("round_name", ["engine-rust", "engine-rust-then-plain", "plain"])
def test_python_updater_host_files_are_written_byte_for_byte(tmp_path, platform, round_name):
    home = tmp_path / "home"
    home.mkdir()
    state_path = home / "fixture-state.json"
    state_path.write_text(json.dumps({"calls": []}))
    captured = _as_python_updater_left_it(state_path, round_name, platform)
    spelled = json.dumps(str(home))[1:-1]
    # A plain round writes no data files (its update lock is left out of the capture).
    assert bool(captured["files"]) is (round_name != "plain")
    for relative, body in captured["files"].items():
        expected = body.replace("{HOME}", spelled if relative.endswith(".json") else str(home))
        assert (home / relative).read_bytes() == expected.encode("utf-8"), relative
    if platform == "windows" and captured["files"]:
        assert any("\r\n" in body for body in captured["files"].values())
    assert not any("\r\r\n" in body for body in captured["files"].values())


def test_python_updater_host_capture_is_the_round_it_names():
    # Both platforms: each runs the replay cases with its own capture.
    assert sorted(PYTHON_UPDATER_HOSTS) == ["linux", "windows"]
    for rounds in PYTHON_UPDATER_HOSTS.values():
        assert sorted(rounds) == ["engine-rust", "engine-rust-then-plain", "plain"]
        rust, plain = rounds["engine-rust"], rounds["plain"]
        kept = rounds["engine-rust-then-plain"]
        assert "--engine" not in kept["args"]
        assert kept["state"]["running"]["Config"]["Labels"]["org.pseudolife.engine"] == "rust"
        assert rust["args"][:2] == ["--engine", "rust"] and "--engine" not in plain["args"]
        assert rust["state"]["running"]["Config"]["Labels"]["org.pseudolife.engine"] == "rust"
        assert "org.pseudolife.engine" not in plain["state"]["running"]["Config"]["Labels"]
        assert rust["state"]["deployed"] is plain["state"]["deployed"] is True


def test_native_updater_follows_the_python_updaters_rust_selection(tmp_path):
    """A plain native update keeps the Rust engine the Python updater chose."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        _as_python_updater_left_it(state_path, "engine-rust")
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--reinstall", "--daemon-only", "--json",
                                             "--health-retries", "1", "--rollback-tag", "pre-round-1"])
        assert result.returncode == 0, result.stdout + result.stderr
        # A real reinstall over the Python updater's host: backup, rollback
        # tag and a recreated daemon, in this run's own call log.
        assert stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "up"]
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


def test_native_updater_keeps_the_rust_a_python_update_kept(tmp_path):
    """A plain native update keeps the Rust engine a plain Python update kept
    (after its own --engine rust round)."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        _as_python_updater_left_it(state_path, "engine-rust-then-plain")
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--reinstall",
                                             "--daemon-only", "--json", "--health-retries", "1",
                                             "--rollback-tag", "pre-round-2"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "up"]
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


def test_native_updater_moves_the_python_host_a_plain_python_update_left(tmp_path):
    """The native updater completes over a host a plain Python update left,
    and moves it to Rust: the Python daemon is retired."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        _as_python_updater_left_it(state_path, "plain")
        args = ["--tag", "0.21.1", "--daemon-only", "--reinstall", "--json",
                "--health-retries", "1", "--rollback-tag", "pre-round-1"]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert stages(state) == ["pull", "backup", "tag", "up"]
        assert state["running"]["Config"]["Labels"]["org.pseudolife.engine"] == "rust"


@pytest.mark.parametrize("mode", ["release", "checkout"])
def test_plain_update_accepts_tokenless_host_and_scaffolded_env(tmp_path, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode=mode) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["config"]["services"][SERVICE]["environment"].pop("PSEUDOLIFE_MCP_TOKEN")
        state["running"]["Config"]["Env"] = [entry for entry in state["running"]["Config"]["Env"]
                                             if not entry.startswith("PSEUDOLIFE_MCP_TOKEN=")]
        state_path.write_text(json.dumps(state))
        if mode == "checkout":
            (repo / "ops/.env").unlink()
            (repo / "ops/.env.example").write_text("# PSEUDOLIFE_MCP_TOKEN=\n")
        args = ["--tag", "0.21.1", "--daemon-only"] if mode == "release" else [
            "--checkout", str(repo), "--no-test-login", "--no-cache-prune"]
        result = run_arm(repo, env, binary, [*args, "--json", "--health-retries", "1"])
        if mode == "release":
            # The explicit move names the same way out.
            explicit = run_arm(repo, env, binary, ["--engine", "rust", *args, "--json", "--health-retries", "1"])
            assert explicit.returncode == 2, explicit.stdout + explicit.stderr
            assert "--allow-auth-change" in explicit.stdout, explicit.stdout
            # The move to Rust needs a bearer, which only the explicit handover
            # adds; the Python daemon is left as it was.
            assert result.returncode == 2, result.stdout + result.stderr
            assert "the engine health gate needs bearer auth" in result.stdout
            assert "--allow-auth-change" in result.stdout
            assert not stages(json.loads(state_path.read_text()))
            return
        assert result.returncode == 0, result.stdout + result.stderr
        assert stages(json.loads(state_path.read_text()))[-2:] == ["tag", "up"]
        assert not (repo / "ops/.env").exists()


def test_plain_release_refuses_to_move_an_unhealthy_python_daemon(tmp_path):
    # The move reads the running bank first, so an unhealthy Python daemon is
    # left as it was (it used to be updated in place on Python).
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "stopped") as (repo, env, state_path):
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "does not answer healthy" in result.stdout and "docker start pseudolife-mcp-postgres" in result.stdout
        assert "was left as it was and nothing was deployed" in result.stdout
        assert "backup" not in stages(json.loads(state_path.read_text()))


@pytest.mark.parametrize("setup_reply,missing", [
    ('{"problem":null,"keys":[{"state":"active"}]}', False),
    ('{"problem":null,"keys":[]}', True),
    ('{"problem":null,"keys":null}', False),
    ('unreadable', False),
])
def test_maintainer_setup_check_uses_recreated_checkout_container(tmp_path, setup_reply, missing):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(setup_reply=setup_reply, replacement_id="second-project-new-daemon")
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--no-test-login", "--no-cache-prune", "--json", "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert ("passkeys are not set up" in result.stdout) is missing
        calls = json.loads(state_path.read_text())["calls"]
        checks = [args for args in calls if "pseudolife_memory.maintainer_setup" in args or "--host-state" in args]
        assert checks and all("second-project-new-daemon" in args for args in checks)
        assert not any("pseudolife-mcp-daemon" in args for args in calls)


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("container", [None, "second-project-daemon", "missing-daemon"])
def test_maintainer_setup_explicit_container_scope(tmp_path, native, container):
    binary = _native_binary() if native else None
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        command = [binary, "maintainer", "setup", "--check"]
        if container is not None:
            command += ["--container", container]
        result = subprocess.run(command, env=env, cwd=repo, capture_output=True, text=True, timeout=30)
        if container == "missing-daemon":
            assert result.returncode == 2
            assert "--container" in result.stderr and "docker ps" in result.stderr
        else:
            assert result.returncode == 0, result.stdout + result.stderr
            assert result.stdout == "maintainer passkeys: in place\n"
            assert result.stderr == ""
        calls = json.loads(state_path.read_text())["calls"]
        assert calls and all((container or "pseudolife-mcp-daemon") in args for args in calls)
        if container == "missing-daemon":
            assert not any(args[0] == "exec" for args in calls)


def test_native_unattended_rechecks_board_after_backup_before_tagging(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--unattended", "--tag", "0.21.1", "--json"])
        assert result.returncode == 4, result.stdout + result.stderr
        assert "active" in result.stdout
        assert stages(json.loads(state_path.read_text())) == ["pull", "backup"]


@pytest.mark.parametrize("run", ["attended", "already current", "unattended", "unattended after a cut",
                                 "unattended, already current", "clients only"])
def test_every_update_moves_an_old_extractors_model(tmp_path, run):
    """The step itself has its own tests (cli/extractor_model_tests.rs): here
    it stops at the copy, says why, and the update stands."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state["no_board_peer"] = True
        state["old_extractor"] = "running"
        state["config"]["services"]["pseudolife-extractor"] = {
            "image": "ghcr.io/ggml-org/llama.cpp:fixture",
            "volumes": [{"type": "volume", "source": "model", "target": "/extractor-model"}]}
        # An installer run that had to leave the extractor on the old image
        # started the daemon with this file, which would keep it there.
        kept = repo / "ops/docker-compose.keep-extractor.yml"
        kept.write_text("services: {}\n")
        state["running"]["Config"]["Labels"]["com.docker.compose.project.config_files"] += f",{kept}"
        if "current" in run or "cut" in run:
            state["running_version"] = "0.21.1"
        state_path.write_text(json.dumps(state))
        under_way = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "extractor-move"
        if "cut" in run:
            under_way.write_text("copying")
        args = ["--unattended"] if "unattended" in run else ["--clients-only"] if "clients" in run else ["--daemon-only"]
        result = run_arm(repo, env, binary, [*args, "--tag", "0.21.1", "--json", "--health-retries", "1"])
        report = json.loads(result.stdout)
        calls = json.loads(state_path.read_text())["calls"]
        copies = [i for i, call in enumerate(calls) if call[-1] == "copy"]
        if run in ("unattended, already current", "clients only"):
            # Nothing new to install, and no move under way.
            assert not copies, report
            return
        assert result.returncode == (3 if "cut" in run else 0), (report, result.stderr)
        assert len(copies) == 1, (report, calls)
        assert not [call for call in calls if str(kept) in call], calls
        # It said why it stopped, so no later run has to finish it.
        assert not under_way.exists()
        assert not [call for call in calls if call[0] == "compose" and "up" in call and call[-1] == "pseudolife-extractor"]
        if run in ("attended", "unattended"):
            deployed = [i for i, call in enumerate(calls) if call[0] == "compose" and "up" in call and call[-1] == SERVICE]
            assert deployed and deployed[0] < copies[0], calls
        [said] = [step for step in report["steps"] if "stays in the old image" in step]
        assert "fixture disk is small" in said and said.startswith("WARNING: "), said


def test_release_retains_original_project_directory_for_relative_mounts(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        override = repo / "ops/docker-compose.override.yml"
        override.write_text("services:\n  pseudolife-daemon:\n    volumes:\n      - ./config.yaml:/data/config.yaml:ro\n")
        (repo / "ops/config.yaml").write_text("fixture: true\n")
        state = json.loads(state_path.read_text())
        state["relative_mount"] = True
        state["running"]["Config"]["Labels"]["com.docker.compose.project.config_files"] += "," + str(override)
        state["running"]["Mounts"].append({"Type": "bind", "Source": str(repo / "ops/config.yaml"),
                                            "Destination": "/data/config.yaml", "RW": False})
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        for args in calls:
            if args[:1] == ["compose"] and ("config" in args or "up" in args):
                assert args[args.index("--project-directory") + 1] == str(repo / "ops")


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("layout", ["stack", "packaged", "old-archive"])
def test_release_keeps_a_stack_file_that_only_shares_a_shipped_name(tmp_path, native, layout):
    # A stack manager (Portainer: /data/compose/<id>/docker-compose.yml)
    # labels its own docker-compose.yml. Native release mode replaced every
    # file of a shipped name with the release archive's copy, losing that
    # stack's settings; only a packaged copy (a checkout's ops/) is replaced.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        labels = state["running"]["Config"]["Labels"]
        if layout == "stack":
            stack = tmp_path / "portainer/compose/12"
            stack.mkdir(parents=True)
            (stack / "docker-compose.yml").write_text("services:\n  pseudolife-daemon: {}\n")
            labels["com.docker.compose.project.config_files"] = str(stack / "docker-compose.yml")
            labels["com.docker.compose.project.working_dir"] = str(stack)
        if layout == "old-archive":
            # An archive an earlier run wrote under another home: still packaged.
            old = tmp_path / "old-home/.local/share/pseudolife-mcp/compose/0.21.0"
            old.mkdir(parents=True)
            for name in ("docker-compose.yml", "docker-compose.ghcr.yml"):
                (old / name).write_text("services:\n  pseudolife-daemon: {}\n")
            labels["com.docker.compose.project.config_files"] = ",".join(
                str(old / name) for name in ("docker-compose.yml", "docker-compose.ghcr.yml"))
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "pre-stack"])
        assert result.returncode == 0, result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        up = next(a for a in calls if a[:1] == ["compose"] and "up" in a)
        files = [up[i + 1] for i, v in enumerate(up[:-1]) if v == "-f"]
        bases = [v for v in files if Path(v).name == "docker-compose.yml"]
        ghcr = [v for v in files if Path(v).name == "docker-compose.ghcr.yml"]
        if layout == "stack":
            # The stack's own file, no second base beside it, and the image
            # overlay after it.
            assert bases == [str(stack / "docker-compose.yml")], files
            assert len(ghcr) == 1 and files.index(ghcr[0]) > files.index(bases[0]), files
        elif native:
            # A packaged copy is replaced by this release's verified archive.
            archive = Path(ghcr[0]).parent
            assert archive.name == "0.21.1" and archive.parent.name == "compose", files
            assert [Path(v) for v in bases] == [archive / "docker-compose.yml"], files
            assert files[0] == bases[0] and files.index(ghcr[0]) > files.index(bases[0]), files


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_refuses_when_a_labelled_override_beside_ops_is_missing(tmp_path, native):
    # Review (Opus): a missing override in a checkout's ops/ was exempt
    # because its directory looked packaged; only a shipped file's packaged
    # copy is the archive's to replace. The Python updater already refused.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        missing = repo / "ops/docker-compose.engine-local.yml"
        state["running"]["Config"]["Labels"]["com.docker.compose.project.config_files"] += "," + str(missing)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "docker-compose.engine-local.yml" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_refuses_when_a_stack_file_is_missing_on_this_host(tmp_path, native):
    # Portainer records /data/compose/<id>/docker-compose.yml, a path inside
    # its own container. The release's files would replace the stack's
    # configuration, so both updaters refuse before changing anything.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        labels = state["running"]["Config"]["Labels"]
        stack = tmp_path / "portainer-only/compose/12"
        labels["com.docker.compose.project.config_files"] = str(stack / "docker-compose.yml")
        labels["com.docker.compose.project.working_dir"] = str(repo / "ops")
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "unavailable on this host" in result.stdout and "Nothing was changed" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("engine", ["", "rust"])
def test_release_keeps_a_user_override_whose_name_looks_like_an_engine_overlay(tmp_path, native, engine):
    # A user's own Compose override named docker-compose.engine-*.yml beside
    # the project was dropped as if it were one of the updater's overlays,
    # losing its settings on recreation. Only the updater's own directory holds those.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        override = repo / "ops/docker-compose.engine-local.yml"
        override.write_text('services:\n  pseudolife-daemon:\n    environment:\n      FIXTURE_LOCAL: "1"\n')
        stale = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/docker-compose.engine-candidate-old.json"
        stale.parent.mkdir(parents=True, exist_ok=True)
        stale.write_text("{}")
        state = json.loads(state_path.read_text())
        state["running"]["Config"]["Labels"]["com.docker.compose.project.config_files"] += (
            "," + str(override) + "," + str(stale))
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1", "--rollback-tag", "pre-own"]
        if engine:
            args = ["--engine", engine, *args]
        result = run_arm(repo, env, binary if native else None, args)
        assert result.returncode == 0, result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        up = next(a for a in calls if a[:1] == ["compose"] and "up" in a)
        assert str(override) in up, up
        # The updater's own stale candidate is still never reused.
        assert str(stale) not in up, up


@pytest.mark.parametrize("mode", ["release", "checkout"])
def test_changed_mount_or_wrong_checkout_endpoint_refuses_before_backup(tmp_path, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode=mode) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["config"]["services"][SERVICE]["volumes"].append({
            "type": "bind", "source": str(repo / "bundle/config.yaml"), "target": "/data/config.yaml", "read_only": True})
        state["running"]["Mounts"].append({"Type": "bind", "Source": str(repo / "ops/config.yaml"),
                                            "Destination": "/data/config.yaml", "RW": False})
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.21.1"] if mode == "release" else ["--checkout", str(repo)]
        result = run_arm(repo, env, binary, [*args, "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "mount" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("rollback_state", ["kept", "none"])
def test_plain_checkout_unavailable_rollback_prints_recovery(tmp_path, rollback_state):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "health", "checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["images"] = {} if rollback_state == "none" else {"pseudolife-daemon:0.21.0": "sha256:unvalidated"}
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-backup", "--no-test-login",
                                            "--no-cache-prune", "--health-retries", "1"])
        assert result.returncode == 1, result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert report["rollback"]["state"] == rollback_state
        assert "docker compose" in result.stdout
        assert ("surviving rollback tag" if rollback_state == "kept" else "Restore the previous checkout") in result.stdout


def test_plain_checkout_allows_a_forwarded_health_endpoint(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["config"]["services"][SERVICE]["ports"][0]["published"] = "1"
        state_path.write_text(json.dumps(state))
        state["config"]["services"][SERVICE]["ports"][0]["host_ip"] = "0.0.0.0"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert stages(json.loads(state_path.read_text()))[-1] == "up"


@pytest.mark.parametrize("missing", ["missing_sums", "missing_bundle", "missing_checksum"])
def test_release_without_native_bundle_names_a_release_that_ships_one(tmp_path, missing):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state[missing] = True
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--reinstall", "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        # The retired Python updater is no longer offered (1 December 2026).
        assert "--tag a release that ships pseudolife-compose-" in result.stdout, result.stdout
        assert "Python updater" not in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("engine", ["python", "rust"])
def test_discovered_checkout_backup_policy_uses_effective_engine(tmp_path, engine):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "missing_state", "checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        labels = state["running"]["Config"]["Labels"]
        labels.update({"org.pseudolife.engine": engine, "org.pseudolife.checkout": str(repo),
                       "org.pseudolife.activation": "accepted-fixture"})
        state_path.write_text(json.dumps(state))
        accepted = repo / "data/update-engine" / ("docker-compose.engine.json" if engine == "rust" else "docker-compose.python-accepted.json")
        accepted.parent.mkdir(parents=True)
        accepted.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
        args = [] if engine == "rust" else ["--checkout", str(repo), "--no-test-login", "--no-cache-prune"]
        result = run_arm(repo, env, binary, [*args, "--json", "--health-retries", "1"])
        if engine == "rust":
            assert result.returncode != 0, result.stdout + result.stderr
            assert "state" in result.stdout
            # The Rust engine builds and provisions before its backup.
            assert stages(json.loads(state_path.read_text())) == ["tag", "build", "backup"]
        else:
            assert result.returncode == 0, result.stdout + result.stderr
            assert "continuing with the complete SQL dump" in result.stdout


def test_a_tokenless_python_activation_is_told_the_bearer_handover(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        labels = state["running"]["Config"]["Labels"]
        labels.update({"org.pseudolife.engine": "python", "org.pseudolife.release": "0.21.0",
                       "org.pseudolife.activation": "accepted-fixture"})
        state["config"]["services"][SERVICE]["environment"].pop("PSEUDOLIFE_MCP_TOKEN")
        state["running"]["Config"]["Env"] = [entry for entry in state["running"]["Config"]["Env"]
                                             if not entry.startswith("PSEUDOLIFE_MCP_TOKEN=")]
        state_path.write_text(json.dumps(state))
        accepted = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/docker-compose.release-accepted.json"
        accepted.parent.mkdir(parents=True)
        accepted.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        # An accepted Python activation no longer keeps Python, and the move
        # needs the bearer it lacks: the refusal names the handover.
        assert result.returncode == 2, result.stdout + result.stderr
        assert "the engine health gate needs bearer auth" in result.stdout
        assert "--allow-auth-change" in result.stdout
        assert _labels(state_path)["org.pseudolife.engine"] == "python"


def test_plain_checkout_refuses_a_container_from_another_project(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["running"]["Config"]["Labels"]["com.docker.compose.project"] = "other-project"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "project" in result.stdout and "engine verification" not in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


def test_release_with_native_bundle_is_not_rejected_by_version_cutoff(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["target_version"] = "0.21.0"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.0", "--reinstall", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr


@pytest.mark.parametrize("previous", ["bind", "volume"])
@pytest.mark.parametrize("replacement", ["tmpfs", "anonymous"])
def test_ephemeral_mount_cannot_replace_persistent_contents(tmp_path, previous, replacement):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        desired = {"type": "tmpfs" if replacement == "tmpfs" else "volume", "target": "/cache"}
        state["config"]["services"][SERVICE]["volumes"].append(desired)
        state["running"]["Mounts"].append({"Type": previous, "Destination": "/cache", "RW": False,
                                            "Source": "/persistent/cache", "Name": "persistent-cache" if previous == "volume" else ""})
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "/cache" in result.stdout and "restore" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("previous", ["tmpfs", "anonymous", "absent"])
@pytest.mark.parametrize("replacement", ["tmpfs", "anonymous"])
def test_ephemeral_mount_remains_safe_to_recreate(tmp_path, previous, replacement):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["config"]["services"][SERVICE]["volumes"].append({
            "type": "tmpfs" if replacement == "tmpfs" else "volume", "target": "/cache"})
        if previous != "absent":
            state["running"]["Mounts"].append({"Type": "tmpfs" if previous == "tmpfs" else "volume",
                                                "Name": "generated", "Source": "/docker/generated", "Destination": "/cache", "RW": True})
        if previous == "anonymous":
            state["running"]["HostConfig"] = {"Mounts": [{"Type": "volume", "Target": "/cache"}]}
            state["volume_inspections"] = {"generated": [{"Name": "generated", "Labels": {"com.docker.volume.anonymous": ""}}]}
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune", "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert stages(json.loads(state_path.read_text()))[-1] == "up"


@pytest.mark.parametrize("declared_named", [False, True], ids=["anonymous", "declared-named"])
def test_inherited_anonymous_volume_survives_second_update(tmp_path, declared_named):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        name = "a" * 64
        state = json.loads(state_path.read_text())
        state["config"]["services"][SERVICE]["volumes"].append({"type": "volume", "target": "/cache"})
        state["running"]["Mounts"].append({"Type": "volume", "Name": name,
            "Source": f"/var/lib/docker/volumes/{name}/_data", "Destination": "/cache", "RW": True})
        state["running"]["HostConfig"] = {"Mounts": [{"Type": "volume", "Target": "/cache"}]}
        state["volume_inspections"] = {name: [{"Name": name, "Labels": {"com.docker.volume.anonymous": ""}}]}
        state_path.write_text(json.dumps(state))
        args = ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune", "--health-retries", "1"]
        first = run_arm(repo, env, binary, args)
        assert first.returncode == 0, first.stdout + first.stderr
        state = json.loads(state_path.read_text())
        assert stages(state)[-1] == "up"
        # Docker's second-generation inspect names the inherited anonymous
        # volume even though Compose still declares only its destination.
        state["running"]["HostConfig"]["Mounts"][0]["Source"] = name
        if declared_named:
            state["config"]["volumes"]["cache"] = {"name": name}
        state["calls"] = []
        state_path.write_text(json.dumps(state))
        second = run_arm(repo, env, binary, args)
        assert second.returncode == (2 if declared_named else 0), second.stdout + second.stderr
        calls = stages(json.loads(state_path.read_text()))
        if declared_named:
            assert "/cache" in second.stdout and "restore" in second.stdout
            assert calls == []
        else:
            assert calls[-1] == "up"
            third = run_arm(repo, env, binary, args)
            assert third.returncode == 0, third.stdout + third.stderr
            assert stages(json.loads(state_path.read_text())).count("up") == 2


def test_nonexistent_release_does_not_recommend_another_updater(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(missing_sums=True, missing_release=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "9.9.9", "--daemon-only", "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "9.9.9" in result.stdout and "published" in result.stdout
        assert "Python updater" not in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("mode", ["checkout", "release", "engine"])
@pytest.mark.parametrize("evidence", ["external", "inspect-failed", "malformed", "wrong-name", "missing-name", "unresolved-named-set"])
def test_anonymous_mount_requires_docker_volume_provenance(tmp_path, mode, evidence):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode=mode) as (repo, env, state_path):
        name = "a" * 64
        state = json.loads(state_path.read_text())
        state["config"]["services"][SERVICE]["volumes"].append({"type": "tmpfs", "target": "/cache"})
        state["running"]["Mounts"].append({"Type": "volume", "Name": name,
            "Source": f"/var/lib/docker/volumes/{name}/_data", "Destination": "/cache", "RW": True})
        configured = {"Type": "volume", "Target": "/cache", "Source": name}
        state["running"]["HostConfig"] = {"Mounts": [configured]}
        record = {"Name": name, "Labels": {"com.docker.volume.anonymous": ""}}
        if evidence == "external":
            record["Labels"] = {}
        elif evidence == "inspect-failed":
            state["volume_inspect_failure"] = True
        elif evidence == "wrong-name":
            record["Name"] = "another-volume"
        elif evidence == "missing-name":
            state["running"]["Mounts"][-1].pop("Name")
            configured.pop("Source")
        elif evidence == "unresolved-named-set":
            state["config"]["volumes"]["unresolved"] = {}
            configured.pop("Source")
        state["volume_inspections"] = {name: {} if evidence == "malformed" else [record]}
        state_path.write_text(json.dumps(state))
        args = ["--json", "--daemon-only", "--health-retries", "1"]
        if mode == "release":
            args += ["--tag", "0.21.1"]
        else:
            args += ["--checkout", str(repo), "--no-test-login", "--no-cache-prune"]
            if mode == "engine":
                args += ["--engine", "rust"]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 2, result.stdout + result.stderr
        assert "/cache" in result.stdout and "declare" in result.stdout and "recreate" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


# The ownership order rule (cli::ownership, update/ownership.rs): probe
# first; repair the model cache if it needs it; a state volume the daemon
# account cannot use is backed up through the old container first and only
# then repaired; with no container able to read it, repaired then backed up.
def ownership_stages(state):
    """Every stage, with the ownership helpers named by what they do."""
    result = []
    for args in state["calls"]:
        if args[:1] == ["run"] and "--probe-access" in args:
            result.append("probe")
        elif args[:1] == ["run"] and "--list-root-owned" in args:
            roots = args[args.index("--list-root-owned") + 1:]
            result.append("list " + " ".join(roots))
        elif args[:1] == ["run"] and "--repair-ownership" in args:
            roots = args[args.index("--repair-ownership") + 1:]
            result.append("repair " + " ".join(roots))
        elif args[:1] == ["run"] and "check-config" in args:
            result.append("check-config")
        elif args[:1] == ["run"] and "provision" in args:
            result.append("provision")
        else:
            result.extend(stages({"calls": [args]}))
    return result


def ownership_host(tmp_path, mode, unusable=(), user="", running=True, models=False, failure=""):
    context = host(tmp_path, failure, mode)
    repo, env, state_path = context.__enter__()
    state = json.loads(state_path.read_text())
    state["ownership"] = {"unusable": [list(entry) for entry in unusable]}
    state["running"]["Config"]["User"] = user
    state["running"]["State"]["Running"] = running
    if models:
        state["running"]["Mounts"].append({"Type": "volume", "Name": "fixture-models", "Destination": "/models", "RW": True})
        state["running"]["Config"]["Env"].append("PSEUDOLIFE_DAEMON_MODELS_DIR=/models")
        # The project declares the same cache, so the mount identity holds.
        daemon = state["config"]["services"][SERVICE]
        daemon["volumes"].append({"type": "volume", "source": "models", "target": "/models"})
        daemon["environment"]["PSEUDOLIFE_DAEMON_MODELS_DIR"] = "/models"
        state["config"]["volumes"]["models"] = {"name": "fixture-models"}
        state["volume_inspections"]["fixture-models"] = [{"Name": "fixture-models"}]
    state_path.write_text(json.dumps(state))
    return context, repo, env, state_path


def ownership_args(mode, repo):
    common = ["--json", "--no-cache-prune", "--health-retries", "1", "--health-delay-ms", "0"]
    if mode == "release":
        return [*common, "--tag", "0.21.1", "--daemon-only"]
    if mode == "engine":
        # A checkout's engine selection: update::engine::deploy.
        return [*common, "--checkout", str(repo), "--no-test-login", "--engine", "rust"]
    return [*common, "--checkout", str(repo), "--no-test-login"]


def root_helpers(state):
    return [call for call in state["calls"] if "--cap-add" in call or "0:0" in call]


@pytest.mark.parametrize("mode", ["release", "checkout", "engine"])
def test_a_healthy_host_probes_before_any_change_and_runs_no_root_container_for_ownership(tmp_path, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, mode)
    try:
        result = run_arm(repo, env, binary, ownership_args(mode, repo))
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        seen = ownership_stages(state)
        # Only the image pull (which changes no volume) may come first.
        assert [s for s in seen if s != "pull"][0] == "probe", seen
        assert seen.count("probe") == 1 and not any(s.startswith("repair") for s in seen), seen
        assert root_helpers(state) == []
        probe = next(call for call in state["calls"] if "--probe-access" in call)
        assert probe[probe.index("--user") + 1] == "10001:10001"
        assert probe[probe.index("--cap-drop") + 1] == "ALL"
        assert "--read-only" in probe and probe[probe.index("--network") + 1] == "none"
        assert not (Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "ownership-repair").exists()
    finally:
        context.__exit__(None, None, None)


def test_a_model_cache_is_listed_repaired_and_reprobed_and_the_state_is_untouched(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, "release", unusable=[("0", "/models/m")], models=True)
    try:
        result = run_arm(repo, env, binary, ownership_args("release", repo))
        assert result.returncode == 0, result.stdout + result.stderr
        seen = ownership_stages(json.loads(state_path.read_text()))
        # The pull and the schema check change nothing and come first; the
        # undo list is written before the change, which is reprobed.
        start = seen.index("probe")
        assert seen.index("pull") < start, seen
        assert seen[start:start + 4] == ["probe", "list /models", "repair /models", "probe"], seen
        assert seen.index("repair /models") < seen.index("backup"), seen
        assert "repair /data" not in seen and "list /data" not in seen
        logs = list((Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "ownership-repair").iterdir())
        assert [log.name.endswith("-models.log") for log in logs] == [True]
        assert logs[0].read_text().endswith("0:0\t/models/m\n")
        assert "model volume" in result.stdout and str(logs[0]).replace("\\", "\\\\") in result.stdout
    finally:
        context.__exit__(None, None, None)


@pytest.mark.parametrize("mode", ["release", "checkout", "engine"])
def test_an_unusable_state_volume_is_backed_up_through_the_old_container_before_its_repair(tmp_path, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, mode, unusable=[("0", "/data/old")])
    try:
        result = run_arm(repo, env, binary, ownership_args(mode, repo))
        assert result.returncode == 0, result.stdout + result.stderr
        seen = ownership_stages(json.loads(state_path.read_text()))
        assert seen.count("backup") == 1, seen
        assert seen.index("probe") < seen.index("backup") < seen.index("list /data") < seen.index("repair /data") < seen.index("up"), seen
        # The repair is followed by its own probe, which found nothing left.
        assert seen[seen.index("repair /data") + 1] == "probe", seen
        log = next((Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "ownership-repair").iterdir())
        assert log.read_text().endswith("0:0\t/data/old\n")
        assert "state volume" in result.stdout
    finally:
        context.__exit__(None, None, None)


@pytest.mark.parametrize("user,running,first", [("10001:10001", True, "repair /data"), ("", False, "backup"),
                                                  ("10001:10001", False, "backup")])
def test_state_only_a_running_daemon_account_container_holds_is_repaired_before_the_backup(tmp_path, user, running, first):
    """A running container that already is the daemon account cannot archive
    root's files: repair, then back up. A stopped one is archived through
    the uid-0 read-only state helper first, as on a root-run host."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, "checkout", unusable=[("0", "/data/old")], user=user, running=running)
    try:
        result = run_arm(repo, env, binary, ownership_args("checkout", repo))
        assert result.returncode == 0, result.stdout + result.stderr
        seen = ownership_stages(json.loads(state_path.read_text()))
        assert "repair /data" in seen and "backup" in seen, seen
        other = "backup" if first == "repair /data" else "repair /data"
        assert seen.index(first) < seen.index(other), seen
    finally:
        context.__exit__(None, None, None)


@pytest.mark.parametrize("mode", ["release", "checkout"])
def test_a_second_failed_probe_refuses_with_the_path_and_changes_nothing_more(tmp_path, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    # uid 999 owns it: a repair of uid-0 entries cannot help.
    context, repo, env, state_path = ownership_host(tmp_path, mode, unusable=[("999", "/data/theirs")])
    try:
        result = run_arm(repo, env, binary, ownership_args(mode, repo))
        assert result.returncode != 0, result.stdout + result.stderr
        assert "/data/theirs" in result.stdout and "Give it to 10001:10001" in result.stdout
        assert "nothing was deployed" in result.stdout
        seen = ownership_stages(json.loads(state_path.read_text()))
        # Nothing root-owned to list: no chown helper, only the probe again.
        after = seen[seen.index("list /data") + 1:]
        assert after == ["probe"], seen
        assert "repair /data" not in seen
        assert seen.index("backup") < seen.index("list /data"), seen
    finally:
        context.__exit__(None, None, None)


def test_no_backup_with_an_unusable_state_volume_refuses_before_any_repair(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, "release", unusable=[("0", "/data/old"), ("0", "/models/m")], models=True)
    try:
        # A Rust host: on a Python one --no-backup is refused before this guard.
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, [*ownership_args("release", repo), "--no-backup"])
        assert result.returncode != 0, result.stdout + result.stderr
        assert "--no-backup" in result.stdout and "/data/old" in result.stdout
        state = json.loads(state_path.read_text())
        assert ownership_stages(state) == ["pull", "probe"]
        assert root_helpers(state) == []
    finally:
        context.__exit__(None, None, None)


def test_a_state_archive_that_cannot_be_made_stops_before_the_repair(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, "checkout", unusable=[("0", "/data/old")], failure="missing_state")
    try:
        for name in ("backup.sh", "backup.ps1"):
            (repo / "ops" / name).unlink(missing_ok=True)
        result = run_arm(repo, env, binary, ownership_args("checkout", repo))
        assert result.returncode != 0, result.stdout + result.stderr
        assert "ownership was not repaired" in result.stdout or "state volume backup" in result.stdout
        state = json.loads(state_path.read_text())
        assert not any(s.startswith("repair") for s in ownership_stages(state))
        assert root_helpers(state) == []
    finally:
        context.__exit__(None, None, None)


@pytest.mark.parametrize("code", [127, 70, 1])
def test_a_probe_that_cannot_run_refuses_before_anything_changes(tmp_path, code):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, "release")
    try:
        state = json.loads(state_path.read_text())
        state["ownership"]["probe_code"] = code
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ownership_args("release", repo))
        assert result.returncode != 0, result.stdout + result.stderr
        assert "cannot check whether the daemon account can use its volumes" in result.stdout
        state = json.loads(state_path.read_text())
        assert ownership_stages(state) == ["pull", "probe"]
        # The failed helper is removed by its name.
        probe = next(call for call in state["calls"] if "--probe-access" in call)
        assert ["rm", "-f", "-v", probe[probe.index("--name") + 1]] in state["calls"]
    finally:
        context.__exit__(None, None, None)
TUNNEL_OWNER = "PseudolifeTunnelOwner:" + "3c3b30db37fcc1368d48917c2405a0b06b94add3faba142553cb8649e81527d7"


def _python_client_with_tunnel_service(env):
    """A machine on the Python client: its stable launcher is the Python
    selector, Claude Code runs it, and `tunnel service install` registered a
    systemd user unit for profile `dot` (issue #1632). Returns the launcher
    and the unit."""
    home = Path(env["HOME"])
    launcher = Path(env["PSEUDOLIFE_SHIM_LAUNCHER"])
    launcher.write_text("#!/bin/sh\n# Python selector fixture\nexit 0\n")
    launcher.chmod(0o755)
    (home / ".claude.json").write_text(json.dumps(
        {"mcpServers": {"pseudolife-memory": {"type": "stdio", "command": str(launcher), "args": []}}}))
    unit = home / ".config/systemd/user/pseudolife-tunnel-dot.service"
    unit.parent.mkdir(parents=True)
    unit.write_text(f"# {TUNNEL_OWNER}\n[Unit]\nDescription=Optional Pseudolife MCP tunnel (dot)\n[Service]\n"
                    f"ExecStart=\"{launcher}\" \"tunnel\" \"run\" \"--profile\" \"dot\"\nRestart=on-failure\n"
                    "RestartSec=5\n[Install]\nWantedBy=default.target\n")
    # The host chose the Python daemon, so an update to the running release
    # has nothing to do.
    choice = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/engine-choice.json"
    choice.parent.mkdir(parents=True, exist_ok=True)
    choice.write_text('{"engine": "python"}\n')
    return launcher, unit


@pytest.mark.skipif(sys.platform != "linux", reason="the systemd user unit is the Linux registration")
@pytest.mark.parametrize("clients_only", [False, True], ids=["release", "clients-only"])
def test_a_registered_tunnel_service_keeps_the_python_client_and_changes_nothing(tmp_path, clients_only):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        launcher, unit = _python_client_with_tunnel_service(env)
        before = {p: p.read_bytes() for p in (launcher, unit, Path(env["HOME"]) / ".claude.json")}
        args = ["--tag", "0.21.1", "--health-retries", "1", "--rollback-tag", "pre-tunnel"]
        if clients_only:
            args = ["--clients-only", *args]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 2, result.stdout + result.stderr
        out = result.stdout + result.stderr
        assert "this machine runs the Python client and a tunnel is registered to start by itself through it, so the client was not moved" in out, out
        assert "pseudolife-mcp tunnel run" not in out, out
        assert "the native client retired the tunnel command, so it cannot run or remove that registration." in out, out
        assert "pseudolife-mcp tunnel prints the rest of the cleanup" in out, out
        assert ("cannot run " "a tunnel yet") not in out, out
        assert f"systemd user unit {unit}" in out, out
        assert "Nothing was changed" in out, out
        assert stages(json.loads(state_path.read_text())) == [], "no pull, backup or recreate"
        assert {p: p.read_bytes() for p in before} == before, "launcher, unit and registration are byte-identical"
        assert not Path(env["PSEUDOLIFE_SHIM_RUNTIMES"]).exists(), "no runtime was installed"


@pytest.mark.skipif(sys.platform != "linux", reason="the systemd user unit is the Linux registration")
def test_an_update_with_nothing_to_do_is_not_refused_for_a_tunnel_service(tmp_path):
    # The running daemon already is the release and nothing else changes:
    # the client steps never run, so the launcher would not move (Codex).
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        _python_client_with_tunnel_service(env)
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.0", "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert "nothing to do" in result.stdout, result.stdout
        assert "stays on the Python client" not in result.stdout + result.stderr


@contextmanager
def _client_machine(tmp_path):
    """A disposable client machine: no Docker, a loopback daemon that
    answers only /health with release 0.21.1 (a client update reads the
    daemon's release first), and every path the native client reads under
    its own home."""
    class Health(BaseHTTPRequestHandler):
        def do_GET(self):
            body = json.dumps({"status": "ok", "version": "0.21.1"}).encode()
            self.send_response(200 if self.path == "/health" else 404)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Health)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    home = tmp_path / "client-home"
    home.mkdir()
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("PSEUDOLIFE_", "XDG_", "CLAUDE_", "CODEX_"))}
    env.update(HOME=str(home), USERPROFILE=str(home), PATH=os.environ.get("PATH", ""),
               CODEX_HOME=str(home / "codex"),
               PSEUDOLIFE_DOCKER=str(home / "no-docker-here"),
               PSEUDOLIFE_MCP_DATA_DIR=str(home / "data"),
               PSEUDOLIFE_MCP_DAEMON_URL=f"http://127.0.0.1:{server.server_address[1]}",
               # Never the real release: past the guard a download is a 404.
               PSEUDOLIFE_RELEASE_BASE_URL=f"http://127.0.0.1:{server.server_address[1]}",
               PSEUDOLIFE_RELEASE_API_BASE_URL=f"http://127.0.0.1:{server.server_address[1]}/releases/tags",
               PSEUDOLIFE_SHIM_RUNTIMES=str(home / "runtimes"),
               PSEUDOLIFE_SHIM_LAUNCHER=str(home / "bin/pseudolife-mcp"))
    Path(env["PSEUDOLIFE_SHIM_LAUNCHER"]).parent.mkdir(parents=True)
    try:
        yield env
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


@pytest.mark.parametrize("unattended", [False, True], ids=["attended", "unattended"])
def test_a_server_the_docker_in_use_does_not_have_is_told_and_the_apps_are_updated(tmp_path, unattended):
    # Issue #2766: the server answers here, and Docker has no container of it.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    from rust.ci import release_assets
    with host(tmp_path) as (repo, env, state_path):
        del env["PSEUDOLIFE_KEEP_VOLUMES"]
        state = json.loads(state_path.read_text())
        state["canonical_missing"] = True
        state_path.write_text(json.dumps(state))
        args, code = ["--tag", "0.21.1"], 0
        if unattended:
            # The scheduled run of an installed client, already at the
            # server's release: exit 3, nothing to do.
            packed = release_assets.package(Path(binary), "0.21.0", _platform_target(), tmp_path / "own")
            sums = tmp_path / "own/SHA256SUMS"
            sums.write_text(f"{hashlib.sha256(packed.read_bytes()).hexdigest()}  {packed.name}\n")
            installed = subprocess.run([binary, "runtime", "install", "--archive", str(packed), "--sha256sums",
                                        str(sums), "--version", "0.21.0", "--json"],
                                       env=env, cwd=repo, capture_output=True, text=True, timeout=60)
            assert installed.returncode == 0, installed.stdout + installed.stderr
            runtimes = Path(env["PSEUDOLIFE_SHIM_RUNTIMES"])
            binary, = (str(p) for p in runtimes.glob("[0-9]*/pseudolife-mcp*"))
            args, code = ["--unattended"], 3
        result = run_arm(repo, env, binary, [*args, "--json"])
        assert result.returncode == code, result.stdout + result.stderr
        report = json.loads(result.stdout)
        told = [step for step in report["steps"] if "was not updated: the Docker in use here has no container" in step]
        assert len(told) == 1 and env["PSEUDOLIFE_MCP_DAEMON_URL"] not in told[0], report["steps"]
        assert report["tier"] == "client"
        if not unattended:
            assert report["ok"] and report["clients"]["ok"], report
            volumes = [step for step in report["steps"] if "Bank volumes" in step]
            assert volumes == [
                "Bank volumes: no bank was confirmed through Docker. "
                "This update can check only the selected engine, if available"
            ]
        # It only looked: no container was changed.
        _only_probes(state_path)


@pytest.mark.skipif(sys.platform != "linux", reason="the systemd user unit is the Linux registration")
def test_a_client_machine_with_a_tunnel_service_stays_on_the_python_client(tmp_path):
    # The update bridge's usual target: a client machine on the Python client.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _client_machine(tmp_path) as env:
        launcher, unit = _python_client_with_tunnel_service(env)
        before = launcher.read_bytes()
        result = subprocess.run([binary, "update", "--clients-only", "--tag", "0.21.1"], env=env, cwd=tmp_path,
                                capture_output=True, text=True, timeout=60)
        assert result.returncode == 2, result.stdout + result.stderr
        out = result.stdout + result.stderr
        assert "this machine runs the Python client and a tunnel is registered to start by itself through it, so the client was not moved" in out, out
        assert "first remove the autostart, then rerun it with PSEUDOLIFE_SHIM_ENGINE=native in front of it;" in out, out
        assert "PSEUDOLIFE_SHIM_ENGINE=python" not in out, out
        assert f"pseudolife-mcp tunnel service remove --profile dot). Registered: systemd user unit {unit}" in out, out
        assert launcher.read_bytes() == before
        assert not Path(env["PSEUDOLIFE_SHIM_RUNTIMES"]).exists()
        # The same machine with the unit removed moves on past the guard.
        unit.unlink()
        moved = subprocess.run([binary, "update", "--clients-only", "--tag", "0.21.1"], env=env, cwd=tmp_path,
                               capture_output=True, text=True, timeout=60)
        assert "this machine runs the Python client and a tunnel is registered to start by itself through it" not in moved.stdout + moved.stderr, moved.stdout + moved.stderr


@pytest.mark.skipif(sys.platform != "linux", reason="the systemd user unit is the Linux registration")
def test_runtime_install_refuses_the_move_before_reading_its_archive(tmp_path):
    # What both native installers run; they refuse on exit 3.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _client_machine(tmp_path) as env:
        launcher, _unit = _python_client_with_tunnel_service(env)
        (Path(env["HOME"]) / ".claude.json").unlink()   # the installer moves with no registration
        before = launcher.read_bytes()
        probe = subprocess.run([binary, "runtime", "install", "--check"], env=env, cwd=tmp_path,
                               capture_output=True, text=True, timeout=60)
        assert probe.returncode == 3, probe.stdout + probe.stderr
        assert "the native client retired the tunnel command, so it cannot run or remove that registration." in probe.stderr
        missing = tmp_path / "never-read"
        result = subprocess.run([binary, "runtime", "install", "--archive", str(missing / "a.tar.gz"),
                                 "--sha256sums", str(missing / "SHA256SUMS"), "--version", "0.21.1"],
                                env=env, cwd=tmp_path, capture_output=True, text=True, timeout=60)
        assert result.returncode == 3, result.stdout + result.stderr
        assert "runtime install refused: this machine runs the Python client and a tunnel is registered to start by itself through it, so the client was not moved" in result.stderr
        assert "first remove the autostart, then rerun the installer;" in result.stderr
        assert "PSEUDOLIFE_SHIM_ENGINE=python" not in result.stderr
        assert launcher.read_bytes() == before
        assert not Path(env["PSEUDOLIFE_SHIM_RUNTIMES"]).exists()


@pytest.mark.skipif(sys.platform != "linux", reason="the systemd user unit is the Linux registration")
def test_the_unit_under_home_is_found_when_userprofile_points_elsewhere(tmp_path):
    # A WSL session may export a Windows USERPROFILE beside HOME; the Python
    # client wrote the unit under HOME, so the guard reads it there.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _client_machine(tmp_path) as env:
        launcher, unit = _python_client_with_tunnel_service(env)
        elsewhere = tmp_path / "windows-profile"
        elsewhere.mkdir()
        env = {**env, "USERPROFILE": str(elsewhere),
               # The layout follows its own override, as the installers set it.
               "PSEUDOLIFE_SHIM_LAUNCHER": str(launcher)}
        # The registration is read where runtime::home() looks: USERPROFILE.
        (elsewhere / ".claude.json").write_text((Path(env["HOME"]) / ".claude.json").read_text())
        result = subprocess.run([binary, "update", "--clients-only", "--tag", "0.21.1"], env=env, cwd=tmp_path,
                                capture_output=True, text=True, timeout=60)
        assert result.returncode == 2, result.stdout + result.stderr
        assert f"Registered: systemd user unit {unit}" in result.stdout + result.stderr


@pytest.mark.skipif(sys.platform != "linux", reason="the systemd user unit is the Linux registration")
def test_an_unattended_update_with_a_tunnel_service_updates_the_daemon_alone(tmp_path):
    # The daemon is not left behind every night for a client-side service:
    # the scheduled run deploys exactly as --daemon-only would, leaves the
    # client on Python, and says why in its output, its log and its notice.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        launcher, unit = _python_client_with_tunnel_service(env)
        before = launcher.read_bytes()
        state = json.loads(state_path.read_text())
        state["no_board_peer"] = True  # an idle board: the unattended run proceeds
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        env["PSEUDOLIFE_SHIM_ENGINE"] = "native"
        result = run_arm(repo, env, binary, ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1",
                                             "--rollback-tag", "pre-tunnel"])
        out = result.stdout + result.stderr
        assert result.returncode == 0, out
        observed = stages(json.loads(state_path.read_text()))
        assert "tag" in observed and observed[-1] == "up", observed
        assert launcher.read_bytes() == before, "the client was not moved"
        assert not Path(env["PSEUDOLIFE_SHIM_RUNTIMES"]).exists(), "no shim runtime was installed"
        assert "updating the client side" not in out, out
        assert '"shim"' not in result.stdout and '"plugin"' not in result.stdout, result.stdout
        warning = "this machine runs the Python client and a tunnel is registered to start by itself through it, so this unattended run updates the daemon alone and leaves the client as it is"
        assert warning in out, out
        assert "clients not moved: a tunnel autostart service keeps this machine on the Python client" in out, out
        assert "Start a new session to run on the new shim runtime" not in out, out
        log = (Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "unattended-update.log").read_text()
        assert warning in log and f"systemd user unit {unit}" in log, log
        assert out.count("after 1 February 2027 may") >= 2


def test_unattended_python_host_at_the_newest_release_holds(tmp_path):
    # Nothing newer to deploy is not "nothing to do" on a Python host: the
    # Python daemon is retired, so the scheduled run asks for the attended move.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        state.update(target_version="0.21.0", no_board_peer=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--unattended", "--tag", "0.21.0", "--json"])
        assert result.returncode == 4, result.stdout + result.stderr
        assert not stages(json.loads(state_path.read_text()))
        notice, = [json.loads(line) for line in state_path.with_name("notices.jsonl").read_text().splitlines()]
        assert "The Python daemon is retired" in notice, notice
        # The near miss: a Rust host at the newest release has nothing to do.
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--unattended", "--tag", "0.21.0", "--json"])
        assert result.returncode == 3, result.stdout + result.stderr


def test_an_inconclusive_rust_manifest_probe_leaves_the_move_to_the_pull(tmp_path):
    # `docker manifest inspect` that cannot ask (a registry proxy only the
    # engine has) is not "not published": the move goes on, and the pull
    # decides. A conclusive "manifest unknown" is refused (the unpublished row).
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(rust_published=False, rust_manifest_denied=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                                             "--rollback-tag", "pre-probe"])
        assert result.returncode == 0, result.stdout + result.stderr
        pulled = [a[-1] for a in json.loads(state_path.read_text())["calls"] if a[:1] == ["pull"]]
        assert pulled == ["ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1"], pulled
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


# --- The full hand-off (full-update-v1) --------------------------------------
# A release-mode update whose target is newer than the running updater runs
# the whole update with the target's own updater. The built binary cannot be
# both releases, so these rows serve a "newer release" whose client is a
# native stand-in (a compiled execv wrapper on POSIX, the distlib launcher on
# Windows) running STAND_IN, which records what it was handed and answers as
# the newer code; the rows that need the real binary as the child start it
# with the hand-off markers themselves.
NEWER = "9.0.0"
FULL_PROTOCOLS = ("client-handoff-v1", "full-update-v1")
STAND_IN_C = r'''#include <unistd.h>
int main(int argc, char **argv) {
    char *args[argc + 2];
    args[0] = PYTHON;
    args[1] = SCRIPT;
    for (int i = 1; i < argc; i++) args[i + 1] = argv[i];
    args[argc + 1] = 0;
    execv(PYTHON, args);
    return 127;
}
'''
STAND_IN = r'''import json, os, pathlib, signal, sys, time
cfg = json.loads(pathlib.Path(__file__).with_suffix(".json").read_text())
args = sys.argv[1:]
if args == ["update", "--native-capability"]:
    print("pseudolife-mcp native-update-v1")
    sys.exit(0)
if args == ["update", "--client-handoff-protocols"]:
    print(cfg["version"])
    print(" ".join(cfg["protocols"]))
    sys.exit(0)
record = {"argv": args, "pid": os.getpid(),
          "handoff": os.environ.get("PSEUDOLIFE_UPDATE_HANDOFF"),
          "report_env": os.environ.get("PSEUDOLIFE_UPDATE_HANDOFF_REPORT"),
          "stdin_tty": bool(sys.stdin) and sys.stdin.isatty()}
data = pathlib.Path(os.environ["PSEUDOLIFE_MCP_DATA_DIR"])
pid_file = data / "update.lock.pid"
record["lock_pid"] = pid_file.read_text().strip() if pid_file.exists() else None
with open(data / "update.lock", "a+b") as lock:
    try:
        if os.name == "nt":
            import msvcrt
            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
            msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(lock, fcntl.LOCK_UN)
        record["lock_held"] = False
    except OSError:
        record["lock_held"] = True
out = pathlib.Path(cfg["record"])
deliveries = None
def save(**more):
    if deliveries is not None:
        # One byte per signal the kernel delivered, even when Python ran one
        # handler for two: how often this process was signalled.
        try:
            more["deliveries"] = len(os.read(deliveries, 64))
        except BlockingIOError:
            more["deliveries"] = 0
    with out.open("a", encoding="utf-8") as f:
        f.write(json.dumps({**record, **more}) + "\n")
def stop(signum, frame):
    # The child owns its cleanup: it outlasts the 5 s a killing parent allows.
    time.sleep(cfg.get("cleanup", 0))
    save(signal=signum, cleaned=True)
    if cfg.get("die_by_signal"):
        signal.signal(signum, signal.SIG_DFL)
        os.kill(os.getpid(), signum)
    sys.exit(128 + signum)
if cfg.get("wait_for"):
    deliveries, wakeup = os.pipe()
    os.set_blocking(deliveries, False)
    os.set_blocking(wakeup, False)
    signal.set_wakeup_fd(wakeup, warn_on_full_buffer=False)
    for signum in (signal.SIGINT, signal.SIGTERM):
        signal.signal(signum, stop)
    pathlib.Path(cfg["wait_for"] + ".ready").write_text(str(os.getpid()))
    deadline = time.monotonic() + 60
    while not os.path.exists(cfg["wait_for"]) and time.monotonic() < deadline:
        time.sleep(0.02)
if cfg.get("prompt"):
    print(cfg["prompt"], flush=True)
    record["answer"] = sys.stdin.readline().strip()
if cfg.get("leaves"):
    # A program that stays, as a detached helper of a real one does: it has
    # every descriptor that this process inherited. It ends by itself once
    # the file `leaves` is there, or after some minutes, and says so beside it.
    import subprocess
    subprocess.Popen(["/bin/sh", "-c", 'n=0; while [ ! -e "$0" ] && [ $n -lt 2400 ]; do sleep 0.1; n=$((n+1)); done; '
                      ': > "$0.ended"', cfg["leaves"]], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                     stderr=subprocess.DEVNULL, start_new_session=True, close_fds=False)
save()
if cfg.get("killed"):
    os.kill(os.getpid(), signal.SIGKILL)
print(f"fixture {cfg['version']} updater: the newer code ran the daemon step", flush=True)
if cfg.get("report") is not None and record["report_env"]:
    pathlib.Path(record["report_env"]).write_text(json.dumps(cfg["report"]))
sys.exit(cfg.get("exit", 0))
'''


def _platform_target():
    import platform
    machine = platform.machine().lower()
    arm = machine in ("arm64", "aarch64")
    if sys.platform.startswith("linux"):
        return "aarch64-unknown-linux-gnu" if arm else "x86_64-unknown-linux-gnu"
    if sys.platform == "darwin":
        return "aarch64-apple-darwin" if arm else "x86_64-apple-darwin"
    return "x86_64-pc-windows-msvc"


def _stand_in(directory):
    if os.name == "nt":
        return _program(directory / "stand-in", STAND_IN)
    compiler = shutil.which("cc") or shutil.which("gcc") or shutil.which("clang")
    if not compiler:
        pytest.skip("a C compiler builds the native stand-in")
    source = directory / "stand-in.py"
    source.write_text(STAND_IN, encoding="utf-8")
    (directory / "stand-in.c").write_text(STAND_IN_C)
    binary = directory / "stand-in"
    subprocess.run([compiler, "-o", str(binary), f'-DPYTHON="{sys.executable}"', f'-DSCRIPT="{source}"',
                    str(directory / "stand-in.c")], check=True, capture_output=True, timeout=120)
    return binary


def _newer_release(env, state_path, version=NEWER, protocols=FULL_PROTOCOLS, code=0, report="default",
                   archive="ok", **behaviour):
    """Publish `version` with a stand-in client at PSEUDOLIFE_NATIVE_ARCHIVE_URL."""
    from rust.ci import release_assets
    home = Path(env["HOME"])
    work = home / f"release-{version}"
    work.mkdir()
    binary = _stand_in(work)
    if report == "default":
        report = {"mode": "release", "tier": "docker", "target": version, "ok": code == 0, "exit_code": code,
                  "steps": [f"fixture {version} updater: the newer code ran the daemon step"],
                  "from_the_newer_release": {"kept": True}}
    (work / "stand-in.json").write_text(json.dumps(
        {"version": version, "protocols": list(protocols), "exit": code, "report": report,
         "record": str(home / "child-runs.jsonl"), **behaviour}))
    if archive == "not-native":
        binary = work / "notes.txt"
        binary.write_text("not an executable\n")
    packed = release_assets.package(binary, version, _platform_target(), work / "assets")
    digest = hashlib.sha256(packed.read_bytes()).hexdigest()
    if archive == "tampered":
        digest = hashlib.sha256(b"another archive").hexdigest()
    sums = work / "assets/SHA256SUMS"
    sums.write_text(f"{digest}  {packed.name}\n")
    state = json.loads(state_path.read_text())
    state["native"] = {"SHA256SUMS": str(sums)}
    if archive != "missing":
        state["native"][packed.name] = str(packed)
    state_path.write_text(json.dumps(state))
    env["PSEUDOLIFE_NATIVE_ARCHIVE_URL"] = env["PSEUDOLIFE_MCP_DAEMON_URL"] + "/native"
    return work


def _child_runs(env):
    path = Path(env["HOME"]) / "child-runs.jsonl"
    return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []


def _native_requests(env):
    path = Path(env["HOME"]) / "native-requests.log"
    return path.read_text().split() if path.exists() else []


def _client_untouched(env):
    """No runtime installed, no launcher written, no staging folder left."""
    runtimes = Path(env["PSEUDOLIFE_SHIM_RUNTIMES"])
    entries = sorted(p.name for p in runtimes.iterdir()) if runtimes.exists() else []
    assert entries in ([], [".staged"]), entries
    if (runtimes / ".staged").exists():
        assert not list((runtimes / ".staged").iterdir()), "a staging folder outlived the run"
    assert not Path(env["PSEUDOLIFE_SHIM_LAUNCHER"]).exists()


def _only_probes(state_path):
    """The parent's own Docker calls before a hand-off are read-only probes
    (tier, labels); anything else means this run's code went on."""
    calls = json.loads(state_path.read_text())["calls"]
    # Which engine it is names the record's file.
    others = [c for c in calls if c[:2] != ["inspect", "-f"] and c != ["info", "--format", "{{.ID}}"]]
    assert not others, others


def _version(binary):
    return subprocess.run([binary, "version"], capture_output=True, text=True, timeout=30).stdout.split()[1]


@contextmanager
def _held_update_lock(env):
    """The update lock as an updater that handed off holds it, with its pid."""
    data = Path(env["PSEUDOLIFE_MCP_DATA_DIR"])
    data.mkdir(parents=True, exist_ok=True)
    with open(data / "update.lock", "a+b") as lock:
        if os.name == "nt":
            import msvcrt
            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        (data / "update.lock.pid").write_text(f"{os.getpid()}\n")
        try:
            yield str(os.getpid())
        finally:
            if os.name == "nt":
                lock.seek(0)
                msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)


@pytest.mark.parametrize("shape", ["plain", "json", "daemon-only", "unattended", "result-file"])
def test_a_newer_release_runs_the_whole_update_with_its_own_updater(tmp_path, shape):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state["no_board_peer"] = True
        state_path.write_text(json.dumps(state))
        code = {"json": 5, "result-file": 3}.get(shape, 0)
        _newer_release(env, state_path, code=code)
        args = {"plain": [], "json": ["--json"], "daemon-only": ["--daemon-only"],
                "unattended": ["--unattended", "--json"],
                "result-file": ["--unattended", "--result-file", str(tmp_path / "result")]}[shape]
        if shape in ("unattended", "result-file"):
            env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        result = run_arm(repo, env, binary, ["--tag", NEWER, *args])
        assert result.returncode == code, result.stdout + result.stderr
        run, = _child_runs(env)
        # The user's arguments, the target pinned, never the result file.
        assert run["argv"] == ["update", "--tag", NEWER, *[a for a in args if a not in
                                                          ("--result-file", str(tmp_path / "result"))]], run
        # It borrows the lock this process holds (the pid it was given is the
        # holder's), so it is a hand-off child and never hands off again.
        assert run["lock_held"] and run["handoff"] == run["lock_pid"] and run["handoff"].isdigit(), run
        # This run made no daemon decision of its own, before or after the child.
        _only_probes(state_path)
        _client_untouched(env)
        if "--json" in args:
            report = json.loads(result.stdout)   # one document: the child's, this run's steps first
            assert report["steps"][0].startswith(f"release {NEWER} is newer than this updater"), report["steps"]
            assert f"fixture {NEWER} updater: the newer code ran the daemon step" in report["steps"]
            assert report["from_the_newer_release"] == {"kept": True}
            assert report["exit_code"] == code
        elif shape == "result-file":
            assert (tmp_path / "result").read_text() == f"{code}\n"
        else:
            assert f"==> release {NEWER} is newer than this updater" in result.stdout
            assert f"fixture {NEWER} updater: the newer code ran the daemon step" in result.stdout
        if shape in ("unattended", "result-file"):
            log = (Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "unattended-update.log").read_text()
            assert f"release {NEWER} is newer than this updater" in log, log


@pytest.mark.parametrize("case", ["same-version", "older", "no-protocol"])
def test_no_full_hand_off_to_the_same_version_an_older_one_or_a_client_without_the_protocol(tmp_path, case):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        version = {"same-version": _version(binary), "older": "0.21.1", "no-protocol": NEWER}[case]
        _newer_release(env, state_path, version=version,
                       protocols=("client-handoff-v1",) if case == "no-protocol" else FULL_PROTOCOLS)
        result = run_arm(repo, env, binary, ["--tag", version, "--daemon-only", "--json", "--health-retries", "1"])
        report = json.loads(result.stdout)
        assert _child_runs(env) == [], result.stdout
        assert not any("is newer than this updater" in s for s in report["steps"]), report["steps"]
        if case == "no-protocol":
            assert report["steps"][0] == (f"release {NEWER}'s client predates running the whole update itself; this "
                                          f"update continues with {_version(binary)}'s code"), report["steps"]
            # This run's own release deploy took the target (only it sets it).
            assert report["target"] == NEWER, report
        else:
            # Nothing is fetched for a target that is not newer.
            assert _native_requests(env) == [], result.stdout
        _client_untouched(env)


@pytest.mark.parametrize("archive", ["tampered", "missing", "not-native"])
def test_a_client_that_cannot_be_fetched_or_checked_leaves_the_update_to_this_code(tmp_path, archive):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        _newer_release(env, state_path, archive=archive)
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--daemon-only", "--json", "--health-retries", "1"])
        report = json.loads(result.stdout)
        notes = [s for s in report["steps"] if f"release {NEWER}'s client" in s]
        assert len(notes) == 1 and notes[0] == report["steps"][0], report["steps"]
        assert notes[0].startswith(f"could not fetch release {NEWER}'s client"), notes
        assert notes[0].endswith(f"this update continues with {_version(binary)}'s code"), notes
        assert "\n" not in notes[0]
        assert {"tampered": "checksum mismatch", "missing": "returned 404",
                "not-native": "no native executable"}[archive] in notes[0], notes
        assert _child_runs(env) == []
        # The update went on, on this code: its release deploy took the target.
        assert report["target"] == NEWER, report
        _client_untouched(env)


@pytest.mark.parametrize("report", [True, False], ids=["its-report", "no-report"])
def test_a_failing_child_is_the_result_and_nothing_runs_after_it(tmp_path, report):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        _newer_release(env, state_path, code=1, report="default" if report else None)
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--daemon-only", "--json"])
        assert result.returncode == 1, result.stdout + result.stderr
        assert len(_child_runs(env)) == 1
        document = json.loads(result.stdout)
        assert document["ok"] is False and document["exit_code"] == 1
        if not report:
            assert any(f"release {NEWER}'s updater ended with exit 1 without writing its report" in s
                       for s in document["steps"]), document["steps"]
        # This run's own code never followed the child's failure.
        _only_probes(state_path)
        _client_untouched(env)


def test_a_run_handed_the_update_never_hands_off_again(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        _newer_release(env, state_path)
        # The marker alone, with the lock free: only it can stop a hand-off
        # here (the lock borrow is the unattended row's).
        env["PSEUDOLIFE_UPDATE_HANDOFF"] = str(os.getpid())
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--daemon-only", "--json", "--health-retries", "1"])
        report = json.loads(result.stdout)
        assert _native_requests(env) == [], result.stdout
        assert _child_runs(env) == []
        assert not any("is newer than this updater" in s for s in report["steps"]), report["steps"]
        # It ran on its own code: its release deploy took the target.
        assert report["target"] == NEWER, report


@pytest.mark.parametrize("marked", [True, False], ids=["handed", "near-miss-unmarked"])
def test_an_unattended_child_borrows_the_lock_and_still_holds_an_engine_change(tmp_path, marked):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["no_board_peer"] = True
        state_path.write_text(json.dumps(state))
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        with _held_update_lock(env) as holder:
            if marked:
                env["PSEUDOLIFE_UPDATE_HANDOFF"] = holder
            result = run_arm(repo, env, binary, ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1"])
        assert result.returncode == 4, result.stdout + result.stderr
        busy = "another pseudolife-mcp update, restore, backup or move is running" in result.stdout
        assert busy != marked, result.stdout
        state = json.loads(state_path.read_text())
        assert not stages(state), stages(state)
        if marked:
            # Past the lock, the child's own engine rule holds the Python host.
            notice, = [json.loads(line) for line in state_path.with_name("notices.jsonl").read_text().splitlines()]
            assert "The Python daemon is retired" in notice, notice


def test_clients_only_keeps_the_client_hand_off(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        _newer_release(env, state_path)
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--clients-only", "--json"])
        assert "is newer than this updater" not in result.stdout
        assert not [run for run in _child_runs(env) if "--clients-only" not in run["argv"]], _child_runs(env)
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("attended", [False, True], ids=["unattended", "attended"])
def test_a_daemon_already_at_the_target_hands_off_only_an_attended_update(tmp_path, attended):
    # The daemon runs the target and this client is older: an unattended run
    # has no daemon step to hand over (and a daemon-only host would fetch the
    # client every night for nothing), so it reports nothing to do on this
    # code; an attended run still gets the target's own logic.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state.update(running_version=NEWER, no_board_peer=True)
        state_path.write_text(json.dumps(state))
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _newer_release(env, state_path)
        args = ["--tag", NEWER, "--json"] if attended else ["--unattended", "--tag", NEWER, "--json"]
        result = run_arm(repo, env, binary, args)
        if attended:
            assert result.returncode == 0, result.stdout + result.stderr
            run, = _child_runs(env)
            assert run["argv"] == ["update", *args], run
        else:
            assert result.returncode == 3, result.stdout + result.stderr
            assert _child_runs(env) == [] and _native_requests(env) == []
            assert "nothing to do" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


def _terminal_session(argv, env, cwd):
    """Start argv as the foreground process group of a new terminal session,
    the way a shell starts it: a background group that reads the terminal is
    stopped (SIGTTIN)."""
    import pty
    master, slave = pty.openpty()
    bootstrap = ("import fcntl, os, signal, sys, termios; os.setsid(); "
                 "fcntl.ioctl(0, termios.TIOCSCTTY, 0); "
                 "[signal.signal(s, signal.SIG_DFL) for s in "
                 "(signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT, signal.SIGTSTP)]; "
                 "os.execv(sys.argv[1], sys.argv[1:])")
    proc = subprocess.Popen([sys.executable, "-c", bootstrap, *argv], env=env, cwd=cwd,
                            stdin=slave, stdout=slave, stderr=slave, close_fds=True)
    os.close(slave)
    return proc, master


def _read_until(master, text, timeout=30):
    import select
    seen = b""
    deadline = time.monotonic() + timeout
    while text.encode() not in seen and time.monotonic() < deadline:
        ready, _, _ = select.select([master], [], [], 0.1)
        if ready:
            try:
                seen += os.read(master, 4096)
            except OSError:
                break
    assert text.encode() in seen, seen.decode(errors="replace")
    return seen


@pytest.mark.skipif(sys.platform != "linux", reason="POSIX terminal job control")
def test_the_target_updater_can_ask_at_the_terminal(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        _newer_release(env, state_path, prompt="Set them up now? [y/N]")
        proc, master = _terminal_session([binary, "update", "--tag", NEWER, "--daemon-only"], env, repo)
        try:
            _read_until(master, "Set them up now? [y/N]")
            os.write(master, b"y\n")
            assert proc.wait(timeout=30) == 0
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=15)
            os.close(master)
        run, = _child_runs(env)
        assert run["stdin_tty"] and run["answer"] == "y", run


@pytest.mark.skipif(sys.platform != "linux", reason="POSIX signals")
@pytest.mark.parametrize("signal_name", ["ctrl-c", "SIGINT", "SIGTERM"])
def test_an_interrupted_update_waits_for_the_target_updaters_own_cleanup(tmp_path, signal_name):
    # Ctrl-C at the terminal reaches the whole foreground group, so the child
    # has it already and gets it once; a signal a process sends to this pid
    # alone is forwarded. Either way this process waits for the child's
    # cleanup (longer than the 5 s a killing parent allows) and exits with
    # the child's code.
    import signal
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        gate = tmp_path / "release-child"
        # On Ctrl-C the child dies by the signal itself (this process reports
        # 128 + it); on SIGTERM it exits with that code.
        _newer_release(env, state_path, wait_for=str(gate), cleanup=7, die_by_signal=signal_name == "ctrl-c")
        proc, master = _terminal_session([binary, "update", "--tag", NEWER, "--daemon-only"], env, repo)
        number = signal.SIGINT if signal_name == "ctrl-c" else getattr(signal, signal_name)
        try:
            _await_file(Path(str(gate) + ".ready"), proc)
            if signal_name == "ctrl-c":
                os.write(master, b"\x03")    # the terminal's line discipline
            else:
                os.kill(proc.pid, number)     # this process alone
            assert proc.wait(timeout=40) == 128 + number
        finally:
            gate.touch()
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=15)
            os.close(master)
        run, = _child_runs(env)
        # It was signalled once: the terminal's Ctrl-C is not passed on again.
        assert run["signal"] == number and run["cleaned"] and run["deliveries"] == 1, run
        _client_untouched(env)


@pytest.mark.skipif(sys.platform != "linux", reason="POSIX open-file locks")
def test_the_update_lock_outlives_a_killed_parent_while_the_target_updater_runs(tmp_path):
    # Windows kills the child with its parent (the job object); on Unix the
    # child keeps the lock's open file, so no second update can start.
    import fcntl
    import signal
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        gate = tmp_path / "release-child"
        _newer_release(env, state_path, wait_for=str(gate))
        proc = subprocess.Popen([binary, "update", "--tag", NEWER, "--daemon-only", "--json"], env=env, cwd=repo,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        child = None
        try:
            _await_file(Path(str(gate) + ".ready"), proc)
            child = int(Path(str(gate) + ".ready").read_text())
            proc.send_signal(signal.SIGKILL)
            proc.wait(timeout=15)
            with open(Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update.lock", "a+b") as lock:
                with pytest.raises(BlockingIOError):
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            second = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json"])
            assert second.returncode == 2, second.stdout + second.stderr
            assert "another pseudolife-mcp update, restore, backup or move is running" in second.stdout, second.stdout
        finally:
            gate.touch()
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=15)
            if child:
                deadline = time.monotonic() + 15
                while time.monotonic() < deadline and Path(f"/proc/{child}").exists():
                    time.sleep(0.05)


def _update_lock_is_free(env):
    import fcntl
    with open(Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update.lock", "a+b") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return False
        return True


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX open-file locks")
@pytest.mark.parametrize("end, free", [("done", True), ("failed", True), ("cut-off", False), ("killed", False)])
def test_a_program_the_target_updater_left_keeps_the_lock_only_after_a_cut(tmp_path, end, free):
    # Every program of the target's updater has the lock's open file. One
    # that stays behind must not refuse the next update, but a Docker command
    # of an updater that was killed, or that it cut off, still may be at work.
    import signal
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        code = 1 if end == "failed" else 0
        report = {"mode": "release", "steps": ["fixture step"], "ok": code == 0, "exit_code": code}
        if end == "cut-off":
            report["command_cut_off"] = True
        stop = tmp_path / "stop"
        _newer_release(env, state_path, code=code, report=report, leaves=str(stop), killed=end == "killed")
        try:
            result = run_arm(repo, env, binary, ["--tag", NEWER, "--daemon-only", "--json"])
            assert len(_child_runs(env)) == 1
            assert result.returncode == (128 + signal.SIGKILL if end == "killed" else code), result.stdout
            assert "command_cut_off" not in result.stdout
            assert _update_lock_is_free(env) == free
            assert not stop.with_name("stop.ended").exists()
        finally:
            stop.touch()
        deadline = time.monotonic() + 15
        while not _update_lock_is_free(env) and time.monotonic() < deadline:
            time.sleep(0.05)
        assert _update_lock_is_free(env)


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX open-file locks")
def test_the_target_updater_leaves_the_lock_to_the_one_that_started_it(tmp_path):
    # The real client as the child, with the parent's open lock file as a full
    # hand-off passes it on: the parent has work left when the child ends.
    import fcntl
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        data = Path(env["PSEUDOLIFE_MCP_DATA_DIR"])
        data.mkdir(parents=True, exist_ok=True)
        with open(data / "update.lock", "a+b") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            (data / "update.lock.pid").write_text(f"{os.getpid()}\n")
            report = tmp_path / "report.json"
            result = subprocess.run(
                [binary, "update", "--tag", "0.21.1", "--daemon-only"], cwd=repo, capture_output=True, text=True,
                timeout=60, pass_fds=(lock.fileno(),),
                env={**env, "PSEUDOLIFE_UPDATE_HANDOFF": str(os.getpid()),
                     "PSEUDOLIFE_UPDATE_HANDOFF_REPORT": str(report)})
            assert result.returncode == 0, result.stdout + result.stderr
            assert "up" in stages(json.loads(state_path.read_text()))
            assert "command_cut_off" not in json.loads(report.read_text())
            assert not _update_lock_is_free(env)
        assert _update_lock_is_free(env)


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX open-file locks")
@pytest.mark.parametrize("handed", [False, True], ids=["updater", "target-updater"])
def test_a_killed_updaters_docker_command_keeps_the_lock_until_it_ends(tmp_path, handed):
    import signal
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        # `docker compose up` works until the gate opens.
        gate, working = tmp_path / "gate", tmp_path / "working"
        docker = Path(env["HOME"]) / "programs/docker.py"
        docker.write_text("import os, pathlib, sys, time\n"
                          "if 'up' in sys.argv:\n"
                          f" pathlib.Path({str(working)!r}).touch()\n"
                          " end = time.monotonic() + 60\n"
                          f" while not os.path.exists({str(gate)!r}) and time.monotonic() < end: time.sleep(0.02)\n"
                          " sys.exit(0)\n" + docker.read_text())
        started, inherited = {}, None
        if handed:
            data = Path(env["PSEUDOLIFE_MCP_DATA_DIR"])
            data.mkdir(parents=True, exist_ok=True)
            import fcntl
            inherited = open(data / "update.lock", "a+b")
            fcntl.flock(inherited, fcntl.LOCK_EX | fcntl.LOCK_NB)
            (data / "update.lock.pid").write_text(f"{os.getpid()}\n")
            started = {"PSEUDOLIFE_UPDATE_HANDOFF": str(os.getpid()),
                       "PSEUDOLIFE_UPDATE_HANDOFF_REPORT": str(tmp_path / "report.json")}
        proc = subprocess.Popen([binary, "update", "--tag", "0.21.1", "--daemon-only"], env={**env, **started},
                                cwd=repo, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                pass_fds=(inherited.fileno(),) if inherited else ())
        if inherited:
            inherited.close()
        try:
            _await_file(working, proc)
            proc.send_signal(signal.SIGKILL)
            proc.wait(timeout=15)
            assert not _update_lock_is_free(env)
        finally:
            gate.touch()
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=15)
        deadline = time.monotonic() + 15
        while not _update_lock_is_free(env) and time.monotonic() < deadline:
            time.sleep(0.05)
        assert _update_lock_is_free(env)


def test_an_unattended_run_with_the_daemon_knob_off_fetches_nothing(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state.update(unattended_daemon_off=True, no_board_peer=True)
        state_path.write_text(json.dumps(state))
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _newer_release(env, state_path)
        result = run_arm(repo, env, binary, ["--unattended", "--tag", NEWER, "--json"])
        assert result.returncode == 4, result.stdout + result.stderr
        assert "updates.unattended_daemon is off" in result.stdout, result.stdout
        assert "after 1 February 2027 may" not in result.stdout
        assert _native_requests(env) == [] and _child_runs(env) == []


def test_a_pending_legacy_import_gets_no_full_hand_off(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        _newer_release(env, state_path)
        # The import pointer its own code reads (an unreadable one counts).
        pointer = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/pending-import"
        pointer.parent.mkdir(parents=True, exist_ok=True)
        pointer.write_text("not a recovery record\n")
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--daemon-only", "--json"])
        assert _native_requests(env) == [] and _child_runs(env) == [], result.stdout
        assert "is newer than this updater" not in result.stdout


def test_a_host_on_a_checkout_engine_gets_no_full_hand_off(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        labels = state["running"]["Config"]["Labels"]
        labels.update({"org.pseudolife.engine": "rust", "org.pseudolife.checkout": str(repo),
                       "org.pseudolife.activation": "accepted-fixture"})
        state_path.write_text(json.dumps(state))
        accepted = repo / "data/update-engine/docker-compose.engine.json"
        accepted.parent.mkdir(parents=True)
        accepted.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
        _newer_release(env, state_path)
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "this host selected a checkout engine" in result.stdout, result.stdout
        assert _native_requests(env) == [] and _child_runs(env) == []


# The PostgreSQL step (issue #2170): a release whose PostgreSQL definition
# differs recreates that one service after the backup and before the daemon.

@contextmanager
def _pg_host(tmp_path, **state_changes):
    if not _native_binary():
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state.update(state_changes)
        state_path.write_text(json.dumps(state))
        yield repo, env, state_path


def _edit(state_path, change):
    state = json.loads(state_path.read_text())
    change(state)
    state_path.write_text(json.dumps(state))
    return state


RELEASE = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"]


def test_release_recreates_postgres_after_the_backup_and_before_the_daemon(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        state = json.loads(state_path.read_text())
        assert pg_stages(state) == ["pull", "pg-pull", "backup", "tag", "pg-tag", "pg-up", "daemon-up"], pg_stages(state)
        up = next(a for a in state["calls"] if a[:1] == ["compose"] and "up" in a and a[-1] == "pseudolife-pg")
        assert up[-9:] == ["up", "-d", "--no-deps", "--no-build", "--timeout", "120", "--pull", "never",
                           "pseudolife-pg"], up
        assert report["postgres"]["state"] == "recreated", report
        assert "--pull never --force-recreate pseudolife-pg" in report["rollback"]["postgres"]["restore"]
        assert any("PostgreSQL was brought in line above" in s for s in report["steps"]), report["steps"]
        # Never down, never a volume removed, never a chown.
        assert not any(a[:2] == ["compose", "down"] or "down" in a or a[:2] == ["volume", "rm"] for a in state["calls"])
        # (The documents step's own chown of the documents folder is not PostgreSQL's.)
        assert not any("chown" in " ".join(a) and ("pseudolife-mcp-postgres" in a or "pseudolife-pg" in a)
                       for a in state["calls"])
        # A rerun on the host now in line changes nothing in PostgreSQL and says so.
        rerun = run_arm(repo, env, _native_binary(), RELEASE)
        assert rerun.returncode == 0, rerun.stdout + rerun.stderr
        steps = json.loads(rerun.stdout)["steps"]
        assert "PostgreSQL container already matches this release's definition; nothing to change" in steps, steps


def test_release_with_postgres_in_line_says_so_once_and_moves_only_the_daemon(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert report["postgres"] == {"state": "current"}, report
        assert [s for s in report["steps"] if "PostgreSQL" in s] == [
            "PostgreSQL container already matches this release's definition; nothing to change"]
        assert pg_stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "daemon-up"]
        # The run's own files are gone, and it does not warn about them.
        assert "temporary engine overlay" not in result.stdout, result.stdout


def test_release_leaves_another_projects_postgres_alone_with_its_line(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        def other(state):
            _postgres_differs(state)
            state["postgres"]["Config"]["Labels"]["com.docker.compose.project"] = "someone-else"
        _edit(state_path, other)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert report["postgres"]["state"] == "left", report
        assert any(s.startswith("PostgreSQL container left as it is: it belongs to Compose project \"someone-else\"")
                   for s in report["steps"]), report["steps"]
        assert pg_stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "daemon-up"]


def test_release_restores_postgres_that_never_becomes_healthy_and_keeps_the_daemon(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, lambda state: _postgres_differs(state, "unhealthy"))
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 1, result.stdout + result.stderr
        report = json.loads(result.stdout)
        state = json.loads(state_path.read_text())
        assert pg_stages(state) == ["pull", "pg-pull", "backup", "tag", "pg-tag", "pg-up", "pg-restore"], pg_stages(state)
        assert report["postgres"]["state"] == "restored", report
        assert state["postgres"]["Id"] == "pg-restored"
        assert not state["deployed"], "the daemon was recreated"
        assert "its healthcheck reports unhealthy" in result.stdout


def test_unattended_reads_the_board_again_after_postgres_and_a_rerun_finishes(tmp_path):
    with _pg_host(tmp_path, board_peer_after_pg=True) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, _postgres_differs)
        held = run_arm(repo, env, _native_binary(), ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1"])
        assert held.returncode == 4, held.stdout + held.stderr
        state = json.loads(state_path.read_text())
        assert "after 1 February 2027 may" not in held.stdout
        # The first re-read is before the PostgreSQL recreate, the second
        # before the daemon's: the peer that arrived in between holds it.
        assert pg_stages(state) == ["pull", "pg-pull", "backup", "tag", "pg-tag", "pg-up"], pg_stages(state)
        assert not state["deployed"]
        assert "PostgreSQL is on this release's definition already and the daemon reports healthy on it; the daemon was not moved" in held.stdout
        assert "--pull never --force-recreate pseudolife-pg" in held.stdout
        # PostgreSQL restarted under the held daemon: it was checked again.
        assert "the daemon reports healthy on the PostgreSQL container" in held.stdout
        assert "To roll back" not in held.stdout
        _edit(state_path, lambda state: state.update(no_board_peer=True, calls=[]))
        rerun = run_arm(repo, env, _native_binary(), ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1"])
        assert rerun.returncode == 0, rerun.stdout + rerun.stderr
        state = json.loads(state_path.read_text())
        assert state["deployed"]
        assert pg_stages(state) == ["pull", "backup", "tag", "daemon-up"], pg_stages(state)
        assert "--force-rollback-tag" not in " ".join(" ".join(a) for a in state["calls"])


def test_unattended_with_the_daemon_current_never_reads_postgres(tmp_path):
    with _pg_host(tmp_path, running_version="0.21.1") as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), ["--unattended", "--tag", "0.21.1", "--json"])
        assert result.returncode == 3, result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        assert not any("pseudolife-mcp-postgres" in a or "--hash" in a for a in calls), calls


def test_attended_update_with_the_daemon_current_still_brings_postgres_in_line(tmp_path):
    with _pg_host(tmp_path, running_version="0.21.1") as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert "already runs 0.21.1" in report["steps"][0], report["steps"]
        state = json.loads(state_path.read_text())
        assert pg_stages(state) == ["pg-pull", "backup", "pg-tag", "pg-up"], pg_stages(state)
        assert not state["deployed"]
        assert report["postgres"]["state"] == "recreated"
        assert "daemon reports healthy" in " ".join(report["steps"])


def test_release_without_a_backup_leaves_a_differing_postgres_alone(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), [*RELEASE, "--no-backup"])
        report = json.loads(result.stdout)
        assert report["postgres"]["state"] == "left", report
        assert "--no-backup" in report["postgres"]["detail"]
        state = json.loads(state_path.read_text())
        assert "pg-up" not in pg_stages(state) and "pg-pull" not in pg_stages(state), pg_stages(state)


# A release image built on other collation libraries (issue #2224): the bank's
# text indexes are sorted by them, so update keeps PostgreSQL as it is and
# moves the daemon, never backing up, tagging or recreating PostgreSQL for it.
PG_RELEASE = "ghcr.io/pseudogiant-xr/pseudolife-pg:18"  # as the fixture's definition names it
TRIXIE_FACTS = "os=debian\nos_version=13\nlibc=glibc 2.41\nicu=libicuuc.so.76\npg_major=18\npg_version=18.1-1.pgdg13+2\n"


def _postgres_on_other_libraries(state):
    _postgres_differs(state)
    state["pg_image_facts"] = TRIXIE_FACTS


def test_release_leaves_postgres_when_its_image_has_other_collation_libraries(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, _postgres_on_other_libraries)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        state = json.loads(state_path.read_text())
        assert report["postgres"]["state"] == "left", report
        assert "C library glibc 2.41 (running: glibc 2.36)" in report["postgres"]["detail"], report
        assert "#2225" in report["postgres"]["detail"], report
        # The image it pulled and cannot use goes again (issue #2228).
        assert ["image", "rm", PG_RELEASE] in state["calls"], state["calls"]
        assert pg_stages(state) == ["pull", "pg-pull", "backup", "tag", "daemon-up"], pg_stages(state)
        assert not state.get("pg_ups"), state.get("pg_ups")
        assert state["deployed"]


def test_postgres_alone_leaves_postgres_when_its_image_has_other_collation_libraries(tmp_path):
    with _pg_host(tmp_path, running_version="0.21.1") as (repo, env, state_path):
        _edit(state_path, _postgres_on_other_libraries)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        state = json.loads(state_path.read_text())
        assert report["postgres"]["state"] == "left", report
        assert "C library glibc 2.41 (running: glibc 2.36)" in report["postgres"]["detail"], report
        assert pg_stages(state) == ["pg-pull"], pg_stages(state)
        assert not state.get("pg_ups"), state.get("pg_ups")
        assert not state["deployed"]



@pytest.mark.parametrize("outcome", ["update", "postgres-alone", "daemon-fails"])
def test_an_update_that_moved_postgres_retires_older_rollback_images_at_its_end(tmp_path, outcome):
    # Issue #2228. The whole command, for both ways it moves PostgreSQL; an
    # update that fails removes nothing its rollback might need.
    changes = {"running_version": "0.21.1"} if outcome == "postgres-alone" else {}
    with _pg_host(tmp_path, **changes) as (repo, env, state_path):
        state = _edit(state_path, _postgres_differs)
        scope = hashlib.sha256(json.dumps(
            [state["config"]["name"], "fixture-state"], separators=(",", ":")).encode()).hexdigest()
        repository = PG_RELEASE.split(":")[0]
        own = [f"{repository}:18-0.2{n}.0-pre-update-pl-{scope}-2000010{n}-000000" for n in (1, 2)]
        kept = [f"{repository}:18-0.20.0-pre-update-20000101-000000", own[0] + "-keep",
                own[0].replace(scope, "0" * 64)]

        def images(state):
            state["list_images"] = True
            state["images"].update({tag: f"sha256:pg-{n}" for n, tag in enumerate(own + kept)})
            if outcome == "daemon-fails":
                state["failure"] = "up"

        _edit(state_path, images)
        result = run_arm(repo, env, _native_binary(), [*RELEASE, "--keep-rollbacks", "0"])
        assert result.returncode == (1 if outcome == "daemon-fails" else 0), result.stdout + result.stderr
        report = json.loads(result.stdout)
        calls = json.loads(state_path.read_text())["calls"]
        taken = report["rollback"]["postgres"]["tag"]
        assert f"-pre-update-pl-{scope}-" in taken, taken
        removed = [a[-1] for a in calls if a[:1] == ["rmi"] and a[-1].startswith(repository + ":")]
        assert sorted(removed) == ([] if outcome == "daemon-fails" else own), calls
        if removed:
            last_up = max(i for i, a in enumerate(calls) if a[:1] == ["compose"] and "up" in a)
            assert calls.index(["rmi", removed[0]]) > last_up


@pytest.mark.parametrize("fails", [False, True], ids=["ok", "daemon-fails"])
def test_an_update_retires_old_daemon_images_only_when_it_has_succeeded(tmp_path, fails):
    # Issue #2887: an update that fails removes none of its ways back.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        scope = hashlib.sha256(json.dumps(
            [state["config"]["name"], "fixture-state"], separators=(",", ":")).encode()).hexdigest()
        repository = "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust"
        own = [f"{repository}:0.1{n}.0-pre-update-pl-{scope}-2000010{n}-000000" for n in (1, 2)]
        state["list_images"] = True
        state["images"].update({tag: f"sha256:daemon-{n}" for n, tag in enumerate(own)})
        if fails:
            state["failure"] = "up"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, [*RELEASE, "--keep-rollbacks", "0"])
        assert result.returncode == (1 if fails else 0), result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        removed = [a[-1] for a in calls if a[:1] == ["rmi"] and a[-1].startswith(repository + ":")]
        assert sorted(removed) == ([] if fails else own), calls
        if removed:
            last_up = max(i for i, a in enumerate(calls) if a[:1] == ["compose"] and "up" in a)
            assert calls.index(["rmi", removed[0]]) > last_up


def test_unattended_restored_postgres_lists_no_daemon_rollback(tmp_path):
    with _pg_host(tmp_path, no_board_peer=True) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, lambda state: _postgres_differs(state, "unhealthy"))
        result = run_arm(repo, env, _native_binary(), ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1"])
        assert result.returncode == 1, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert state["postgres"]["Id"] == "pg-restored"
        assert not state["deployed"]
        assert "its previous container is running again and healthy, and the daemon was not changed" in result.stdout
        # The daemon never moved: its rollback commands would only mislead.
        assert "To roll back" not in result.stdout, result.stdout


def test_postgres_alone_is_put_back_when_the_daemon_does_not_recover_on_it(tmp_path):
    with _pg_host(tmp_path, running_version="0.21.1", daemon_down_on_new_pg=True) as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 1, result.stdout + result.stderr
        report = json.loads(result.stdout)
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release", "restore"], state["pg_ups"]
        assert state["postgres"]["Id"] == "pg-restored"
        assert report["postgres"]["state"] == "restored", report
        assert "so PostgreSQL's previous container is restored (same cluster) and the daemon reports healthy on it again" in result.stdout
        assert not state["deployed"]


def test_postgres_alone_changes_nothing_when_the_daemon_was_down_before_it(tmp_path):
    # Without a healthy daemon first, a daemon failing on the new PostgreSQL
    # could not be told from one already down: PostgreSQL is left as it is.
    with _pg_host(tmp_path, running_version="0.21.1", daemon_down=True) as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert report["postgres"]["state"] == "left", report
        assert "/health before anything changed" in report["postgres"]["detail"], report
        assert "--daemon-url" in report["postgres"]["detail"], report
        state = json.loads(state_path.read_text())
        assert pg_stages(state) == [], pg_stages(state)
        assert not state.get("pg_ups"), state.get("pg_ups")


def test_unattended_hold_puts_postgres_back_when_the_daemon_fails_on_it(tmp_path):
    with _pg_host(tmp_path, board_peer_after_pg=True, daemon_down_on_new_pg=True) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, _postgres_differs)
        held = run_arm(repo, env, _native_binary(), ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1"])
        assert held.returncode == 4, held.stdout + held.stderr
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release", "restore"], state["pg_ups"]
        assert state["postgres"]["Id"] == "pg-restored"
        assert not state["deployed"]
        assert ("PostgreSQL moved to this release's definition, but the daemon did not report healthy on it, so"
                " PostgreSQL's previous container is restored (same cluster) and the daemon reports healthy on it"
                " again; the daemon was not moved") in held.stdout, held.stdout
        assert "To roll back" not in held.stdout
        report = json.loads(held.stdout)
        assert report["postgres"]["state"] == "restored" and report["postgres"]["daemon"] == "healthy", report


def _held(tmp_path, **state_changes):
    return _pg_host(tmp_path, board_peer_after_pg=True, daemon_down_on_new_pg=True, **state_changes)


HELD = ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1"]


def test_unattended_hold_says_when_the_daemon_is_still_down_after_the_put_back(tmp_path):
    with _held(tmp_path, daemon_down_after_put_back=True) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, _postgres_differs)
        held = run_arm(repo, env, _native_binary(), HELD)
        assert held.returncode == 4, held.stdout + held.stderr
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release", "restore"], state["pg_ups"]
        assert state["postgres"]["Id"] == "pg-restored"
        assert not state["deployed"]
        assert ("so PostgreSQL's previous container is restored (same cluster) and the daemon still does not"
                " report healthy") in held.stdout, held.stdout
        report = json.loads(held.stdout)
        assert report["postgres"]["state"] == "restored" and report["postgres"]["daemon"] == "unhealthy", report


def test_unattended_hold_names_the_way_back_when_the_put_back_fails(tmp_path):
    with _held(tmp_path, pg_restore_fails=True) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, _postgres_differs)
        held = run_arm(repo, env, _native_binary(), HELD)
        assert held.returncode == 4, held.stdout + held.stderr
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release", "restore"], state["pg_ups"]
        assert state["postgres"]["Id"] == "pg-new"
        assert not state["deployed"]
        report = json.loads(held.stdout)
        assert "and restoring PostgreSQL's previous container failed too" in held.stdout, held.stdout
        assert "To bring PostgreSQL's previous container back by hand, run:" in held.stdout, held.stdout
        assert "--force-recreate pseudolife-pg" in held.stdout, held.stdout
        assert "fixture-restore-failed" not in held.stdout + held.stderr
        assert report["postgres"]["state"] == "restore_failed" and report["postgres"]["daemon"] == "unhealthy", report


@pytest.mark.skipif(sys.platform == "win32", reason="Unix signals; Windows Ctrl+C is #2175")
def test_sigint_during_the_put_back_runs_it_once_more_and_reports_the_outcome(tmp_path):
    # A real SIGINT while the previous PostgreSQL container is being put back
    # under a daemon that failed on the new one: the cut-short put-back runs
    # once more, and the run reports that outcome before it exits 128 + SIGINT.
    with _pg_host(tmp_path, running_version="0.21.1", daemon_down_on_new_pg=True,
                  pg_restore_slow=True) as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        with subprocess.Popen([_native_binary(), "update", *RELEASE], cwd=repo, env=env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as child:
            try:
                _await_file(state_path.with_name("pg-restore-started"), child)
                child.send_signal(signal.SIGINT)
                out, err = child.communicate(timeout=60)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.communicate(timeout=15)
        assert child.returncode == 128 + signal.SIGINT, out + err
        report = json.loads(out)
        assert report["postgres"]["state"] == "restored" and report["postgres"]["daemon"] == "healthy", report
        assert "running it once more" in out, out
        assert "so PostgreSQL's previous container is restored (same cluster)" in out, out
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release", "restore", "restore"], state["pg_ups"]
        assert state["postgres"]["Id"] == "pg-restored"
        assert not state["deployed"]


@pytest.mark.skipif(sys.platform == "win32", reason="Unix signals; Windows Ctrl+C is #2175")
def test_sigint_during_the_postgres_wait_restores_it_and_reports_the_outcome(tmp_path):
    # A real SIGINT to the running update: the recreate's wait stops, the
    # previous container is restored, and the run still reports the outcome
    # before it exits 128 + SIGINT.
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, lambda state: _postgres_differs(state, "starting"))
        args = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "100", "--health-delay-ms", "100"]
        with subprocess.Popen([_native_binary(), "update", *args], cwd=repo, env=env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as child:
            try:
                _await_file(state_path.with_name("pg-up-requested"), child)
                child.send_signal(signal.SIGINT)
                out, err = child.communicate(timeout=60)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.communicate(timeout=15)
        assert child.returncode == 128 + signal.SIGINT, out + err
        report = json.loads(out)
        assert report["postgres"]["state"] == "restored", report
        assert "the update was interrupted" in report["postgres"]["detail"], report
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release", "restore"], state["pg_ups"]
        assert state["postgres"]["Id"] == "pg-restored"
        assert not state["deployed"]


def test_a_terminal_run_keeps_compose_output_off_the_screen(tmp_path):
    # Without --json the steps print as they happen, but Compose's own output
    # for the PostgreSQL recreate (which can carry interpolated values) does not.
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), ["--tag", "0.21.1", "--daemon-only", "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert "PostgreSQL is healthy on this release's definition (same cluster)" in result.stdout, result.stdout
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release"], state["pg_ups"]
        assert "fixture-compose-up" not in result.stdout + result.stderr, result.stdout + result.stderr


# What the shell exports and the env file sets in the cases below, and what
# Compose must be given. The primary has a line for its key: the exported
# address goes with the key, and the model with the address. The fallback has a
# line for its address only: the exported pair stays as one. The judges' keys
# each go by their own line, an empty one too.
PROVIDER_EXPORTS = {name: "shell-value" for name in (
    "PSEUDOLIFE_DREAM_BASE_URL", "PSEUDOLIFE_DREAM_MODEL", "PSEUDOLIFE_DREAM_API_KEY",
    "PSEUDOLIFE_DREAM_FALLBACK_BASE_URL", "PSEUDOLIFE_DREAM_FALLBACK_MODEL",
    "PSEUDOLIFE_DREAM_FALLBACK_API_KEY", "PSEUDOLIFE_JUDGE_API_KEY",
    "PSEUDOLIFE_JUDGE_SECOND_API_KEY", "PSEUDOLIFE_JUDGE_THIRD_API_KEY",
    "PSEUDOLIFE_DREAM_API_KEY_OLD", "PSEUDOLIFE_DREAM_TIMEOUT_SECONDS")}
PROVIDER_LINES = """PSEUDOLIFE_DREAM_API_KEY=file-value
PSEUDOLIFE_DREAM_MODEL=file-value
PSEUDOLIFE_DREAM_FALLBACK_BASE_URL=file-value
PSEUDOLIFE_DREAM_FALLBACK_MODEL=file-value
PSEUDOLIFE_JUDGE_API_KEY=file-value
#PSEUDOLIFE_JUDGE_SECOND_API_KEY=file-value
PSEUDOLIFE_JUDGE_THIRD_API_KEY=
"""
PROVIDER_LEFT = {name: "shell-value" for name in (
    "PSEUDOLIFE_DREAM_FALLBACK_BASE_URL", "PSEUDOLIFE_DREAM_FALLBACK_MODEL",
    "PSEUDOLIFE_DREAM_FALLBACK_API_KEY", "PSEUDOLIFE_JUDGE_SECOND_API_KEY",
    "PSEUDOLIFE_DREAM_API_KEY_OLD", "PSEUDOLIFE_DREAM_TIMEOUT_SECONDS")}


def _provider_lines(repo, more=""):
    path = repo / "ops/.env"
    path.write_text(path.read_text() + PROVIDER_LINES + more)
    return path


@pytest.mark.parametrize("case", ["release", "reinstall", "failed recreate", "checkout", "failed checkout", "engine"])
def test_compose_gets_the_provider_settings_of_the_env_file(tmp_path, case):
    """In every Compose call of an update, and after the lines its printed
    rollback starts with."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    mode = {"checkout": "checkout", "failed checkout": "checkout", "engine": "engine"}.get(case, "release")
    # The engine deploy prints its rollback only when it fails.
    failure = "up" if case.startswith("failed") else "health" if case == "engine" else ""
    with host(tmp_path, failure, mode) as (repo, env, state_path):
        _provider_lines(repo)
        env = env | PROVIDER_EXPORTS
        args = {"release": ["--tag", "0.21.1", "--daemon-only"], "checkout": ["--checkout", str(repo), "--no-test-login"],
                "engine": ["--checkout", str(repo), "--no-test-login", "--engine", "rust"]}[mode]
        if case == "reinstall":
            args.append("--reinstall")
        result = run_arm(repo, env, binary, [*args, "--no-cache-prune", "--health-retries", "1", "--health-delay-ms",
                                             "0", "--rollback-tag", "pre-fixture"])
        output = result.stdout + result.stderr
        assert result.returncode == int(bool(failure)), output
        state = json.loads(state_path.read_text())
        assert "up" in stages(state)
        assert all(given == PROVIDER_LEFT for given in state["provider_env"]), state["provider_env"]
        assert "shell-value" not in output and "file-value" not in output
        notes = [line for line in output.splitlines() if "is not used either" in line]
        assert len(notes) == 1 and "PSEUDOLIFE_DREAM_BASE_URL" in notes[0], output
        if case == "checkout":
            return  # a plain checkout deploy that succeeds prints no rollback
        # Pasted into the shell that ran the update, before docker compose.
        starts = (("if ((Test-Path Env:PSEUDOLIFE_DREAM", "Remove-Item Env:PSEUDOLIFE_DREAM") if os.name == "nt"
                  else ("sh -c '[ -z \"${PSEUDOLIFE_DREAM", "unset PSEUDOLIFE_JUDGE"))
        lines = [line for line in output.splitlines() if line.startswith(starts)]
        assert len(lines) == 3, output
        assert output.index(lines[-1]) < output.rindex(" up -d "), output
        script = "\n".join([*lines, "docker compose version"])
        if os.name != "nt":
            # The lines run `sh`, which a user's PATH has and the fixture's
            # may not (it holds one interpreter's folder, not /bin).
            (repo.parent / "programs/sh").symlink_to("/bin/sh")
        shell = ["pwsh", "-NoProfile", "-NonInteractive", "-Command"] if os.name == "nt" else ["/bin/sh", "-c"]
        subprocess.run([*shell, script], env=env, cwd=repo, capture_output=True, text=True, timeout=60)
        given = json.loads(state_path.read_text())["provider_env"][len(state["provider_env"]):]
        assert given == [PROVIDER_LEFT], lines


INSTALLER_DOCKER = r'''
import json,os,pathlib,sys
a=sys.argv[1:]
if a[:1]==["compose"]:
 kept=("PSEUDOLIFE_DREAM_","PSEUDOLIFE_JUDGE_","PSEUDOLIFE_BANK_","PSEUDOLIFE_MCP_TOKEN","POSTGRES_")
 with pathlib.Path(os.environ["UPDATE_FIXTURE_STATE"]).with_name("installer-compose.jsonl").open("a") as log:
  log.write(json.dumps({k.upper():v for k,v in os.environ.items() if k.upper().startswith(kept)})+"\n")
 sys.exit(0 if "up" in a else 1)
if a[:1]==["inspect"]:print("[]");sys.exit("Error: No such object: "+a[-1])
'''


def test_the_installers_steps_and_its_up_get_one_environment(tmp_path):
    """The preflight, the volume names, the plan and `up`: the provider
    settings of the env file, and every other variable as the shell has it."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    others = {"PSEUDOLIFE_BANK_VOLUME": "shell-bank", "POSTGRES_PASSWORD": "shell-value",
              "PSEUDOLIFE_MCP_TOKEN": "shell-value", "PSEUDOLIFE_MCP_TOKENS": "shell-value"}
    with host(tmp_path, "", "checkout") as (repo, env, state_path):
        env_file = _provider_lines(repo, "PSEUDOLIFE_BANK_VOLUME=file-bank\nPOSTGRES_PASSWORD=file-value\n")
        programs = tmp_path / "home/installer-programs"
        programs.mkdir()
        docker = _program(programs / "docker", INSTALLER_DOCKER)
        env = env | PROVIDER_EXPORTS | others | {
            "PSEUDOLIFE_DOCKER": str(docker), "PATH": str(programs) + os.pathsep + env["PATH"]}
        files = ["--repo", str(repo), "--env-file", str(env_file)]
        override = ["--override", str(repo / "ops/docker-compose.override.yml")]
        log = state_path.with_name("installer-compose.jsonl")
        for step, args in {"preflight": ["preflight-check", *files], "volumes": ["volume-names", *files],
                           "plan": ["state", "plan", *files, *override],
                           "up": ["postgres", "--plan", "start", *files, *override]}.items():
            result = subprocess.run([binary, "installer", *args], env=env, cwd=repo,
                                    capture_output=True, text=True, timeout=60)
            output = result.stdout + result.stderr
            assert log.exists(), (step, output)
            given = [json.loads(line) for line in log.read_text().splitlines()]
            log.unlink()
            assert all(call == PROVIDER_LEFT | others for call in given), (step, given)
            assert "shell-value" not in output and "file-value" not in output, step
            assert output.count("is not used either") == int(step == "up"), (step, output)
        assert result.returncode == 0, output


def test_a_release_update_keeps_the_volumes_in_use_once_and_respects_a_no(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    keeper = "pseudolife-mcp-keep-volumes"
    with host(tmp_path, "") as (repo, env, state_path):
        del env["PSEUDOLIFE_KEEP_VOLUMES"]

        def update():
            result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
            assert result.returncode == 0, result.stdout + result.stderr
            [said] = [step for step in json.loads(result.stdout)["steps"] if "Bank volumes" in step]
            return said, json.loads(state_path.read_text()).get("keepers", {})

        def switch(word):
            return subprocess.run([binary, "installer", "keep-volumes", word], env=env, cwd=repo,
                                  capture_output=True, text=True, timeout=60)

        # A Docker that refuses is said, with the command to retry, and the
        # update stands.
        state = json.loads(state_path.read_text())
        state["keeper_fails"] = True
        state_path.write_text(json.dumps(state))
        said, there = update()
        assert said.startswith("WARNING: Bank volumes: NOT protected") and "fixture refusal. Then" in said, said
        assert said.endswith("pseudolife-mcp installer keep-volumes on") and there == {}

        state = json.loads(state_path.read_text())
        state["keeper_fails"] = False
        state_path.write_text(json.dumps(state))
        said, there = update()
        assert "now keeps" in said and said.endswith("pseudolife-mcp installer keep-volumes off"), said
        assert list(there) == [keeper]
        assert len(there[keeper]["Mounts"]) == 2 and there[keeper]["State"]["Running"]
        assert update() == ("Bank volumes: already protected from docker volume prune -a; nothing changed", there)

        off = switch("off")
        assert off.returncode == 0 and "is removed" in off.stdout, off.stdout + off.stderr
        said, there = update()
        assert "switched off here; nothing changed" in said and there == {}, said
        on = switch("on")
        assert on.returncode == 0 and "now keeps" in on.stdout, on.stdout + on.stderr
        assert "already protected" in update()[0]


# systemd, its login manager and cron, as far as the backup job asks them.
_SCHEDULER = """import pathlib,sys
here=pathlib.Path(__file__).parent;name=pathlib.Path(__file__).stem;a=sys.argv[1:]
on=here/"timer-on";linger=here/"linger-on";table=here/"table"
link=pathlib.Path.home()/".config/systemd/user/timers.target.wants/pseudolife-backup.timer"
if name=="id":print("tester" if "-un" in a else "1000")
elif name=="crontab":
    if not table.exists():raise SystemExit(1)
    print(table.read_text())
elif name=="loginctl":
    if "enable-linger" in a:linger.touch()
    elif "disable-linger" in a:linger.unlink()
    elif "show-user" in a:print("Linger="+("yes" if linger.exists() else "no"))
elif "is-enabled" in a:
    print("enabled" if on.exists() else "disabled")
    raise SystemExit(0 if on.exists() else 1)
elif "enable" in a:on.touch();link.parent.mkdir(parents=True,exist_ok=True);link.exists() or link.symlink_to("../"+link.name)
elif "disable" in a:on.unlink();link.unlink()
"""


@pytest.mark.skipif(sys.platform != "linux", reason="its stand-in is systemd's command line")
def test_a_release_update_gives_the_bank_its_daily_backup_once_and_keeps_a_no(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "") as (repo, env, state_path):
        home, programs = Path(env["HOME"]), Path(env["PATH"].split(os.pathsep)[0])
        del env["PSEUDOLIFE_BACKUP_JOB"]
        for name in ("systemctl", "loginctl", "crontab", "id"):
            _program(programs / name, _SCHEDULER)
        launcher = Path(env["PSEUDOLIFE_SHIM_LAUNCHER"])

        def install(version, program):
            archive = home / f"pseudolife-mcp-{version}-{platform.machine()}-unknown-linux-gnu.tar.gz"
            with tarfile.open(archive, "w:gz") as bundle:
                bundle.add(program, "pseudolife-mcp")
            sums = home / "SHA256SUMS"
            sums.write_text(f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}\n")
            subprocess.run([binary, "runtime", "install", "--archive", str(archive), "--sha256sums", str(sums),
                            "--version", version], env=env, check=True, capture_output=True, timeout=60)

        install("1.2.3", binary)
        unit = home / ".config/systemd/user/pseudolife-backup.service"

        def update():
            result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
            assert result.returncode == 0, result.stdout + result.stderr
            said = [step for step in json.loads(result.stdout)["steps"] if "Daily backup" in step]
            return said, unit.exists()

        # A script's backup of this morning, by a job this user cannot see.
        state = json.loads(state_path.read_text())
        made = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 8 * 3600))
        state["last_backup"] = json.dumps({"dump": "x", "created_at": made, "rotation": "ok", "tables": {}})
        state_path.write_text(json.dumps(state))
        said, there = update()
        assert (len(said), there) == (1, False) and "8 hours ago" in said[0], said

        # A line in the user's own crontab.
        state = json.loads(state_path.read_text())
        state["last_backup"] = ""
        state_path.write_text(json.dumps(state))
        (programs / "table").write_text("17 3 * * * pseudolife-mcp backup\n")
        said, there = update()
        assert (said, there) == (["Daily backup: a line in your crontab already does it; nothing changed"], False)
        (programs / "table").unlink()

        # The user's own timer, which happens to have the job's name.
        unit.parent.mkdir(parents=True, exist_ok=True)
        mine = "[Service]\nExecStart=/opt/mirror.sh\n"
        unit.write_text(mine)
        said, _ = update()
        assert len(said) == 1 and f"{unit} was not made by Pseudolife, so it stays" in said[0], said
        asked = subprocess.run([binary, "backup", "--unschedule"], env=env, capture_output=True, text=True, timeout=60)
        assert asked.returncode == 0 and str(unit) in asked.stdout, asked
        assert unit.read_text() == mine
        unit.unlink()
        (home / "data/backup-job.json").unlink()

        # The daemon alone was updated, and the client cannot run the job.
        older = home / "older"
        older.write_bytes(Path(binary).read_bytes().replace(b"--due", b"--old"))
        older.chmod(0o755)
        install("1.2.2", older)
        said, there = update()
        assert not there and "pseudolife-mcp update --clients-only" in said[0], said
        install("1.2.3", binary)
        # That update backed the bank up first, with the checkout's script,
        # which is no other job: the command it named sets this one up.
        state = json.loads(state_path.read_text())
        made = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 600))
        state["last_backup"] = json.dumps({"dump": "x", "created_at": made, "rotation": "ok", "tables": {}})
        state_path.write_text(json.dumps(state))

        # Nothing else backs it up: this update sets the job up, and says how
        # to switch it off and which backups the job will never remove.
        old = home / "data/backups"
        old.mkdir(parents=True, exist_ok=True)
        for name in ("pseudolife_memory-20261101-000000-0a1b2c3d.sql.gz", "pseudolife_state-20261101-000000-0a1b2c3d.tgz"):
            (old / name).write_bytes(b"x")
            os.utime(old / name, (time.time() - 60 * 86400,) * 2)
        said, there = update()
        assert there and "--unschedule" in said[0] and "enable-linger" in said[1], said
        assert len(said) == 3 and f"1 earlier backup in {old} does not say whose it is" in said[2], said
        assert f"{launcher} backup --due" in unit.read_text().replace('"', "")
        assert update() == (["Daily backup: already on; nothing changed"], True)

        # A login that cannot ask the user's systemd, as after `su`. The timer
        # stays and is not called missing, and a good backup speaks for it.
        (programs / "systemctl").unlink()
        _program(programs / "systemctl", "raise SystemExit(1)")
        before = unit.read_text()

        def update_after_a_backup(hours):
            stamp = time.strftime("%Y%m%d-%H%M%S", time.gmtime(time.time() - hours * 3600))
            pair = [old / f"pseudolife_memory-{stamp}-0a1b2c3e.sql.gz", old / f"pseudolife_state-{stamp}-0a1b2c3e.tgz"]
            for path in pair:
                path.write_bytes(b"x")
                os.utime(path, (time.time() - hours * 3600,) * 2)
            try:
                return update()
            finally:
                for path in pair:
                    path.unlink()

        for hours, sign in ((3, "Daily backup: its timer is there"), (50, "WARNING: Daily backup: NOT checked")):
            said, there = update_after_a_backup(hours)
            assert there and unit.read_text() == before, said
            assert len(said) == 1 and said[0].startswith(sign) and "--unschedule" not in said[0], said
        # A job that was cut off before it was switched on: the same good backup
        # does not hide that nothing will make the next one.
        record = (home / "data/backup-job.json").read_text()
        assert json.loads(record)["wanted"] == "on"
        link = unit.parent / "timers.target.wants/pseudolife-backup.timer"
        link.unlink()
        said, there = update_after_a_backup(3)
        assert len(said) == 1 and said[0].startswith("WARNING: Daily backup: NOT set up"), said
        link.symlink_to("../" + link.name)
        (home / "data/backup-job.json").write_text(record)
        (programs / "systemctl").unlink()
        _program(programs / "systemctl", _SCHEDULER)

        # Disabled with systemctl itself: that stands too.
        (programs / "timer-on").unlink()
        said, there = update()
        assert there and not (programs / "timer-on").exists()
        assert len(said) == 1 and "disabled in this computer's scheduler; nothing changed" in said[0], said
        assert "backup --schedule" in said[0] and "backup --unschedule" in said[0]
        (programs / "timer-on").touch()

        off = subprocess.run([binary, "backup", "--unschedule"], env=env, capture_output=True, text=True, timeout=60)
        assert off.returncode == 0, off.stderr
        assert not unit.exists() and not (programs / "linger-on").exists()
        said, there = update()
        assert not there and said[0].startswith("Daily backup: switched off here; nothing changed")
        # A job that outlived it, because the command was cut off, does nothing.
        before = sorted(path.name for path in old.iterdir())
        due = subprocess.run([binary, "backup", "--due"], env=env, capture_output=True, text=True, timeout=60)
        assert (due.returncode, sorted(path.name for path in old.iterdir())) == (0, before), due

        # A scheduler that refuses is said, and the update stands.
        state = json.loads(state_path.read_text())
        state["last_backup"] = ""
        state_path.write_text(json.dumps(state))
        (home / "data/backup-job.json").unlink()
        (programs / "systemctl").unlink()
        _program(programs / "systemctl", "raise SystemExit(1)")
        said, there = update()
        assert len(said) == 1 and said[0].startswith("WARNING: Daily backup: NOT set up"), said


@pytest.mark.skipif(sys.platform != "linux", reason="its stand-in is systemd's command line")
@pytest.mark.parametrize("daily", [False, True], ids=["no-job", "another-users-job"])
@pytest.mark.parametrize("unattended", [False, True], ids=["attended", "unattended"])
def test_the_run_that_repairs_a_killed_update_sets_up_the_daily_backup(tmp_path, unattended, daily):
    # The killed update had backed the bank up with the checkout's script. The
    # next run took that for another user's daily job and set none up.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        home, programs = Path(env["HOME"]), Path(env["PATH"].split(os.pathsep)[0])
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        del env["PSEUDOLIFE_BACKUP_JOB"]
        for name in ("systemctl", "loginctl", "crontab", "id"):
            _program(programs / name, _SCHEDULER)
        archive = home / f"pseudolife-mcp-1.2.3-{platform.machine()}-unknown-linux-gnu.tar.gz"
        with tarfile.open(archive, "w:gz") as bundle:
            bundle.add(binary, "pseudolife-mcp")
        sums = home / "SHA256SUMS"
        sums.write_text(f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}\n")
        subprocess.run([binary, "runtime", "install", "--archive", str(archive), "--sha256sums", str(sums),
                        "--version", "1.2.3"], env=env, check=True, capture_output=True, timeout=60)
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state.update(wait_for_rust=True, replacement_id="replaced-daemon", no_board_peer=True, script_records=True)
        if daily:
            made = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 8 * 3600))
            state["last_backup"] = json.dumps({"dump": "x", "created_at": made, "rotation": "ok", "tables": {}})
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.21.1", "--daemon-only", "--json"]
        _kill_at(binary, [*args, "--health-retries", "50"], repo, env, state_path.with_name("rust-health-requested"))
        unit = home / ".config/systemd/user/pseudolife-backup.service"
        assert "backup" in stages(json.loads(state_path.read_text())) and not unit.exists()
        _edit(state_path, lambda state: state.update(calls=[], wait_for_rust=False))

        # A scheduled run takes no --daemon-only; the note says that the apps stay.
        mode = ["--tag", "0.21.1", "--json", "--unattended"] if unattended else args
        again = run_arm(repo, env, binary, [*mode, "--health-retries", "1"])

        assert again.returncode == (3 if unattended else 0), again.stdout + again.stderr
        said = again.stdout
        if unattended:
            said += Path(env["PSEUDOLIFE_MCP_DATA_DIR"], "unattended-update.log").read_text(encoding="utf-8")
        assert "finished the server step of the unfinished update to 0.21.1" in said, said
        assert unit.exists() != daily, said
        assert ("Daily backup: on (" in said) != daily, said
        assert ("backed this bank up 8 hours ago" in said) == daily, said
        _no_stray_files(env)


@pytest.mark.skipif(sys.platform not in ("linux", "darwin"), reason="ARM server updates on Linux and macOS")
@pytest.mark.parametrize("case", ["rollback", "missing-rollback", "emulated", "move", "wrong-index"])
def test_arm_release_records_survive_installer_and_move(tmp_path, case):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    if case == "move" and (not shutil.which("docker") or subprocess.run(
            ["docker", "compose", "version"], capture_output=True).returncode):
        pytest.skip("requires Docker Compose to render both real service hashes")
    with host(tmp_path, arm=True) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        _postgres_differs(state)
        state["arm"] = {"pseudolife-daemon-rust": "sha256:" + "1" * 64, "pseudolife-pg": "sha256:" + "2" * 64}
        pg = "ghcr.io/pseudogiant-xr/pseudolife-pg:18-0.21.1"
        state["config"]["services"]["pseudolife-pg"]["image"] = pg
        if case == "wrong-index":
            state["wrong_index"] = pg
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, [*RELEASE, "--rollback-tag", "before-arm"])
        state = json.loads(state_path.read_text())
        if case == "wrong-index":
            assert result.returncode == 1 and "could not confirm linux/arm64" in result.stdout, result.stdout
            assert pg_stages(state) == ["pull", "pg-pull"]
            return
        assert result.returncode == 0, result.stdout + result.stderr
        assert json.loads(result.stdout)["postgres"]["state"] == "recreated", result.stdout
        assert "amd64 emulation" in result.stdout
        accepted = _accepted(env)
        if case == "move":
            # As in move --target-compose-file, replace only the removed
            # candidate by its committed copy. Compose itself computes the hashes.
            hashes = {}

            def config(args, *options):
                return subprocess.check_output(["docker", *args, "config", *options],
                                               env={**os.environ, "PSEUDOLIFE_IMAGE_TAG": "0.21.1"}, text=True)

            for call in state["calls"]:
                if call[:1] != ["compose"] or "up" not in call:
                    continue
                args = [str(accepted) if Path(item).name.startswith("docker-compose.engine-candidate-") else item
                        for item in call[:call.index("up")]]
                hashes[call[-1]] = dict(line.split() for line in config(args, "--hash", "*").splitlines())
                service = json.loads(config(args, "--format", "json"))["services"][call[-1]]
                if call[-1] == "pseudolife-pg":
                    # Rollback can reuse the previous amd64 image on an ARM Mac.
                    assert "platform" not in service
                else:
                    assert service["platform"] == "linux/arm64"
                assert service["image"] == (pg if call[-1] == "pseudolife-pg" else
                                            "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1")
            assert hashes[SERVICE]["pseudolife-pg"] == hashes["pseudolife-pg"]["pseudolife-pg"]
            return
        if case.endswith("rollback"):
            rollback = Path(json.loads(result.stdout)["rollback"]["overlay"])
            shutil.copyfile(rollback, accepted)
            service = json.loads(accepted.read_text())["services"][SERVICE]
            state["running"]["Config"]["Labels"].update(service["labels"])
            if case == "missing-rollback":
                state["orphaned"] = [service["image"]]
        else:
            state["emulated"] = "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1"
        state["calls"] = []
        state_path.write_text(json.dumps(state))
        original = accepted.read_bytes()
        image = json.loads(original)["services"][SERVICE]["image"]
        result = subprocess.run([binary, "installer", "engine", "prepare", "--engine", "rust", "--repo", str(repo)],
                                env=env, text=True, capture_output=True, timeout=60)
        assert accepted.read_bytes() == original
        assert not any(a[0] == "pull" for a in json.loads(state_path.read_text())["calls"])
        if case in ("emulated", "missing-rollback"):
            assert result.returncode == 1 and "docker pull --platform linux/arm64" in result.stderr, result.stderr
            if case == "missing-rollback":
                assert "docker tag" in result.stderr and image in result.stderr
        else:
            assert result.returncode == 0, result.stderr
            assert image.endswith("-before-arm")
            assert image in (accepted.parent / "docker-compose.engine-installer.yml").read_text()
