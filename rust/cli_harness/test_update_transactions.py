"""Fault-injected updater acceptance against isolated subprocess Docker stubs.

The native arm accepts the standard PSEUDOLIFE_RUST_BINARY lane candidate
or the explicit PSEUDOLIFE_UPDATE_TEST_BINARY override. No real Docker
command can resolve. The shared fixture is update_transactions_support.py;
the rest of these tests are in test_update_transactions_part2.py, which
another parity job runs at the same time.
"""
from contextlib import contextmanager, ExitStack
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

import pytest

from .update_transactions_support import (
    SERVICE,
    ARCHIVED_PYTHON,
    _native_binary,
    _await_file,
    BACKUP,
    DOCKER,
    host,
    run_arm,
    stages,
    _labels,
    _accepted,
    _rust_host,
)


@contextmanager
def _relocated_binary(source, destination):
    try:
        os.link(source, destination)
    except OSError:
        shutil.copyfile(source, destination)
    try:
        yield destination
    finally:
        destination.unlink(missing_ok=True)


def _command_fixture(tmp_path, source):
    """The shipped process boundary every update command crosses (run_cli):
    the first command `update --clients-only` runs, `docker inspect` of the
    daemon, is ``source`` (PSEUDOLIFE_DOCKER names it); any later command
    fails at once. It once rode the retired --python-runtime updater."""
    binary = _native_binary()
    if not binary:
        pytest.skip("native candidate required")
    script = tmp_path / "first_command.py"
    script.write_text("import pathlib\n"
                      "with pathlib.Path(__file__).with_name('invocations').open('a') as _log:\n"
                      "    _log.write('call\\n')\n"
                      "_first = pathlib.Path(__file__).with_name('first-command-ran')\n"
                      "if _first.exists():\n"
                      "    raise SystemExit(1)\n"
                      "_first.touch()\n" + source, encoding="utf-8")
    if os.name == "nt":
        docker = tmp_path / "docker.cmd"
        docker.write_text(f'@echo off\r\n"{sys.executable}" "{script}" %*\r\nexit /b %errorlevel%\r\n',
                          encoding="utf-8", newline="")
    else:
        import shlex
        docker = tmp_path / "docker"
        docker.write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(script))} \"$@\"\n",
                          encoding="utf-8", newline="\n")
        docker.chmod(0o755)
    env = {k: v for k, v in os.environ.items() if not k.startswith("PSEUDOLIFE_")}
    # CODEX_HOME too: the client steps resolve Codex's home from it, so an
    # inherited one would point a run that reaches them at the developer's.
    env.update(HOME=str(tmp_path), USERPROFILE=str(tmp_path), PSEUDOLIFE_MCP_DATA_DIR=str(tmp_path / "data"),
               PSEUDOLIFE_DOCKER=str(docker), CODEX_HOME=str(tmp_path / ".codex"))
    argv = [binary, "update", "--clients-only"]
    if os.name == "posix":
        # Background shells may ignore INT/HUP. Establish the fixture's own
        # dispositions in a fresh process without a threaded preexec_fn hook.
        bootstrap = ("import os, signal, sys; "
                     "[signal.signal(s, signal.SIG_DFL) for s in "
                     "(signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT, signal.SIGTSTP)]; "
                     "os.execv(sys.argv[1], sys.argv[1:])")
        argv = [sys.executable, "-c", bootstrap, *argv]
    return subprocess.Popen(argv, cwd=tmp_path, env=env, stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL)


def _await_process_end(pid):
    """Wait until process ``pid`` is gone, or a zombie nobody has reaped yet.

    The updater kills its command's whole process group but can wait only for
    its own child, so a grandchild may still show as running for a moment
    after the updater's exit (issue #2595). One it left alive fails here: the
    test's own program runs for 60 seconds, well past this bound."""
    stat = Path("/proc") / pid / "stat"
    deadline = time.monotonic() + 30
    while True:
        try:
            state = stat.read_text().rsplit(")", 1)[1].split()[0]
        except (FileNotFoundError, ProcessLookupError):
            return
        if state == "Z":
            return
        assert time.monotonic() < deadline, f"process {pid} outlived the cancelled update (state {state})"
        time.sleep(0.02)


@pytest.mark.skipif(sys.platform != "linux", reason="POSIX process-group cancellation")
@pytest.mark.parametrize("signal_name", ["SIGINT", "SIGTERM", "SIGHUP", "SIGQUIT"])
@pytest.mark.parametrize("resistant", [False, True])
def test_native_update_forwards_cancellation_to_owned_descendants(tmp_path, signal_name, resistant):
    import signal

    child = tmp_path / "child.py"
    if resistant:
        (tmp_path / "resist").touch()
    child.write_text('''import os, pathlib, signal, time
root = pathlib.Path(__file__).parent
def stop(signum, frame):
    (root / "child-signal").write_text(str(signum))
    if (root / "resist").exists():
        return
    raise SystemExit(0)
for signum in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT):
    signal.signal(signum, stop)
(root / "ready").write_text(str(os.getpid()))
deadline = time.monotonic() + 60
while not (root / "stop").exists() and time.monotonic() < deadline:
    time.sleep(.02)
''', encoding="utf-8")
    proc = _command_fixture(tmp_path, '''import pathlib, signal, subprocess, sys, time
root = pathlib.Path.cwd()
child = subprocess.Popen([sys.executable, str(root / "child.py")])
def stop(signum, frame):
    child.wait(timeout=10)
    raise SystemExit(128 + signum)
for signum in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT):
    signal.signal(signum, stop)
deadline = time.monotonic() + 60
while not (root / "stop").exists() and time.monotonic() < deadline:
    time.sleep(.02)
child.wait(timeout=10)
''')
    try:
        _await_file(tmp_path / "ready", proc)
        proc.send_signal(getattr(signal, signal_name))
        proc.wait(timeout=15)
        assert (tmp_path / "child-signal").exists(), "updater abandoned its child group"
        assert int((tmp_path / "child-signal").read_text()) == getattr(signal, signal_name)
        assert proc.returncode != 0
        # Interrupted, the update runs no further command.
        assert (tmp_path / "invocations").read_text().splitlines() == ["call"]
        _await_process_end((tmp_path / "ready").read_text())
    finally:
        (tmp_path / "stop").touch()
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=15)


@pytest.mark.skipif(sys.platform != "linux", reason="POSIX process-group cancellation")
def test_native_update_forwards_second_interrupt_during_cleanup(tmp_path):
    import signal

    child = tmp_path / "child.py"
    child.write_text("""import pathlib, signal, time
root = pathlib.Path(__file__).parent
count = 0
def stop(signum, frame):
    global count
    count += 1
    (root / f"signal-{count}").touch()
    if count == 2:
        raise SystemExit(0)
signal.signal(signal.SIGINT, stop)
(root / "ready").touch()
while not (root / "stop").exists():
    time.sleep(.02)
""", encoding="utf-8")
    proc = _command_fixture(tmp_path, """import pathlib, signal, subprocess, sys
signal.signal(signal.SIGINT, lambda *_: None)
child = subprocess.Popen([sys.executable, str(pathlib.Path.cwd() / "child.py")])
child.wait()
""")
    try:
        _await_file(tmp_path / "ready", proc)
        proc.send_signal(signal.SIGINT)
        _await_file(tmp_path / "signal-1", proc)
        proc.send_signal(signal.SIGINT)
        proc.wait(timeout=15)
        assert (tmp_path / "signal-2").exists(), "second interrupt never reached the owned group"
        assert proc.returncode != 0
        assert (tmp_path / "invocations").read_text().splitlines() == ["call"]
    finally:
        (tmp_path / "stop").touch()
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=15)


@pytest.mark.skipif(sys.platform != "linux", reason="POSIX job control")
def test_native_update_suspends_and_resumes_owned_command(tmp_path):
    import signal

    proc = _command_fixture(tmp_path, """import os, pathlib, signal, time
root = pathlib.Path.cwd()
def suspend(signum, frame):
    (root / "suspended").touch()
    os.kill(os.getpid(), signal.SIGSTOP)
    (root / "resumed").touch()
signal.signal(signal.SIGTSTP, suspend)
(root / "ready").touch()
while not (root / "stop").exists():
    time.sleep(.02)
""")
    try:
        _await_file(tmp_path / "ready", proc)
        proc.send_signal(signal.SIGTSTP)
        _await_file(tmp_path / "suspended", proc)
        deadline = time.monotonic() + 30
        state = Path(f"/proc/{proc.pid}/stat")
        while time.monotonic() < deadline:
            assert proc.poll() is None
            if state.read_text().split(")", 1)[1].split()[0] == "T":
                break
            time.sleep(.02)
        else:
            pytest.fail("updater did not suspend with its owned command")
        proc.send_signal(signal.SIGCONT)
        _await_file(tmp_path / "resumed", proc)
        (tmp_path / "stop").touch()
        # The update goes on past its resumed command and ends by itself.
        proc.wait(timeout=15)
    finally:
        (tmp_path / "stop").touch()
        proc.send_signal(signal.SIGCONT) if proc.poll() is None else None
        if proc.poll() is None:
            proc.terminate()
        proc.wait(timeout=15)


@pytest.mark.skipif(os.name != "nt", reason="Windows Job Object completion")
def test_native_update_does_not_wait_for_successful_background_helpers(tmp_path):
    proc = _command_fixture(tmp_path, '''import pathlib, subprocess, sys, time
source = """import pathlib, time
root = pathlib.Path.cwd()
(root / 'helper-ready').touch()
deadline = time.monotonic() + 60
while not (root / 'stop').exists() and time.monotonic() < deadline:
    (root / 'heartbeat').write_text(str(time.monotonic()))
    time.sleep(.05)
"""
subprocess.Popen([sys.executable, '-c', source], stdin=subprocess.DEVNULL,
                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
deadline = time.monotonic() + 30
while not pathlib.Path('helper-ready').exists() and time.monotonic() < deadline:
    time.sleep(.02)
pathlib.Path('ready').touch()
raise SystemExit(7)
''')
    try:
        _await_file(tmp_path / "ready", proc)
        # The update ends without waiting for its command's helper.
        proc.wait(timeout=10)
        before = (tmp_path / "heartbeat").read_text()
        deadline = time.monotonic() + 5
        while (tmp_path / "heartbeat").read_text() == before and time.monotonic() < deadline:
            time.sleep(.02)
        assert (tmp_path / "heartbeat").read_text() != before, "completed command killed its helper"
    finally:
        (tmp_path / "stop").touch()
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=15)


@pytest.mark.skipif(os.name != "nt", reason="Windows Git fsmonitor background service")
def test_native_update_preserves_git_fsmonitor(tmp_path):
    git = shutil.which("git")
    if not git:
        pytest.skip("Git required")
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
    subprocess.run([git, "init", "-q", str(tmp_path)], env=env, check=True, timeout=15)
    subprocess.run([git, "-C", str(tmp_path), "config", "core.fsmonitor", "true"],
                   env=env, check=True, timeout=15)
    # The command fails after its git status, so the update stops at this one
    # command boundary, as in the helper test above. A command that succeeded
    # sent the update on to the GitHub release lookup, a health check of the
    # absent daemon (a refused loopback connect takes about 2 s on Windows)
    # and the client steps (four Windows PowerShell starts since #2221),
    # about 5 s that hosted runners stretched past this budget (#2248). Job
    # release does not depend on the command's exit code; if it ever does,
    # neither this test nor the helper test covers a command that succeeded.
    proc = _command_fixture(tmp_path, f'''import os, pathlib, subprocess
env = {{k:v for k,v in os.environ.items() if not k.startswith('GIT_')}}
env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)
subprocess.run([{git!r}, 'status', '--porcelain'], env=env, check=True, timeout=15)
pathlib.Path('ready').touch()
raise SystemExit(7)
''')
    try:
        _await_file(tmp_path / "ready", proc)
        proc.wait(timeout=10)
        assert (tmp_path / "invocations").read_text().splitlines() == ["call"]
        status = subprocess.run([git, "-C", str(tmp_path), "fsmonitor--daemon", "status"],
                                env=env, capture_output=True, timeout=15)
        assert status.returncode == 0, "completed git status lost its fsmonitor daemon"
    finally:
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=15)
        subprocess.run([git, "-C", str(tmp_path), "fsmonitor--daemon", "stop"],
                       env=env, capture_output=True, timeout=15)


def test_native_transactions_use_the_standard_lane_candidate(monkeypatch):
    monkeypatch.delenv("PSEUDOLIFE_UPDATE_TEST_BINARY", raising=False)
    monkeypatch.setenv("PSEUDOLIFE_RUST_BINARY", "lane-candidate")
    assert _native_binary() == str(Path("lane-candidate").resolve())
    monkeypatch.setenv("PSEUDOLIFE_UPDATE_TEST_BINARY", "explicit-candidate")
    assert _native_binary() == str(Path("explicit-candidate").resolve())


@pytest.mark.parametrize("path", ["/", "/tmp"])
def test_fixture_df_emits_one_terminated_filesystem_record(tmp_path, monkeypatch, capsys, path):
    state_path = tmp_path / "fixture-state.json"
    state_path.write_text(json.dumps({"calls": []}))
    args = ["exec", "fixture-pg", "df", "-Pk", path]
    monkeypatch.setenv("UPDATE_FIXTURE_STATE", str(state_path))
    monkeypatch.setattr(sys, "argv", ["docker", *args])
    with pytest.raises(SystemExit) as stopped:
        exec(compile(DOCKER, "fixture-docker", "exec"), {})
    assert stopped.value.code == 0
    assert capsys.readouterr().out == (
        "Filesystem 1024-blocks Used Available Capacity Mounted on\n"
        "overlay 99999999 1 99999998 1% /\n"
    )
    assert json.loads(state_path.read_text())["calls"] == [args]


@pytest.mark.skipif(os.name == "nt", reason="the stand-ins write in place on Windows")
@pytest.mark.parametrize("script,args", [(DOCKER, ["port", "fixture-daemon", "8765/tcp"]), (BACKUP, [])],
                         ids=["docker", "backup"])
def test_a_stand_in_cut_short_while_it_saves_leaves_the_state_whole(tmp_path, script, args):
    # A file size limit of 0 stops the write where an interrupt can: after
    # the file is opened, before its content is there.
    state_path = tmp_path / "fixture-state.json"
    state = {"calls": [], "failure": "backup", "running": {"Id": "fixture-daemon"}}
    state_path.write_text(json.dumps(state))
    source = tmp_path / "stand_in.py"
    source.write_text(script)
    result = subprocess.run(["sh", "-c", 'ulimit -f 0; exec "$@"', "sh", sys.executable, "-B", str(source), *args],
                            env={**os.environ, "UPDATE_FIXTURE_STATE": str(state_path)},
                            capture_output=True, text=True, timeout=60)
    assert "File too large" in result.stderr, result.stdout + result.stderr
    assert json.loads(state_path.read_text()) == state


@pytest.mark.parametrize("running,deployed,failure,expected", [
    (True, False, "", "true"), (False, False, "", "false"),
    (False, True, "", "true"), (True, True, "recreated_stopped", "false"),
])
def test_fixture_running_format_preserves_pre_recreate_state(tmp_path, monkeypatch, capsys, running, deployed, failure, expected):
    state_path = tmp_path / "fixture-state.json"
    state_path.write_text(json.dumps({"calls": [], "running": {"State": {"Running": running}},
                                      "deployed": deployed, "failure": failure}))
    args = ["inspect", "-f", "{{.State.Running}}", "fixture-daemon"]
    monkeypatch.setenv("UPDATE_FIXTURE_STATE", str(state_path))
    monkeypatch.setattr(sys, "argv", ["docker", *args])
    with pytest.raises(SystemExit) as stopped:
        exec(compile(DOCKER, "fixture-docker", "exec"), {})
    assert stopped.value.code == 0
    assert capsys.readouterr().out == expected + "\n"


@pytest.mark.skipif(os.name == "nt", reason="POSIX checkout backup interpreter")
def test_fixture_backup_finds_bash_when_powershell_is_in_a_separate_directory(tmp_path, monkeypatch):
    powershell = tmp_path / "powershell-only" / "pwsh"
    powershell.parent.mkdir()
    real_which = shutil.which

    def which(command, *args, **kwargs):
        if command == "pwsh":
            return str(powershell)
        return real_which(command, *args, **kwargs)

    monkeypatch.setattr(shutil, "which", which)
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        assert real_which("docker", path=env["PATH"]) == env["PSEUDOLIFE_DOCKER"]
        assert real_which("bash", path=env["PATH"]), "fixture PATH hides its backup interpreter"
        result = subprocess.run(["bash", str(repo / "ops/backup.sh")], cwd=repo, env=env,
                                capture_output=True, text=True, timeout=30)
        assert result.returncode == 0, result.stdout + result.stderr
        assert json.loads(state_path.read_text())["calls"] == [["fixture-backup"]]
        directory = Path(env["UPDATE_FIXTURE_BACKUPS"])
        assert (directory / "pseudolife_memory-20260101-000001.sql.gz").is_file()
        assert (directory / "pseudolife_state-20260101-000001.tgz").is_file()


def _report_text(value):
    """Every string in a JSON report, decoded, one per line."""
    if isinstance(value, str):
        return value
    if isinstance(value, dict):
        value = list(value.values())
    return "\n".join(_report_text(v) for v in value) if isinstance(value, list) else ""


@pytest.mark.parametrize("kind", ["bind", "volume"])
@pytest.mark.parametrize("mode", ["checkout", "release", "engine"])
def test_new_mount_is_allowed_without_replacing_existing_data(tmp_path, kind, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, mode=mode) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["config"]["volumes"]["cache"] = {"name": "fixture-cache"}
        state["config"]["services"][SERVICE]["volumes"].append(
            {"type": kind, "source": "cache" if kind == "volume" else str(repo / "cache"),
             "target": "/new-cache"})
        state_path.write_text(json.dumps(state))
        args = ["--json", "--no-cache-prune", "--health-retries", "1", "--health-delay-ms", "0"]
        if mode == "release":
            args += ["--tag", "0.21.1", "--daemon-only"]
        else:
            args += ["--checkout", str(repo), "--no-test-login"]
            if mode == "engine":
                args += ["--engine", "rust"]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 0, result.stdout + result.stderr
        assert "up" in stages(json.loads(state_path.read_text()))


@pytest.mark.parametrize("failure", ["recreated_stopped", "recreated_restarting", "recreated_missing"])
def test_checkout_health_from_another_daemon_cannot_hide_stopped_recreation(tmp_path, failure):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, failure, "checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["replacement_id"] = "recreated-checkout-daemon"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-test-login",
                                           "--no-cache-prune", "--health-retries", "1", "--health-delay-ms", "0"])
        assert result.returncode == 1, result.stdout + result.stderr
        assert "recreated" in result.stdout and "rollback" in result.stdout.lower()
        assert "nothing was changed" not in result.stdout
        assert "before updating" not in result.stdout
        state = json.loads(state_path.read_text())
        if failure != "recreated_missing":
            assert ["inspect", "-f", "{{.State.Status}}", "recreated-checkout-daemon"] in state["calls"]


@pytest.mark.parametrize("target", ["/data/x", "/data/x/../y", "/"])
@pytest.mark.parametrize("kind", ["bind", "volume", "tmpfs"])
def test_new_mount_cannot_shadow_existing_data(tmp_path, target, kind):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["config"]["volumes"]["cache"] = {"name": "fixture-cache"}
        state["config"]["services"][SERVICE]["volumes"].append(
            {"type": kind, "source": "cache" if kind == "volume" else str(repo / "cache"), "target": target})
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "overlaps" in result.stdout and "remove" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("target,allowed", [("/data/cache:mode=1777", False), ("/data", False), ("/", False), ("/new-cache", True)])
def test_service_tmpfs_mounts_cannot_shadow_persistent_data(tmp_path, target, allowed):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        # Captured from `docker compose config --format json`: service-level
        # tmpfs remains a separate list, including mount options after ':'.
        state["config"]["services"][SERVICE]["tmpfs"] = [target]
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune"])
        assert result.returncode == (0 if allowed else 2), result.stdout + result.stderr
        if not allowed:
            assert "overlaps" in result.stdout or "persistent mount" in result.stdout
            assert "remove" in result.stdout or "restore" in result.stdout
            assert stages(json.loads(state_path.read_text())) == []


def test_optional_test_login_uses_selected_project_postgres(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        with ExitStack() as binaries:
            if os.name == "nt":
                # Keep the candidate beside our Docker stub: Rust checks its
                # executable directory and System32 before inherited PATH.
                destination = Path(env["PSEUDOLIFE_DOCKER"]).with_name(Path(binary).name)
                binary = binaries.enter_context(_relocated_binary(binary, destination))
            env["PSEUDOLIFE_TEST_PG_HOST_PORT"] = "127.0.0.1:5433"
            result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-cache-prune"])
        assert result.returncode == 0, result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        assert ["port", "fixture-pg", "5432/tcp"] in calls
        assert not any("pseudolife-mcp-postgres" in call for call in calls)
        assert any(call[:3] == ["exec", "-i", "fixture-pg"] and any("psql" in arg for arg in call) for call in calls)
        if os.name == "nt":
            retained = Path(binary).stat().st_size if Path(binary).exists() else 0
            assert retained == 0, f"test-login call retained {retained} bytes of executable scratch"


def test_builtin_backup_has_independent_container_deadlines(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        for name in ("backup.sh", "backup.ps1"):
            (repo / "ops" / name).unlink(missing_ok=True)
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune"])
        assert result.returncode == 0, result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        for command in ("pg_dump", "tar czf"):
            call = next(a for a in calls if a[0] == "exec" and any(command in v for v in a))
            assert call[2:5] == ["timeout", "--kill-after=5s", "3500s"]


def test_rollback_retention_leaves_other_projects_and_current_tag(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        args = ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune", "--keep-rollbacks", "0"]
        first = run_arm(repo, env, binary, args)
        assert first.returncode == 0, first.stdout + first.stderr
        state = json.loads(state_path.read_text())
        tag = next(call[-1] for call in state["calls"] if call[:1] == ["tag"])
        # New tags carry a project scope before their timestamp; legacy tags
        # and tags from another scope have no deletion authority here.
        prefix = tag.rsplit("-", 2)[0]
        own = prefix + "-20000101-000000"
        other = "pseudolife-daemon:0.21.0-pre-update-other-project-20000101-000000"
        legacy = "pseudolife-daemon:0.21.0-pre-update-19990101-000000"
        manual = own + "-keep"
        state["images"].update({own:"sha256:old-own", other:"sha256:other", legacy:"sha256:legacy", manual:"sha256:manual"})
        state.update(calls=[], deployed=False, list_images=True)
        state["running"]["Image"] = "sha256:validated"
        state_path.write_text(json.dumps(state))
        second = run_arm(repo, env, binary, args)
        assert second.returncode == 0, second.stdout + second.stderr
        calls = json.loads(state_path.read_text())["calls"]
        removed = [call[-1] for call in calls if call[:1] == ["rmi"]]
        assert own in removed
        assert other not in removed and legacy not in removed and tag not in removed
        assert manual not in removed


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("failure", ["", "backup", "up", "health"])
def test_ordinary_checkout_transaction_phase_parity(tmp_path, native, failure):
    binary = _native_binary() if native else None
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, failure, "checkout") as (repo, env, state_path):
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--no-test-login", "--no-cache-prune",
                                           "--json", "--health-retries", "1", "--health-delay-ms", "0",
                                           "--rollback-tag", "pre-fixture"])
        assert result.returncode == (1 if failure else 0), result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert stages(json.loads(state_path.read_text())) == (["backup"] if failure == "backup" else ["backup", "tag", "up"])
        assert report["clients"] is None


@pytest.mark.parametrize("script_backup", [True, False], ids=["checkout-script", "native-backup"])
@pytest.mark.parametrize("failure", ["", "version", "schema", "read", "missing_state"])
def test_native_checkout_scopes_backup_and_rollback_to_its_compose_project(tmp_path, script_backup, failure):
    """Plain checkout retains project scoping and Python's health-only gate."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, failure, "checkout") as (repo, env, state_path):
        if not script_backup:
            (repo / "ops" / ("backup.ps1" if os.name == "nt" else "backup.sh")).unlink()
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--no-test-login", "--no-cache-prune",
                                           "--json", "--health-retries", "1", "--health-delay-ms", "0",
                                           "--rollback-tag", "pre-fixture"])
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        calls = state["calls"]
        assert not any("pseudolife-mcp-daemon" in args or "pseudolife-mcp-postgres" in args for args in calls)
        if script_backup:
            backup = next(args for args in calls if args[:1] == ["fixture-backup"])
            flags = ("-Container", "-DaemonContainer", "-User", "-Db") if os.name == "nt" else (
                "--container", "--daemon-container", "--user", "--db")
            assert [backup[backup.index(flag) + 1] for flag in flags] == ["fixture-pg", "fixture-daemon", "fixture", "fixture"]
        else:
            backup = next(args for args in calls if args[:1] == ["exec"] and any("pg_dump" in part for part in args))
            from psycopg.conninfo import conninfo_to_dict
            assert backup[1] == "fixture-pg" and backup[-3:-1] == ["5432", "fixture"]
            assert conninfo_to_dict(backup[-1]) == {"dbname": "fixture"}
        assert stages(state) == ["backup", "tag", "up"]
        report = json.loads(result.stdout)
        assert report["clients"] is None
        if failure != "incomplete":
            assert ["inspect", "-f", "{{.Image}}|{{.Config.Image}}", "fixture-daemon"] in calls
            assert report["rollback"]["state"] == "tagged"
            assert state["images"][report["rollback"]["tag"]] == "sha256:validated"


@pytest.mark.parametrize("failure", ["missing_project_daemon", "ambiguous_project_daemon"])
def test_checkout_discovery_never_falls_back_to_another_projects_global_daemon(tmp_path, failure):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, failure, "checkout") as (repo, env, state_path):
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--allow-dirty", "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert stages(state) == []
        assert not any("pseudolife-mcp-daemon" in args or "pseudolife-mcp-postgres" in args for args in state["calls"])
        assert "restore its Compose project" in result.stdout


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("failure", ["", "build", "provision", "backup", "incomplete", "up", "health", "version", "schema", "read"])
def test_engine_activation_faults_preserve_rollback_and_retry_guard(tmp_path, native, failure):
    binary = _native_binary() if native else None
    if native and not binary:
        pytest.skip("native binary build is owned by the parent; set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, failure, "engine") as (repo, env, state_path):
        args = ["--checkout", str(repo), "--engine", "rust", "--no-test-login", "--no-cache-prune", "--json",
                "--health-retries", "1", "--health-delay-ms", "0", "--rollback-tag", "pre-fixture"]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == (1 if failure else 0), result.stdout + result.stderr
        report = json.loads(result.stdout)
        state = json.loads(state_path.read_text())
        observed = stages(state)
        # The rollback tag precedes the build (which may move the running
        # image's name); the build and the model provisioning precede the
        # backup and the recreate.
        expected = (["tag", "build"] if failure in ("build", "provision") else ["tag", "build", "backup"]
                    if failure in ("backup", "incomplete") else ["tag", "build", "backup", "up"])
        assert observed == expected
        provisions = [i for i, a in enumerate(state["calls"]) if a[:1] == ["run"] and "provision" in a]
        if failure == "build":
            assert provisions == []
        else:
            build = next(i for i, a in enumerate(state["calls"]) if a[:1] == ["compose"] and "build" in a)
            assert len(provisions) == 1 and build < provisions[0]
            run = state["calls"][provisions[0]]
            # Exactly the overlay's model directory and volume the replacement runs with.
            assert run == ["run", "--rm", "-e", "PSEUDOLIFE_DAEMON_MODELS_DIR=/models",
                           "--mount", "type=volume,src=fixture-project_pseudolife_rust_models,dst=/models",
                           "--entrypoint", "pseudolife-daemon", "pseudolife-daemon-rust:checkout",
                           "provision", "models", "--if-missing"]
            create = next(i for i, a in enumerate(state["calls"]) if a[:2] == ["volume", "create"])
            assert create < provisions[0]
            assert state["calls"][create][-1] == "fixture-project_pseudolife_rust_models"
            assert "com.docker.compose.volume=pseudolife_rust_models" in state["calls"][create]
            later = [i for i, a in enumerate(state["calls"]) if a[:1] == ["fixture-backup"]
                     or a[:1] == ["exec"] and any("pg_dump" in s for s in a)]
            assert all(provisions[0] < i for i in later)
        selection = repo / "data/update-engine/docker-compose.engine.json"
        assert selection.exists() is (not failure)
        assert report["rollback"]["tag"] == "pseudolife-daemon-python:0.21.0-pre-fixture"
        assert report["rollback"]["state"] == "tagged"
        if failure in ("build", "provision", "backup", "incomplete"):
            assert "nothing was deployed" in result.stdout
            assert "the running image keeps its rollback tag pseudolife-daemon-python:0.21.0-pre-fixture" in result.stdout
            # Only a build that succeeded moved :checkout to an unvalidated image.
            assert ("pseudolife-daemon-rust:checkout now names the unvalidated build" in result.stdout) \
                is (failure != "build")
            assert "to roll back:" not in result.stdout
        else:
            assert Path(report["rollback"]["overlay"]).is_file()
            assert report["rollback"]["state"] == "tagged"
        if failure in ("health", "version", "schema", "read"):
            reason = {"health": '/health reported status "error" instead of "ok"',
                      "version": 'version "wrong" instead of "0.21.1"', "schema": "schema 59 instead of 58",
                      "read": "the authenticated bank read was refused"}[failure]
            text = _report_text(report)
            assert reason in text and "last of 1 checks" in text, text
        if failure in ("health", "version", "schema", "read"):
            retry = run_arm(repo, env, binary, args)
            assert retry.returncode == 2, retry.stdout + retry.stderr
            assert stages(json.loads(state_path.read_text())) == observed
            assert "rollback" in retry.stdout.lower()


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_same_engine_checkout_rerun_tags_the_running_image_before_rebuilding_it(tmp_path, native):
    """Docker's containerd image store no longer resolves an image's ID once
    a build moved the only tag naming it: a Rust-to-Rust rerun must tag the
    running image for rollback before it rebuilds :checkout."""
    binary = _native_binary() if native else None
    if native and not binary:
        pytest.skip("native binary build is owned by the parent; set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "", "engine") as (repo, env, state_path):
        args = ["--checkout", str(repo), "--engine", "rust", "--no-test-login", "--no-cache-prune", "--json",
                "--health-retries", "1", "--health-delay-ms", "0"]
        first = run_arm(repo, env, binary, [*args, "--rollback-tag", "pre-first"])
        assert first.returncode == 0, first.stdout + first.stderr
        state = json.loads(state_path.read_text())
        running = state["running"]["Image"]
        assert running == state["images"]["pseudolife-daemon-rust:checkout"]
        before = len(state["calls"])
        second = run_arm(repo, env, binary, [*args, "--rollback-tag", "pre-second"])
        assert second.returncode == 0, second.stdout + second.stderr
        state = json.loads(state_path.read_text())
        calls = state["calls"][before:]
        assert stages({"calls": calls}) == ["tag", "build", "backup", "up"]
        tag = next(a for a in calls if a[:1] == ["tag"])
        assert tag == ["tag", running, "pseudolife-daemon-rust:0.21.1-pre-second"]
        assert state["images"]["pseudolife-daemon-rust:0.21.1-pre-second"] == running
        assert running not in state["orphaned"]
        assert state["running"]["Image"] != running


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_checkout_switch_back_to_python_leaves_the_rust_model_volume(tmp_path, native):
    """The Rust daemon's /models volume comes from the checkout overlay;
    switching back to Python may leave that cache, and is not refused as a
    dropped persistent mount."""
    binary = _native_binary() if native else None
    if native and not binary:
        pytest.skip("native binary build is owned by the parent; set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "", "engine") as (repo, env, state_path):
        common = ["--checkout", str(repo), "--no-test-login", "--no-cache-prune", "--json",
                  "--health-retries", "1", "--health-delay-ms", "0"]
        first = run_arm(repo, env, binary, [*common, "--engine", "rust", "--rollback-tag", "pre-rust"])
        assert first.returncode == 0, first.stdout + first.stderr
        assert any(m["Destination"] == "/models" for m in json.loads(state_path.read_text())["running"]["Mounts"])
        back = run_arm(repo, env, binary, [*common, "--engine", "python", "--rollback-tag", "pre-python"])
        assert back.returncode == 0, back.stdout + back.stderr
        state = json.loads(state_path.read_text())
        assert not any(m["Destination"] == "/models" for m in state["running"]["Mounts"])
        assert state["running"]["Config"]["Labels"]["org.pseudolife.engine"] == "python"


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("target", ["rust", "python"])
def test_missing_checkout_rust_overlay_is_refused_before_any_tag(tmp_path, native, target):
    """A Rust checkout without ops/docker-compose.rust-daemon.yml cannot be
    held to its model volume: both a rerun and a switch to Python refuse
    before the rollback tag, rather than tag and then fail (or report a
    dropped mount)."""
    binary = _native_binary() if native else None
    if native and not binary:
        pytest.skip("native binary build is owned by the parent; set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "", "engine") as (repo, env, state_path):
        common = ["--checkout", str(repo), "--no-test-login", "--no-cache-prune", "--json",
                  "--health-retries", "1", "--health-delay-ms", "0"]
        first = run_arm(repo, env, binary, [*common, "--engine", "rust", "--rollback-tag", "pre-rust"])
        assert first.returncode == 0, first.stdout + first.stderr
        (repo / "ops/docker-compose.rust-daemon.yml").unlink()
        state = json.loads(state_path.read_text())
        before, images = len(state["calls"]), dict(state["images"])
        selection = repo / "data/update-engine/docker-compose.engine.json"
        accepted = selection.read_bytes()
        second = run_arm(repo, env, binary, [*common, "--engine", target, "--rollback-tag", "pre-second"])
        assert second.returncode == 2, second.stdout + second.stderr
        assert "cannot resolve the Compose project" in second.stdout and "nothing was changed" in second.stdout
        after = json.loads(state_path.read_text())
        assert stages({"calls": after["calls"][before:]}) == []
        assert after["images"] == images and selection.read_bytes() == accepted


RETIRED_PYTHON = "this checkout cannot build the Python daemon"


@pytest.mark.parametrize("checkout", ["no-build", "stale-build"])
def test_retired_python_checkout_deploy_is_refused_before_any_change(tmp_path, checkout):
    """A checkout without the retired Python image's build cannot rebuild a
    Python daemon: `up --build` would build nothing and could report the old
    image as deployed. Refused before the backup, the rollback tag or a
    build, naming the move to Rust. `stale-build`: the resolved config (say,
    from an override) still names ops/Dockerfile.daemon, which is gone."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, "", "checkout", python_build=checkout == "stale-build") as (repo, env, state_path):
        if checkout == "stale-build":
            (repo / "ops/Dockerfile.daemon").unlink()
        images = dict(json.loads(state_path.read_text())["images"])
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--no-test-login", "--no-cache-prune",
                                           "--json", "--health-retries", "1", "--health-delay-ms", "0",
                                           "--rollback-tag", "pre-fixture"])
        assert result.returncode == 2, result.stdout + result.stderr
        steps = "\n".join(json.loads(result.stdout)["steps"])
        assert RETIRED_PYTHON in steps and "nothing was changed" in steps, steps
        assert "pseudolife-mcp update --engine rust --checkout" in steps and str(repo) in steps, steps
        state = json.loads(state_path.read_text())
        assert stages(state) == [] and state["images"] == images


def test_switch_to_the_retired_python_engine_is_refused_before_any_change(tmp_path):
    """--engine python on a checkout without ops/Dockerfile.daemon is refused
    before the rollback tag or a build; the Rust daemon it runs stays. The
    near miss: the same checkout's Rust activation still deploys."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, "", "engine", python_build=False) as (repo, env, state_path):
        common = ["--checkout", str(repo), "--no-test-login", "--no-cache-prune", "--json",
                  "--health-retries", "1", "--health-delay-ms", "0"]
        first = run_arm(repo, env, binary, [*common, "--engine", "rust", "--rollback-tag", "pre-rust"])
        assert first.returncode == 0, first.stdout + first.stderr
        state = json.loads(state_path.read_text())
        assert stages(state) == ["tag", "build", "backup", "up"]
        before, images = len(state["calls"]), dict(state["images"])
        selection = repo / "data/update-engine/docker-compose.engine.json"
        accepted = selection.read_bytes()
        back = run_arm(repo, env, binary, [*common, "--engine", "python", "--rollback-tag", "pre-python"])
        assert back.returncode == 2, back.stdout + back.stderr
        steps = "\n".join(json.loads(back.stdout)["steps"])
        assert RETIRED_PYTHON in steps and "nothing was changed" in steps, steps
        after = json.loads(state_path.read_text())
        assert stages({"calls": after["calls"][before:]}) == []
        assert after["images"] == images and selection.read_bytes() == accepted
        assert after["running"]["Config"]["Labels"]["org.pseudolife.engine"] == "rust"


@pytest.mark.parametrize("target", ["rust", "python"])
def test_native_checkout_still_refuses_an_undeclared_mount_beside_the_rust_model_volume(tmp_path, target):
    """The overlay supplies only the /models volume: a running Rust daemon's
    other mount that no Compose file declares is still a dropped mount, on a
    rerun and on a switch to Python, and nothing changes."""
    binary = _native_binary()
    if not binary:
        pytest.skip("native binary build is owned by the parent; set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "", "engine") as (repo, env, state_path):
        common = ["--checkout", str(repo), "--no-test-login", "--no-cache-prune", "--json",
                  "--health-retries", "1", "--health-delay-ms", "0"]
        first = run_arm(repo, env, binary, [*common, "--engine", "rust", "--rollback-tag", "pre-rust"])
        assert first.returncode == 0, first.stdout + first.stderr
        state = json.loads(state_path.read_text())
        assert any(m["Destination"] == "/models" for m in state["running"]["Mounts"])
        state["running"]["Mounts"].append({"Destination": "/srv/x", "Source": str(tmp_path / "extra"),
                                           "Type": "bind", "RW": True})
        state_path.write_text(json.dumps(state))
        selection = repo / "data/update-engine/docker-compose.engine.json"
        accepted = selection.read_bytes()
        before = len(state["calls"])
        images = dict(state["images"])
        second = run_arm(repo, env, binary, [*common, "--engine", target, "--rollback-tag", "pre-second"])
        assert second.returncode == 2, second.stdout + second.stderr
        assert "the Compose configuration drops a daemon mount" in second.stdout
        assert "nothing was changed" in second.stdout
        after = json.loads(state_path.read_text())
        assert stages({"calls": after["calls"][before:]}) == []
        assert after["images"] == images
        assert selection.read_bytes() == accepted
        assert not (repo / "data/update-engine/docker-compose.python-accepted.json").exists()


@pytest.mark.parametrize("models", ["volume", "legacy"])
def test_rust_to_rust_rollback_keeps_the_model_directory_the_daemon_ran_with(tmp_path, models):
    """The native updater prints the restore command for a failed Rust-to-Rust
    rerun: with the checkout overlay's /models volume when the running daemon
    uses it, without it for one that read /data/models. The file lists are the
    frozen Python updater's, recorded on 14 November 2026, when both agreed."""
    import re
    binary = _native_binary()
    if not binary:
        pytest.skip("native binary build is owned by the parent; set PSEUDOLIFE_RUST_BINARY")
    expected = {"volume": ["docker-compose.yml", "docker-compose.rust-daemon.yml", "docker-compose.rollback.json"],
                "legacy": ["docker-compose.yml", "docker-compose.rollback.json"]}
    for arm, native in (("native", binary),):
        with host(tmp_path / arm, "", "engine") as (repo, env, state_path):
            args = ["--checkout", str(repo), "--engine", "rust", "--no-test-login", "--no-cache-prune", "--json",
                    "--health-retries", "1", "--health-delay-ms", "0"]
            first = run_arm(repo, env, native, [*args, "--rollback-tag", "pre-first"])
            assert first.returncode == 0, first.stdout + first.stderr
            state = json.loads(state_path.read_text())
            assert "PSEUDOLIFE_DAEMON_MODELS_DIR=/models" in state["running"]["Config"]["Env"]
            assert any(m["Destination"] == "/models" for m in state["running"]["Mounts"])
            if models == "legacy":
                # A daemon an earlier checkout overlay created, on /data/models.
                state["running"]["Config"]["Env"].remove("PSEUDOLIFE_DAEMON_MODELS_DIR=/models")
                state["running"]["Mounts"] = [m for m in state["running"]["Mounts"] if m["Destination"] != "/models"]
            state["failure"] = "up"
            state_path.write_text(json.dumps(state))
            second = run_arm(repo, env, native, [*args, "--rollback-tag", "pre-second"])
            assert second.returncode == 1, second.stdout + second.stderr
            text = _report_text(json.loads(second.stdout))
            assert "to roll back:" in text
            restore = next(line for line in text.splitlines() if "docker compose" in line and " up " in line)
            # The Compose files of the recreate, not the selection copy after it.
            command = restore[restore.index("docker compose"):restore.index(" up ")]
            found = [re.sub(r"rollback-.*\.json$", "rollback.json", name)
                     for name in re.findall(r"[\w.\-]+\.(?:yml|json)", command)]
            assert found == expected[models], restore


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("failure", ["", "pull", "backup", "up", "health", "version"])
def test_release_fault_chronology_and_no_client_movement(tmp_path, native, failure):
    binary = _native_binary() if native else None
    if native and not binary:
        pytest.skip("native binary build is owned by the parent; set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, failure) as (repo, env, state_path):
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1", "--rollback-tag", "pre-fixture"])
        assert result.returncode == (1 if failure else 0), result.stdout + result.stderr
        report = json.loads(result.stdout)
        observed = stages(json.loads(state_path.read_text()))
        assert observed == (["pull"] if failure == "pull" else ["pull", "backup"] if failure == "backup" else ["pull", "backup", "tag", "up"])
        assert report["clients"] is None
        if failure in ("health", "version"):
            assert "--daemon-url http://127.0.0.1:9876" in result.stdout
            assert "image setting won" not in result.stdout
        if failure not in ("pull", "backup"):
            assert report["rollback"]["state"] == "tagged"


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("failure", ["old_schema", "pending_import", "unreadable_schema", "imported_weights"])
def test_checkout_d2_guard_is_reached_before_backup_and_accepts_imported_row(tmp_path, native, failure):
    binary = _native_binary() if native else None
    if native and not binary:
        pytest.skip("native binary build is owned by the parent; set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, failure, "engine") as (repo, env, state_path):
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--engine", "rust", "--no-test-login", "--no-cache-prune",
                                           "--json", "--health-retries", "1", "--rollback-tag", "pre-fixture"])
        assert result.returncode == (0 if failure == "imported_weights" else 2), result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        sql = [a[-1] for a in state["calls"] if "psql" in a and "-Atc" in a]
        assert sql and "schema_version" in sql[0]
        if failure == "imported_weights":
            assert any("cms_counters" in query for query in sql)
            assert stages(state) == ["tag", "build", "backup", "up"]
            assert not any("test ! -e /data/memory_state/weights.pt" in " ".join(a) for a in state["calls"])
        else:
            assert stages(state) == []
            assert "import" in result.stdout.lower()


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_rust_activation_keeps_rust_and_refuses_a_switch_back(tmp_path, native):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        common = ["--daemon-only", "--json", "--health-retries", "1", "--health-delay-ms", "0"]
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", *common, "--rollback-tag", "pre-rust"])
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert stages(state) == ["pull", "backup", "tag", "up"]
        pull = next(a for a in state["calls"] if a[:1] == ["pull"])
        assert pull == ["pull", "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1"]
        provision = next(i for i, a in enumerate(state["calls"]) if a[:1] == ["run"] and "provision" in a)
        backup = next(i for i, a in enumerate(state["calls"]) if a[:1] == ["fixture-backup"])
        assert provision < backup
        assert "type=volume,src=fixture-state,dst=/data" in state["calls"][provision]
        assert "--if-missing" in state["calls"][provision]
        assert "PSEUDOLIFE_DAEMON_MODELS_DIR=/data/models" in state["calls"][provision]
        assert "--volumes-from" not in state["calls"][provision]
        up = next(a for a in state["calls"] if a[:1] == ["compose"] and "up" in a)
        assert any(v.endswith("docker-compose.rust-ghcr.yml") for v in up)
        assert "--no-build" in up and "--no-deps" in up
        tag = next(a for a in state["calls"] if a[:1] == ["tag"])
        assert tag[-1].startswith("ghcr.io/pseudogiant-xr/pseudolife-daemon:") and tag[-1].endswith("-pre-rust")
        labels = _labels(state_path)
        assert labels["org.pseudolife.engine"] == "rust" and labels["org.pseudolife.release"] == "0.21.1"
        first = labels["org.pseudolife.activation"]
        accepted = json.loads(_accepted(env).read_text())["services"][SERVICE]["labels"]
        assert accepted["org.pseudolife.activation"] == first
        report = json.loads(result.stdout)
        assert report["rollback"]["state"] == "tagged" and Path(report["rollback"]["overlay"]).is_file()

        # An unset engine keeps Rust and records a fresh accepted activation.
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--reinstall", *common, "--rollback-tag", "pre-keep"])
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert [a for a in state["calls"] if a[:1] == ["pull"]][-1][-1].endswith("pseudolife-daemon-rust:0.21.1")
        assert [a for a in state["calls"] if a[:1] == ["tag"]][-1][-1].startswith("ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:")
        labels = _labels(state_path)
        assert labels["org.pseudolife.engine"] == "rust" and labels["org.pseudolife.activation"] != first

        # The Python daemon is retired: release mode refuses the switch back
        # before it touches anything.
        before = len(json.loads(state_path.read_text())["calls"])
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "python", "--tag", "0.21.1", "--reinstall", *common, "--rollback-tag", "pre-back"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "--engine python is retired for release updates" in result.stdout + result.stderr
        assert json.loads(state_path.read_text())["calls"][before:] == []
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("failure", ["pull", "provision", "backup", "up", "health", "version", "read"])
def test_release_rust_activation_faults_never_commit_the_selection(tmp_path, native, failure):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, failure) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        # Docker gives the recreated container an ID of its own.
        state["replacement_id"] = "replaced-daemon"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--health-delay-ms", "0", "--rollback-tag", "pre-fixture"])
        assert result.returncode == 1, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        expected = {"pull": ["pull"], "provision": ["pull"], "backup": ["pull", "backup"]}
        assert stages(state) == expected.get(failure, ["pull", "backup", "tag", "up"])
        assert not _accepted(env).exists()
        if failure == "pull":
            assert "restore registry access or select a published Rust daemon" in result.stdout
        if failure in expected:
            assert not any(a[:1] == ["tag"] for a in state["calls"])
        else:
            assert json.loads(result.stdout)["rollback"]["state"] == "tagged"
            assert "rollback" in result.stdout.lower()
        if failure in ("health", "version", "read"):
            # The recreated container never passed its gate: a plain retry
            # checks it once more (issue #2740) and must not treat it as an
            # accepted Rust selection.
            retry = run_arm(repo, env, binary if native else None,
                            ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
            assert retry.returncode == 1, retry.stdout + retry.stderr
            assert "the update to 0.21.1 did not finish, and " in retry.stdout, retry.stdout
            assert "To go back to release 0.21.0 instead:" in retry.stdout and "docker compose" in retry.stdout, retry.stdout
            assert not _accepted(env).exists()
            assert stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "up"]


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("engine", ["", "rust"])
def test_release_refuses_to_recreate_without_project_files_or_an_env_file(tmp_path, native, engine):
    # The daemon's labels name no Compose file on this host and no env file:
    # recreating from the release's files would reset the Postgres password,
    # the volume names and the bearer. Both updaters refuse first, with the
    # same words (the G2 default's fallback warning repeats them: CLI-UPDATE
    # update-current-noop).
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["running"]["Config"]["Labels"] = {"com.docker.compose.project": "fixture-project",
                                                "com.docker.compose.service": SERVICE}
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"]
        if engine:
            args = ["--engine", engine, *args]
        result = run_arm(repo, env, binary if native else None, args)
        assert result.returncode == 2, result.stdout + result.stderr
        assert "compose files are gone and no env file was found beside them" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_rust_models_go_to_their_own_volume_outside_the_backed_up_state(tmp_path, native):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        daemon = state["config"]["services"][SERVICE]
        daemon["environment"]["PSEUDOLIFE_DAEMON_MODELS_DIR"] = "/models"
        daemon["volumes"].append({"type": "volume", "source": "pseudolife_rust_models", "target": "/models"})
        state["config"]["volumes"]["pseudolife_rust_models"] = {"name": "fixture-project_pseudolife_rust_models"}
        state_path.write_text(json.dumps(state))
        # No --daemon-only: an engine change still moves no client.
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--json", "--health-retries", "1",
                          "--rollback-tag", "pre-models"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert json.loads(result.stdout)["clients"] is None
        calls = json.loads(state_path.read_text())["calls"]
        create = next(a for a in calls if a[:2] == ["volume", "create"])
        assert create[-1] == "fixture-project_pseudolife_rust_models"
        assert "com.docker.compose.project=fixture-project" in create
        assert "com.docker.compose.volume=pseudolife_rust_models" in create
        provision = next(a for a in calls if a[:1] == ["run"] and "provision" in a)
        assert "type=volume,src=fixture-project_pseudolife_rust_models,dst=/models" in provision
        assert "PSEUDOLIFE_DAEMON_MODELS_DIR=/models" in provision
        assert not any(v.endswith("dst=/data") for v in provision)


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("labelled", [False, True], ids=["bundled-overlay", "labelled-overlay"])
def test_release_rust_models_mount_does_not_block_a_rerun(tmp_path, native, labelled):
    # Once the Rust daemon runs with the overlay's /models volume, a plain
    # Rust rerun keeps it: it may not be refused as "the Compose
    # configuration drops a daemon mount".
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["models_overlay"] = True
        state_path.write_text(json.dumps(state))
        common = ["--daemon-only", "--json", "--health-retries", "1", "--health-delay-ms", "0"]
        arm = binary if native else None
        first = run_arm(repo, env, arm, ["--engine", "rust", "--tag", "0.21.1", *common, "--rollback-tag", "to-rust"])
        assert first.returncode == 0, first.stdout + first.stderr
        state = json.loads(state_path.read_text())
        assert any(m["Destination"] == "/models" for m in state["running"]["Mounts"])
        if labelled:
            # Compose records the overlay it was created with: the rerun
            # then checks against that file, not the bundled copy.
            up = next(a for a in state["calls"] if a[:1] == ["compose"] and "up" in a)
            overlay = next(v for v in up if v.endswith("docker-compose.rust-ghcr.yml"))
            labels = state["running"]["Config"]["Labels"]
            labels["com.docker.compose.project.config_files"] += "," + overlay
            state_path.write_text(json.dumps(state))
        rerun = run_arm(repo, env, arm, ["--engine", "rust", "--tag", "0.21.1", "--reinstall", *common,
                                         "--rollback-tag", "rerun"])
        assert rerun.returncode == 0, rerun.stdout + rerun.stderr
        assert "drops a daemon mount" not in rerun.stdout + rerun.stderr
        state = json.loads(state_path.read_text())
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"
        assert any(m["Destination"] == "/models" for m in state["running"]["Mounts"])


def test_release_rust_rerun_still_refuses_dropping_another_mount(tmp_path):
    # Near miss for the row above: the rerun keeps the models volume, but a
    # mount the Compose configuration no longer declares is still refused.
    # Native release mode checks every mount; the Python release updater
    # checks only /data, so this row is native-only.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["models_overlay"] = True
        state_path.write_text(json.dumps(state))
        common = ["--daemon-only", "--json", "--health-retries", "1", "--health-delay-ms", "0"]
        first = run_arm(repo, env, binary, ["--engine", "rust", "--tag", "0.21.1", *common, "--rollback-tag", "to-rust"])
        assert first.returncode == 0, first.stdout + first.stderr
        state = json.loads(state_path.read_text())
        state["running"]["Mounts"].append({"Type": "volume", "Name": "fixture-cache", "Destination": "/cache", "RW": True})
        before = len(state["calls"])
        state_path.write_text(json.dumps(state))
        back = run_arm(repo, env, binary, ["--tag", "0.21.1", "--reinstall", *common, "--rollback-tag", "rerun"])
        assert back.returncode == 2, back.stdout + back.stderr
        assert "drops a daemon mount" in back.stdout
        state = json.loads(state_path.read_text())
        assert stages({"calls": state["calls"][before:]}) == []
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_engine_change_requires_a_backup(tmp_path, native):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--no-backup", "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "require a backup" in result.stdout + result.stderr
        assert json.loads(state_path.read_text())["calls"] == []


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("case", ["misplaced_models", "newer_bank"])
def test_release_rust_refuses_before_pulling_or_backing_up(tmp_path, native, case):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        if case == "misplaced_models":
            state["config"]["services"][SERVICE]["environment"]["PSEUDOLIFE_DAEMON_MODELS_DIR"] = "/models"
        else:
            # The running daemon reports v59; the image's probe says 58.
            state["running_schema"] = 59
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert stages(state) == ([] if case == "misplaced_models" else ["pull"])
        assert ("no persistent volume" if case == "misplaced_models" else "newer than") in result.stdout


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_rust_host_keeps_its_daemon_when_a_release_has_no_rust_image(tmp_path, native):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        common = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"]
        first = run_arm(repo, env, binary if native else None, ["--engine", "rust", *common, "--rollback-tag", "pre-a"])
        assert first.returncode == 0, first.stdout + first.stderr
        state = json.loads(state_path.read_text())
        state["failure"] = "pull"
        before = len(state["calls"])
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None, [*common, "--reinstall", "--rollback-tag", "pre-b"])
        assert result.returncode == 1, result.stdout + result.stderr
        assert "keeps its current Rust daemon" in result.stdout
        state = json.loads(state_path.read_text())
        assert stages({"calls": state["calls"][before:]}) == ["pull"]
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("case", ["unchosen", "unpublished", "chose-python", "chose-python-then-rust",
                                  "corrupt-choice", "binary-choice", "working-dir"])
def test_release_moves_every_python_host_to_rust(tmp_path, native, case):
    # Maintainer, 27 November 2026: the Python daemon is retired, so a release
    # update moves a Python host to Rust whatever it recorded, and refuses a
    # release that publishes no Rust image instead of updating Python.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_published"] = case != "unpublished"
        state_path.write_text(json.dumps(state))
        if case == "chose-python":
            # `--engine python` leaves an accepted python record: the host chose.
            accepted = _accepted(env)
            accepted.parent.mkdir(parents=True)
            accepted.write_text(json.dumps({"services": {SERVICE: {"image": "py", "labels": {
                "org.pseudolife.engine": "python", "org.pseudolife.activation": "chosen",
                "org.pseudolife.release": "0.21.0"}}}}))
        choice = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/engine-choice.json"
        if case == "chose-python-then-rust":
            choice.parent.mkdir(parents=True, exist_ok=True)
            choice.write_text('{"engine": "python"}\n')
        if case == "corrupt-choice":
            choice.parent.mkdir(parents=True, exist_ok=True)
            choice.write_text("{not json")
        if case == "binary-choice":
            # Not UTF-8 (Codex, round 3 delta): a warning, never a crash.
            choice.parent.mkdir(parents=True, exist_ok=True)
            choice.write_bytes(b"\xff\xfe{\x00")
        if case == "working-dir":
            state = json.loads(state_path.read_text())
            state["config"]["services"][SERVICE]["working_dir"] = "/data"
            state_path.write_text(json.dumps(state))
        args = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1", "--rollback-tag", "pre-default"]
        if case == "chose-python-then-rust":
            # A named engine beats a recorded choice.
            args = ["--engine", "rust", *args]
        result = run_arm(repo, env, binary if native else None, args)
        state = json.loads(state_path.read_text())
        pulled = [a[-1] for a in state["calls"] if a[:1] == ["pull"]]
        if case == "unpublished":
            assert result.returncode == 2, result.stdout + result.stderr
            assert "could not confirm a published rust daemon image" in result.stdout
            assert "after 1 February 2027 may" in result.stdout
            assert pulled == [] and "backup" not in stages(state)
            assert (_labels(state_path) or {}).get("org.pseudolife.engine", "python") == "python"
            return
        assert result.returncode == 0, result.stdout + result.stderr
        assert pulled == ["ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1"]
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"
        moved = "moving this host from the retired python daemon to the rust daemon" in result.stdout
        assert "after 1 February 2027 may" not in result.stdout
        assert moved == (case != "chose-python-then-rust")
        if case in ("corrupt-choice", "binary-choice"):
            assert "cannot read the engine choice" in result.stdout
            assert "no recorded choice keeps it" in result.stdout
        # The configuration check ran on the target image before the
        # models were provisioned and before the backup.
        calls = state["calls"]
        check = next(i for i, a in enumerate(calls) if a[:1] == ["run"] and "check-config" in a)
        provision = next(i for i, a in enumerate(calls) if a[:1] == ["run"] and "provision" in a)
        backup = next(i for i, a in enumerate(calls) if a[:1] == ["fixture-backup"])
        assert check < provision < backup
        # The daemon's own working directory, for relative model paths.
        assert (calls[check][4:6] == ["-w", "/data"]) == (case == "working-dir"), calls[check]
        assert "--network" in calls[check] and "none" in calls[check]
        assert "type=volume,src=fixture-state,dst=/data,readonly=true" in calls[check]
        assert not any("TOKEN" in v or "DATABASE_URL" in v for v in calls[check])


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_a_fallback_never_removes_an_image_a_docker_error_hid(tmp_path, native):
    # `docker image inspect` failed for another reason than "No such image":
    # the image may have been there before this run, so it stays.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "missing_state") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_published"] = True
        state["image_inspect_error"] = True
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "pre-inspect"])
        assert result.returncode == 1, result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        assert any(a[:2] == ["image", "inspect"] and "-rust:" in a[-1] for a in calls)
        assert "not moving to the rust daemon this time" in result.stdout
        assert "was left as it was and nothing was deployed" in result.stdout
        assert not any(a[:1] == ["pull"] and "-rust:" not in a[-1] for a in calls), calls
        assert not any(a[:2] == ["image", "rm"] for a in calls), calls


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_a_fallback_after_provisioning_removes_the_model_volume_it_created(tmp_path, native):
    # The move provisioned the overlay's models volume, then the state backup
    # refused: the refusal removes the volume and the image it added.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "missing_state") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_published"] = True
        state["models_overlay"] = True
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "pre-volume"])
        assert result.returncode == 1, result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        created = [a[-1] for a in calls if a[:2] == ["volume", "create"]]
        assert created == ["fixture-project_pseudolife_rust_models"], created
        assert ["volume", "rm", "fixture-project_pseudolife_rust_models"] in calls
        assert ["image", "rm", "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1"] in calls
        # The check never mounted the volume before it existed, so Docker
        # never created it unlabelled.
        check = next(a for a in calls if a[:1] == ["run"] and "check-config" in a)
        assert not any("pseudolife_rust_models" in v for v in check)
        assert (_labels(state_path) or {}).get("org.pseudolife.engine", "python") == "python"


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("flag", ["--unattended", "--allow-auth-change"])
def test_python_host_unattended_holds_and_only_the_bearer_handover_stays(tmp_path, native, flag):
    # The scheduled run cannot make the move (a legacy import or a refusal
    # needs someone there), so it holds; the bearer handover is the one run
    # that stays on Python, since a bearer-less host gets its bearer only so.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["no_board_peer"] = True  # an idle board: the unattended run proceeds
        state_path.write_text(json.dumps(state))
        if flag == "--unattended":
            # Its own run shape: it reads the board with the bearer and takes no --daemon-only.
            env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
            args = [flag, "--tag", "0.21.1", "--json", "--health-retries", "1", "--rollback-tag", "pre-flag"]
        else:
            # The arguments --allow-auth-change requires, so the update itself runs.
            args = [flag, "--env-file", str(repo / "ops/.env"), "--tag", "0.21.1", "--reinstall", "--daemon-only",
                    "--json", "--health-retries", "1", "--rollback-tag", "pre-flag"]
        result = run_arm(repo, env, binary if native else None, args)
        state = json.loads(state_path.read_text())
        assert not any(a[:1] == ["pull"] and "-rust:" in a[-1] for a in state["calls"]), result.stdout
        assert (_labels(state_path) or {}).get("org.pseudolife.engine", "python") == "python"
        if flag == "--unattended":
            assert result.returncode == 4, result.stdout + result.stderr
            assert not stages(state), stages(state)
            notice, = [json.loads(line) for line in state_path.with_name("notices.jsonl").read_text().splitlines()]
            assert "The Python daemon is retired" in notice and "pseudolife-mcp update" in notice, notice
        else:
            assert result.returncode == 0, result.stdout + result.stderr
            assert "up" in stages(state), stages(state)
            assert not [a for a in state["calls"] if a[:2] == ["manifest", "inspect"]]
            assert "the bearer handover runs on the retired python daemon" in result.stdout


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("case", ["unsupported", "uncheckable"])
def test_release_refuses_a_configuration_rust_refuses_and_leaves_python(tmp_path, native, case):
    # Codex P1 (round 3): the Rust daemon refuses a non-default reranker or an
    # embedding model it cannot load at startup, so the move checks the bank's
    # configuration against the target image before the backup.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_published"] = True
        state["check_config"] = 3 if case == "unsupported" else 2
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "pre-check"])
        # Unsupported is a usage refusal; an image that cannot check is an error.
        assert result.returncode == (2 if case == "unsupported" else 1), result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        calls = state["calls"]
        # No backup or tag at all, and the pulled image is removed.
        assert not any(a[:1] in (["fixture-backup"], ["tag"]) for a in calls)
        check = next(i for i, a in enumerate(calls) if a[:1] == ["run"] and "check-config" in a)
        assert ["image", "rm", "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1"] in calls[check:]
        pulled = [a[-1] for a in calls if a[:1] == ["pull"]]
        assert pulled == ["ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1"], pulled
        assert "was left as it was and nothing was deployed" in result.stdout
        assert (_labels(state_path) or {}).get("org.pseudolife.engine", "python") == "python"
        warning = next(line for line in result.stdout.splitlines() if "not moving to the rust daemon" in line)
        if case == "unsupported":
            # The daemon's own named error, its fix included.
            assert "memory.reranker.model_name" in warning and "or remove the setting" in warning
            assert "Python engine" not in warning
        else:
            assert "could not check this bank's configuration" in warning


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("case", ["unsupported", "uncheckable"])
def test_explicit_rust_refuses_an_unsupported_configuration_before_the_backup(tmp_path, native, case):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["check_config"] = 3 if case == "unsupported" else 2
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "pre-explicit"])
        state = json.loads(state_path.read_text())
        if case == "unsupported":
            assert result.returncode == 2, result.stdout + result.stderr
            assert "does not support this bank's configuration" in result.stdout
            assert "memory.reranker.model_name" in result.stdout
            assert "backup" not in stages(state)
            assert (_labels(state_path) or {}).get("org.pseudolife.engine", "python") == "python"
        else:
            # An image that cannot check (an older one) leaves the check to the gate.
            assert result.returncode == 0, result.stdout + result.stderr
            assert "could not check this bank's configuration" in result.stdout
            assert _labels(state_path)["org.pseudolife.engine"] == "rust"


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("engine", ["python-host", "rust-host"])
def test_release_refuses_engine_python_before_any_change(tmp_path, native, engine):
    # Maintainer, 27 November 2026: no release update leaves or puts a host on
    # the retired Python daemon. Only a checkout that still has the Python
    # build takes --engine python (test_switch_to_the_retired_python_engine_*).
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        if engine == "rust-host":
            state = json.loads(state_path.read_text())
            _rust_host(state, env)
            state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "python", "--tag", "0.21.1", "--daemon-only", "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "--engine python is retired for release updates" in result.stdout + result.stderr
        # No checkout detour: a current checkout cannot build Python either.
        assert "Drop --engine python. Nothing was changed" in result.stdout + result.stderr
        assert "--checkout <repo>" not in result.stdout + result.stderr
        assert json.loads(state_path.read_text())["calls"] == []
        assert not (Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/engine-choice.json").exists()


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("case", ["tokenless", "no-backup", "rust-pull-fails", "state-backup-refused"])
def test_a_refused_move_stops_the_update_and_leaves_python(tmp_path, native, case):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    failure = {"state-backup-refused": "missing_state"}.get(case, "")
    with host(tmp_path, failure) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_published"] = True
        state["rust_pull_fails"] = case == "rust-pull-fails"
        if case == "tokenless":
            # A --no-token install: the Rust move refuses before any change.
            state["config"]["services"][SERVICE]["environment"].pop("PSEUDOLIFE_MCP_TOKEN")
            state["running"]["Config"]["Env"] = [e for e in state["running"]["Config"]["Env"]
                                                 if not e.startswith("PSEUDOLIFE_MCP_TOKEN=")]
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1", "--rollback-tag", "pre-ordinary"]
        if case == "no-backup":
            args.append("--no-backup")
        result = run_arm(repo, env, binary if native else None, args)
        expected = {"tokenless": 2, "no-backup": 2, "rust-pull-fails": 1, "state-backup-refused": 1}[case]
        assert "after 1 February 2027 may" in result.stdout + result.stderr
        assert result.returncode == expected, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        pulled = [a[-1] for a in state["calls"] if a[:1] == ["pull"]]
        # Never an in-place Python update: nothing tagged or recreated (the
        # state-backup refusal comes inside the backup, after the dump).
        assert "ghcr.io/pseudogiant-xr/pseudolife-daemon:0.21.1" not in pulled, pulled
        assert not any(a[:1] == ["tag"] for a in state["calls"]) and "up" not in stages(state)
        if case != "state-backup-refused":
            assert "backup" not in stages(state)
        assert (_labels(state_path) or {}).get("org.pseudolife.engine", "python") == "python"
        if case == "no-backup":
            assert result.returncode == 2
            assert "needs the bank and state backup; retry without --no-backup" in result.stdout + result.stderr
            assert pulled == []
            return
        # The refusal's whole first line, its one fix included.
        warning = next(line for line in result.stdout.splitlines() if "not moving to the rust daemon" in line)
        fix = {"tokenless": "set PSEUDOLIFE_MCP_TOKEN", "rust-pull-fails": "keeps its Python daemon",
               "state-backup-refused": "state"}[case]
        assert fix in warning, warning
        assert "was left as it was and nothing was deployed" in result.stdout
        if case == "tokenless":
            # The bearer comes only through the explicit handover.
            assert "--allow-auth-change" in result.stdout and "--tag 0.21.1" in result.stdout, result.stdout
            assert "pseudolife-mcp connect" in result.stdout, result.stdout
        removed = ["image", "rm", "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1"] in state["calls"]
        # Only a pull that succeeded leaves an image to remove.
        assert removed == (case == "state-backup-refused")


@pytest.mark.parametrize("case", ["old_schema", "pending_import", "chroma", "rust_host",
                                  "python_newer", "schema_newer", "target_too_old", "missing_target", "pin_unavailable",
                                  "wrong_pin_schema", "file_probe_failed", "no_backup", "bad_config",
                                  "config_probe_failed", "no_counter_row", "chroma_stuck"])
def test_release_legacy_import_uses_archived_image_and_stops_at_its_gate(tmp_path, case):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    failure = "old_schema" if case == "old_schema" else "pending_import"
    if case in ("chroma", "chroma_stuck"):
        failure = ""
    with host(tmp_path, failure) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, rust_published=True, rust_only_release=True)
        if case in ("rust_host", "no_backup"):
            labels = {"org.pseudolife.engine": "rust", "org.pseudolife.activation": "fixture",
                      "org.pseudolife.release": "0.21.0"}
            state["running"]["Config"]["Labels"].update(labels)
            accepted = _accepted(env)
            accepted.parent.mkdir(parents=True)
            accepted.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
        if case in ("chroma", "chroma_stuck"):
            state.update(chroma_pending=True, chroma_stuck=case == "chroma_stuck")
        if case == "python_newer":
            state["running_version"] = "0.24.0"
        if case == "schema_newer":
            state["running_schema"] = 60
        if case == "target_too_old":
            state["target_schema"] = 58
        if case == "missing_target":
            state["rust_pull_fails"] = True
        if case == "pin_unavailable":
            state["python_pull_fails"] = True
        if case == "wrong_pin_schema":
            state["archive_schema"] = 58
        if case == "file_probe_failed":
            state["probe_failed"] = True
        if case in ("bad_config", "config_probe_failed"):
            state["check_config"] = 3 if case == "bad_config" else 2
        if case == "no_counter_row":
            state["import_stuck"] = True
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.25.0", "--daemon-only", "--json", "--health-retries", "1"]
        if case == "config_probe_failed":
            args.extend(["--engine", "rust"])
        if case == "no_backup":
            args.append("--no-backup")
        result = run_arm(repo, env, binary, args)
        report = json.loads(result.stdout)
        state = json.loads(state_path.read_text())
        pulls = [a[-1] for a in state["calls"] if a[:1] == ["pull"]]
        rust_target = "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.25.0"
        completed_hops = stages(state).count("up")
        needs_notice = case in ("schema_newer", "target_too_old", "pin_unavailable", "wrong_pin_schema",
                                "no_backup", "no_counter_row", "chroma_stuck")
        assert ("after 1 February 2027 may" in result.stdout) == needs_notice, report
        if case in ("schema_newer", "target_too_old", "missing_target", "pin_unavailable", "wrong_pin_schema",
                    "file_probe_failed", "no_backup", "bad_config", "config_probe_failed"):
            assert result.returncode in (1, 2), report
            assert completed_hops == 0 and "backup" not in stages(state) and "tag" not in stages(state), report
            assert all(image in (ARCHIVED_PYTHON, rust_target) for image in pulls), pulls
            causes = {"schema_newer": "newer", "target_too_old": "schema",
                      "missing_target": rust_target, "pin_unavailable": "0.23.1",
                      "wrong_pin_schema": "did not report schema v59", "file_probe_failed": "state volume for legacy files",
                      "no_backup": "legacy import requires a bank and state backup",
                      "bad_config": "memory.reranker.model_name", "config_probe_failed": "check this bank's configuration"}
            assert causes[case] in _report_text(report), report
        elif case in ("no_counter_row", "chroma_stuck"):
            assert result.returncode == 1 and completed_hops == 1, report
            assert report["rollback"]["restore_required"] is True, report
            assert ("cms_counters" if case == "no_counter_row" else "Chroma") in _report_text(report), report
        else:
            assert result.returncode == 0 and completed_hops == 2, report
            assert pulls == [rust_target, ARCHIVED_PYTHON], pulls
            assert report["target"] == "0.25.0", report
            assert report["rollback"]["before_import"]["restore_required"] is True, report
            assert report["rollback"]["before_import"]["image_id"] == "sha256:validated", report


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("case", ["supported", "unsupported"])
def test_release_default_imports_legacy_counters_unless_rust_refuses_the_configuration(tmp_path, native, case):
    # With G2-K, a defaulted move on a bank whose counters still need the
    # Python daemon's import takes the import leg, then moves to Rust. The
    # configuration check runs first, so a configuration Rust refuses stops
    # before the import and never tries a Python image at the selected tag.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(rust_published=True, rust_only_release=True, target_schema=59)
        if case == "unsupported":
            state["check_config"] = 3
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "pre-default-import"])
        state = json.loads(state_path.read_text())
        calls = state["calls"]
        check = next(i for i, a in enumerate(calls) if a[:1] == ["run"] and "check-config" in a)
        assert not any(a[:1] == ["fixture-backup"] for a in calls[:check])
        if case == "supported":
            assert result.returncode == 0, result.stdout + result.stderr
            assert stages(state) == ["pull", "pull", "backup", "tag", "up", "backup", "tag", "up"]
            assert _labels(state_path)["org.pseudolife.engine"] == "rust"
        else:
            assert result.returncode == 2, result.stdout + result.stderr
            assert stages(state) == ["pull"]
            assert ["image", "rm", "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1"] in calls
            assert "memory.reranker.model_name" in result.stdout
            assert (_labels(state_path) or {}).get("org.pseudolife.engine", "python") == "python"


def test_release_already_imported_bank_updates_once_and_rerun_is_a_noop(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "imported_weights") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, rust_only_release=True,
                     chroma_pending=True, chroma_imported=True)
        state_path.write_text(json.dumps(state))
        args = ["--engine", "rust", "--tag", "0.25.0", "--daemon-only", "--json", "--health-retries", "1"]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert stages(state) == ["pull", "backup", "tag", "up"]
        state["calls"].clear()
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, args)
        report = json.loads(result.stdout)
        assert result.returncode == 0, report
        # The daemon is current; the PostgreSQL step still compares the
        # container with the release's definition (issue #2170): one line.
        assert len(report["steps"]) == 2 and "already runs 0.25.0" in report["steps"][0], report
        assert report["steps"][1] == "PostgreSQL container already matches this release's definition; nothing to change", report
        assert stages(json.loads(state_path.read_text())) == []


def test_release_cannot_skip_an_inaccessible_chroma_directory(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(chroma_inaccessible=True, target_schema=59, rust_published=True, rust_only_release=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.25.0", "--daemon-only", "--json",
                                             "--health-retries", "1"])
        assert result.returncode == 2 and "/data/chromadb" in result.stdout, result.stdout
        assert "grant the daemon account access" in result.stdout.lower()
        assert stages(json.loads(state_path.read_text())) == []


def test_release_refuses_an_archived_waypoint_with_no_original_recovery_record(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(running_version="0.23.1", running_schema=59, target_version="0.25.0",
                     target_schema=59, counters_missing=True, rust_only_release=True)
        labels = {"org.pseudolife.engine": "python", "org.pseudolife.activation": "fixture",
                  "org.pseudolife.release": "0.23.1"}
        state["running"]["Config"]["Labels"].update(labels)
        accepted = _accepted(env)
        accepted.parent.mkdir(parents=True)
        accepted.write_text(json.dumps({"services": {SERVICE: {"labels": labels, "image": ARCHIVED_PYTHON}}}))
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.25.0", "--daemon-only", "--json",
                                             "--health-retries", "1"])
        assert result.returncode == 2 and "without a verified pre-import recovery record" in result.stdout, result.stdout
        assert "after 1 February 2027 may" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


def test_unattended_posts_each_hold_reason_once_per_release(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, rust_only_release=True,
                     no_board_peer=True)
        state_path.write_text(json.dumps(state))
        for tag in ("0.25.0", "0.25.0", "0.26.0"):
            result = run_arm(repo, env, binary, ["--unattended", "--tag", tag, "--json",
                                                 "--health-retries", "1"])
            assert result.returncode == 4, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert not state["deployed"]
        assert not stages(state)
        assert not any("provision" in call for call in state["calls"])
        notices = [json.loads(line) for line in state_path.with_name("notices.jsonl").read_text().splitlines()]
        assert len(notices) == 2
        log = Path(env["PSEUDOLIFE_MCP_DATA_DIR"], "unattended-update.log").read_text(encoding="utf-8")
        for tag, notice in zip(("0.25.0", "0.26.0"), notices, strict=True):
            assert f"release {tag}" in notice and "The Python daemon is retired" in notice
            assert f"pseudolife-mcp update --engine rust --tag {tag}" in notice
            assert log.count(f"pseudolife-mcp update --engine rust --tag {tag}") == 1
        state.update(wait_for_bridge=True, target_version="0.25.0")
        state_path.write_text(json.dumps(state))
        interrupted = run_arm(repo, env, binary, ["--engine", "rust", "--tag", "0.25.0",
                                                    "--json", "--health-retries", "1",
                                                    "--rollback-tag", "attended-fixture"])
        assert interrupted.returncode == 1 and "health gate" in interrupted.stdout, interrupted.stdout
        for _ in range(2):
            held = run_arm(repo, env, binary, ["--unattended", "--tag", "0.25.0", "--json"])
            assert held.returncode == 4, held.stdout
        after_bridge = [json.loads(line) for line in state_path.with_name("notices.jsonl").read_text().splitlines()]
        assert after_bridge[:2] == notices and len(after_bridge) == 3
        assert "release 0.25.0" in after_bridge[2] and "unfinished" in after_bridge[2]
        assert all("after 1 February 2027 may" in text for text in after_bridge)
        log = Path(env["PSEUDOLIFE_MCP_DATA_DIR"], "unattended-update.log").read_text(encoding="utf-8")
        assert log.count("Original pre-import recovery instructions (saved at ") == 1
        assert "attended-fixture-pre-import" in log
        original = json.loads(interrupted.stdout)["rollback"]
        state["running"]["Id"] = "restored-original"
        state["running"]["Config"]["Image"] = original["tag"]
        state_path.write_text(json.dumps(state))
        interrupted_again = run_arm(repo, env, binary, ["--engine", "rust", "--tag", "0.25.0",
                                                          "--json", "--health-retries", "1",
                                                          "--rollback-tag", "second-attempt"])
        assert interrupted_again.returncode == 1 and "health gate" in interrupted_again.stdout, interrupted_again.stdout
        for _ in range(2):
            held = run_arm(repo, env, binary, ["--unattended", "--tag", "0.25.0", "--json"])
            assert held.returncode == 4, held.stdout
        assert len(state_path.with_name("notices.jsonl").read_text().splitlines()) == 3
        log = Path(env["PSEUDOLIFE_MCP_DATA_DIR"], "unattended-update.log").read_text(encoding="utf-8")
        assert log.count("Original pre-import recovery instructions (saved at ") == 2
        assert "second-attempt-pre-import" in log


def test_unattended_posts_again_when_release_discovery_is_unavailable(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        first = run_arm(repo, env, binary, ["--engine", "rust", "--tag", "0.25.0", "--json",
                                            "--health-retries", "1"])
        assert first.returncode == 1 and "health gate" in first.stdout, first.stdout
        env["HTTPS_PROXY"] = env["https_proxy"] = env["PSEUDOLIFE_MCP_DAEMON_URL"]
        for _ in range(2):
            held = run_arm(repo, env, binary, ["--unattended", "--json"])
            assert held.returncode == 4, held.stdout + held.stderr
            assert json.loads(held.stdout).get("target") is None
        assert state_path.with_name("release-discovery-refused").is_file()
        notices = [json.loads(line) for line in state_path.with_name("notices.jsonl").read_text().splitlines()]
        assert len(notices) == 2
        assert all("unfinished" in notice and "pseudolife-mcp update --engine rust`" in notice for notice in notices)
        state_dir = Path(env["PSEUDOLIFE_MCP_DATA_DIR"], "unattended-attended-releases")
        assert not state_dir.exists() or not list(state_dir.iterdir())


@pytest.mark.parametrize("manifest_denied", [False, True])
def test_unattended_python_host_holds_even_where_the_release_publishes_python(tmp_path, manifest_denied):
    # A published (or unreadable) Python image no longer lets the scheduled
    # run update a Python host in place: it holds for one attended move.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, no_board_peer=True,
                     python_manifest_denied=manifest_denied)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--unattended", "--tag", "0.25.0", "--json",
                                             "--health-retries", "1"])
        assert result.returncode == 4, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert not stages(state)
        assert not any(call[:1] == ["pull"] for call in state["calls"])
        notice, = [json.loads(line) for line in state_path.with_name("notices.jsonl").read_text().splitlines()]
        assert "The Python daemon is retired" in notice, notice


def test_unattended_rust_host_holds_when_the_bank_needs_the_python_bridge(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        labels = state["running"]["Config"]["Labels"]
        labels.update({"org.pseudolife.engine": "rust", "org.pseudolife.release": "0.21.0",
                       "org.pseudolife.activation": "a" * 32})
        accepted = _accepted(env)
        accepted.parent.mkdir(parents=True)
        accepted.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
        state.update(target_version="0.25.0", target_schema=59, no_board_peer=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--unattended", "--tag", "0.25.0", "--json"])
        assert result.returncode == 4, result.stdout + result.stderr
        assert not stages(json.loads(state_path.read_text()))
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"
        notice, = [json.loads(line) for line in state_path.with_name("notices.jsonl").read_text().splitlines()]
        assert "legacy import" in notice
        assert "after 1 February 2027 may" in notice
        assert "pseudolife-mcp update --engine rust --tag 0.25.0" in notice


def test_explicit_engine_cannot_override_unattended_engine_policy(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        result = run_arm(repo, env, binary, ["--unattended", "--engine", "rust", "--tag", "0.25.0", "--json"])
        assert result.returncode == 2 and "--engine cannot be combined with --unattended" in (
            result.stdout + result.stderr
        )
        assert not stages(json.loads(state_path.read_text()))


@pytest.mark.parametrize(("interruption", "unattended"), [
    ("kill", False), ("kill", True), ("timeout", False),
])
def test_interrupted_bridge_keeps_original_recovery_on_rerun(tmp_path, interruption, unattended):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, rust_only_release=True,
                     no_board_peer=True, import_stuck=True, wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.25.0", "--daemon-only", "--json"]
        first = [*args, "--engine", "rust", "--rollback-tag", "original-fixture"]
        if interruption == "kill":
            with subprocess.Popen([binary, "update", *first, "--health-retries", "50"],
                                  cwd=repo, env=env, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE) as child:
                try:
                    _await_file(state_path.with_name("bridge-health-requested"), child)
                finally:
                    if child.poll() is None:
                        child.kill()
                    child.communicate(timeout=15)
        else:
            failed = run_arm(repo, env, binary, [*first, "--health-retries", "1"])
            assert failed.returncode == 1 and "health gate" in failed.stdout, failed.stdout

        original = list((Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "backups/pre-import").glob("*.sql.gz"))
        assert len(original) == 1
        state = json.loads(state_path.read_text())
        assert state["archived_python"] and not state.get("imported")
        state.update(calls=[], wait_for_bridge=False)
        state_path.write_text(json.dumps(state))
        retry = ["--tag", "0.25.0", "--json", "--health-retries", "1",
                 "--rollback-tag", "retry-fixture"]
        if unattended:
            state["bridge_health_offline"] = True
            state_path.write_text(json.dumps(state))
            for _ in range(2):
                held = run_arm(repo, env, binary, [*retry, "--unattended"])
                assert held.returncode == 4, held.stdout + held.stderr
            notices = [json.loads(line) for line in state_path.with_name("notices.jsonl").read_text().splitlines()]
            assert len(notices) == 1 and "unfinished" in notices[0]
            assert "pseudolife-mcp update --engine rust --tag 0.25.0" in notices[0]
            log = Path(env["PSEUDOLIFE_MCP_DATA_DIR"], "unattended-update.log").read_text(encoding="utf-8")
            assert "original-fixture-pre-import" in log and original[0].name in log
            state = json.loads(state_path.read_text())
            assert state["archived_python"] and not stages(state)
            state["bridge_health_offline"] = False
            state_path.write_text(json.dumps(state))
        retry.append("--daemon-only")
        pending = run_arm(repo, env, binary, retry)
        assert pending.returncode != 0
        assert "original-fixture-pre-import" in pending.stdout, pending.stdout
        assert original[0].name in pending.stdout, pending.stdout
        assert "backup" not in stages(json.loads(state_path.read_text()))

        state = json.loads(state_path.read_text())
        state.update(calls=[], imported=True, fail_rust_recreate=True)
        state_path.write_text(json.dumps(state))
        failed = run_arm(repo, env, binary, retry)
        assert failed.returncode != 0
        assert "original-fixture-pre-import" in failed.stdout, failed.stdout
        assert original[0].name in failed.stdout, failed.stdout
        assert "retry-fixture" in failed.stdout and "to roll back to the imported bank" in failed.stdout
        assert stages(json.loads(state_path.read_text())).count("backup") == 1
        assert list(original[0].parent.glob("*.sql.gz")) == original

        state = json.loads(state_path.read_text())
        state.update(calls=[], fail_rust_recreate=False, provision_exit=47)
        state_path.write_text(json.dumps(state))
        failed_again = run_arm(repo, env, binary, retry)
        assert failed_again.returncode != 0
        assert "original-fixture-pre-import" in failed_again.stdout, failed_again.stdout
        assert "to roll back to the imported bank" in failed_again.stdout, failed_again.stdout
        assert "backup" not in stages(json.loads(state_path.read_text()))


def test_resume_refuses_a_different_bank_at_the_same_bridge(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, rust_only_release=True,
                     wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.25.0", "--daemon-only", "--json"]
        result = run_arm(repo, env, binary, [*args, "--engine", "rust", "--health-retries", "1"])
        assert result.returncode == 1 and "health gate" in result.stdout, result.stdout
        state = json.loads(state_path.read_text())
        state.update(calls=[], wait_for_bridge=False)
        different = "postgresql://fixture:fixture@pseudolife-pg:5432/different"
        settings = state["running"]["Config"]["Env"]
        settings[0] = "PSEUDOLIFE_MCP_DATABASE_URL=" + different
        state["config"]["services"][SERVICE]["environment"]["PSEUDOLIFE_MCP_DATABASE_URL"] = different
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, [*args, "--health-retries", "1"])
        assert "cannot verify the legacy import recovery record" in result.stdout, result.stdout
        assert "backup" not in stages(json.loads(state_path.read_text()))


def test_the_retired_python_runtime_option_is_refused_before_anything_runs(tmp_path):
    # --python-runtime ran `<interpreter> -m pseudolife_memory.cli update`;
    # the Python updater is retired (maintainer ruling, 1 December 2026).
    binary = _native_binary()
    if not binary:
        pytest.skip("native candidate required")
    # A stand-in interpreter that only records being run.
    ran = tmp_path / "interpreter-ran"
    if os.name == "nt":
        interpreter = tmp_path / "interpreter.cmd"
        interpreter.write_text(f'@echo off\r\ntype nul > "{ran}"\r\n', encoding="utf-8", newline="")
    else:
        interpreter = tmp_path / "interpreter"
        interpreter.write_text(f"#!/bin/sh\ntouch '{ran}'\n", encoding="utf-8", newline="\n")
        interpreter.chmod(0o755)
    env = {k: v for k, v in os.environ.items() if not k.startswith("PSEUDOLIFE_")}
    env.update(HOME=str(tmp_path), USERPROFILE=str(tmp_path), PSEUDOLIFE_MCP_DATA_DIR=str(tmp_path / "data"),
               PSEUDOLIFE_DOCKER=str(tmp_path / "no-docker"), CODEX_HOME=str(tmp_path / ".codex"))
    for argv in (["--python-runtime", str(interpreter)], ["--clients-only", "--python-runtime"]):
        result = subprocess.run([binary, "update", *argv], cwd=tmp_path, env=env, capture_output=True, text=True,
                                timeout=60)
        assert result.returncode == 2, result.stdout + result.stderr
        assert result.stderr == ("--python-runtime is retired: the Python updater gets no more releases. Run "
                                 "pseudolife-mcp update without it. Nothing was changed.\n")
        assert result.stdout == ""
    assert not ran.exists()
    assert not (tmp_path / "data").exists()
