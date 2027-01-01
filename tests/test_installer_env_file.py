"""Executable contracts for how ``ops/install-native.sh`` (the installer
``ops/install.sh`` runs) and ``ops/update.sh`` read ``ops/.env``.

An ``ops/.env`` copied from a Windows host arrives with CRLF line endings.
Docker Compose tolerates that; the installer's own reads did not: a volume
name read with ``sed`` carried a trailing CR and ``docker volume create``
refused ``"pseudolife-mcp-bank-pg18\\r"`` as an invalid name (Debian 13,
2026-09-29). Both scripts now rewrite such a file with LF endings before
reading it, after keeping a copy of the original beside it, and say so;
a file already on LF is not touched. Blocks run extracted from the scripts
with stub CLIs in a disposable home.
"""
from __future__ import annotations

import os
from pathlib import Path
import stat

import pytest

from tests.test_installer_client_only_native import BASH, ROOT, _Shell, _stub

CRLF = b"PSEUDOLIFE_BANK_VOLUME=custom-bank\r\nPSEUDOLIFE_STATE_VOLUME=custom-state\r\n"
LF = CRLF.replace(b"\r\n", b"\n")
# Git Bash (MSYS) reads a CRLF file as LF: sed, grep and tr never see the CR,
# so on Windows there is nothing to detect and nothing to reproduce. The
# CRLF cases run on Linux and macOS (CI's test and lite jobs, the dogfood
# box); the LF, missing-file and text cases run everywhere.
CRLF_VISIBLE = pytest.mark.skipif(
    os.name == "nt", reason="Git Bash reads CRLF files as LF (MSYS text mode)")


def _block(script: str, name: str) -> str:
    text = (ROOT / "ops" / script).read_text(encoding="utf-8")
    assert f"# >>> {name} >>>\n" in text, f"{script} has no '{name}' marker block"
    return text.split(f"# >>> {name} >>>\n", 1)[1].split(f"# <<< {name} <<<", 1)[0]


def _env_file(tmp_path: Path, content: bytes) -> Path:
    env = tmp_path / "ops-env" / ".env"
    env.parent.mkdir()
    env.write_bytes(content)
    env.chmod(0o600)
    return env


def _mode(path: Path) -> int:
    return stat.S_IMODE(path.stat().st_mode)


def _install(shell: _Shell, env: Path, *blocks: str, client_only: str = ""):
    return shell.run(f"env_file='{shell.path(env)}'\nCLIENT_ONLY='{client_only}'\n"
                     + "resolve_installer_volumes() { get_env PSEUDOLIFE_BANK_VOLUME; get_env PSEUDOLIFE_STATE_VOLUME; }\n"
                     + "".join(_block("install-native.sh", b) for b in blocks))


def _raw_calls(shell: _Shell) -> bytes:
    """The stub call log as bytes: ``str.splitlines`` splits on a CR too, so
    a text read would hide exactly the byte these tests are about."""
    return shell.calls.read_bytes() if shell.calls.exists() else b""


@CRLF_VISIBLE
@BASH
def test_install_rewrites_a_crlf_env_file_before_reading_volume_names(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    env = _env_file(tmp_path, CRLF)
    proc = _install(shell, env, "env line endings", "volumes", "create volumes")
    assert proc.returncode == 0, proc.stderr
    assert env.read_bytes() == LF
    [backup] = list(env.parent.glob(".env.crlf-*"))
    assert backup.read_bytes() == CRLF
    if os.name != "nt":
        assert _mode(env) == 0o600 and _mode(backup) == 0o600
    [note] = [line for line in proc.stdout.splitlines() if "LF line endings" in line]
    assert note.startswith("STEP: ") and backup.name in note
    assert b"docker|volume create --label org.pseudolife.created-by=installer custom-bank\n" in _raw_calls(shell)
    assert b"docker|volume create --label org.pseudolife.created-by=installer custom-state\n" in _raw_calls(shell)
    assert b"\r" not in _raw_calls(shell)


@BASH
def test_install_leaves_an_lf_env_file_alone(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    env = _env_file(tmp_path, LF)
    before = env.stat().st_mtime_ns
    proc = _install(shell, env, "env line endings", "volumes", "create volumes")
    assert proc.returncode == 0, proc.stderr
    assert env.read_bytes() == LF
    assert env.stat().st_mtime_ns == before
    assert list(env.parent.glob(".env.crlf-*")) == []
    assert "LF line endings" not in proc.stdout
    assert "docker|volume create --label org.pseudolife.created-by=installer custom-bank" in shell.logged()


@CRLF_VISIBLE
@BASH
def test_install_rewrites_once_and_keeps_one_copy(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    env = _env_file(tmp_path, CRLF)
    first = _install(shell, env, "env line endings")
    second = _install(shell, env, "env line endings")
    assert first.returncode == 0 and second.returncode == 0
    assert "LF line endings" in first.stdout
    assert "LF line endings" not in second.stdout
    assert len(list(env.parent.glob(".env.crlf-*"))) == 1
    assert env.read_bytes() == LF


@CRLF_VISIBLE
@BASH
def test_a_client_only_install_never_touches_the_env_file(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    env = _env_file(tmp_path, CRLF)
    proc = _install(shell, env, "env line endings", client_only="1")
    assert proc.returncode == 0, proc.stderr
    assert env.read_bytes() == CRLF
    assert list(env.parent.glob(".env.crlf-*")) == []


@BASH
def test_a_missing_env_file_is_not_an_error(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _install(shell, tmp_path / "ops-env" / ".env", "env line endings")
    assert proc.returncode == 0, proc.stderr
    assert "LF line endings" not in proc.stdout


@CRLF_VISIBLE
@BASH
def test_a_value_read_from_a_crlf_env_file_carries_no_cr_even_unrewritten(bash, tmp_path):
    """The volume reads strip a trailing CR themselves: a reader placed before
    the rewrite, or run on a file rewritten by hand, still gets clean names."""
    shell = _Shell(bash, tmp_path)
    env = _env_file(tmp_path, CRLF)
    proc = _install(shell, env, "volumes", "create volumes")
    assert proc.returncode == 0, proc.stderr
    assert b"docker|volume create --label org.pseudolife.created-by=installer custom-bank\n" in _raw_calls(shell)
    assert b"\r" not in _raw_calls(shell)


@CRLF_VISIBLE
@BASH
def test_update_rewrites_a_crlf_env_file_the_same_way(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    env = _env_file(tmp_path, CRLF)
    proc = shell.run(f"env_file='{shell.path(env)}'\n" + _block("update.sh", "env line endings"))
    assert proc.returncode == 0, proc.stderr
    assert env.read_bytes() == LF
    [backup] = list(env.parent.glob(".env.crlf-*"))
    assert backup.read_bytes() == CRLF
    [note] = [line for line in proc.stdout.splitlines() if "LF line endings" in line]
    assert backup.name in note
    again = shell.run(f"env_file='{shell.path(env)}'\n" + _block("update.sh", "env line endings"))
    assert again.returncode == 0 and "LF line endings" not in again.stdout
    assert len(list(env.parent.glob(".env.crlf-*"))) == 1


def test_both_scripts_carry_the_same_rewrite() -> None:
    """One implementation, twice: a fix in one script must not drift from the other."""
    assert _block("install-native.sh", "env line endings").replace(
        '[ -n "$CLIENT_ONLY" ] || ', "") == _block("update.sh", "env line endings")


@BASH
@pytest.mark.parametrize("client_only,answer,shown", [
    ("", "echo One.", ["STEP One."]),
    ("", ":", []),
    # A Docker that refuses never fails the install, and the user is told.
    ("", "echo 'Bank volumes: NOT protected'; return 1", ["STEP Bank volumes: NOT protected"]),
    ("1", "echo never", []),
], ids=["line", "nothing", "failure", "client only"])
def test_the_volumes_step_runs_where_the_bank_is(bash, tmp_path, client_only, answer, shown):
    shell = _Shell(bash, tmp_path)
    proc = shell.run(
        f"CLIENT_ONLY='{client_only}'\n"
        "step() { printf 'STEP %s\\n' \"$1\"; }\n"
        f"native_helper() {{ [ \"$*\" = 'keep-volumes ensure' ] || return 9; {answer}; }}\n"
        + _block("install-native.sh", "bank volumes") + "echo NEXT\n")
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout.splitlines() == [*shown, "NEXT"]


_VOLUME_NAMES = ("resolve_installer_volumes() { echo fixture-bank; echo fixture-state; }\n")


@BASH
@pytest.mark.parametrize("existing,noted", [
    ("", ["new-bank"]),
    ("fixture-state", ["new-bank"]),
    ("fixture-bank", []),
], ids=["first install", "state volume only", "existing bank"])
def test_a_new_bank_is_noted_for_its_daily_backup_before_its_volume_is_made(bash, tmp_path, existing, noted):
    shell = _Shell(bash, tmp_path)
    proc = shell.run(
        "env_file=/nonexistent CLIENT_ONLY=''\n" + _VOLUME_NAMES
        + f"docker() {{ if [ \"$2\" = ls ]; then echo '{existing}'; else echo \"DOCKER $5\" >&2; fi; }}\n"
        "step() { :; }\n"
        "native_helper() { [ \"$1\" = backup-job ] || return 9; echo \"HELPER $2\" >&2; return 1; }\n"
        + _block("install-native.sh", "volumes") + _block("install-native.sh", "create volumes"))
    assert proc.returncode == 0, proc.stderr
    calls = [line for line in proc.stderr.splitlines() if line.startswith(("DOCKER", "HELPER"))]
    made = [f"DOCKER {name}" for name in ("fixture-bank", "fixture-state") if name != existing]
    assert calls == [f"HELPER {step}" for step in noted] + made


@BASH
@pytest.mark.parametrize("client_only,answer,shown", [
    ("", "printf 'One.\\nTwo.\\n'", ["SHIM", "STEP One.", "STEP Two."]),
    # A computer whose scheduler refuses still gets its install, and is told.
    ("", "echo 'Daily backup: NOT set up'; return 1", ["SHIM", "STEP Daily backup: NOT set up"]),
    ("1", "echo never", []),
], ids=["lines", "failure", "client only"])
def test_the_daily_backup_step_runs_where_the_bank_is(bash, tmp_path, client_only, answer, shown):
    shell = _Shell(bash, tmp_path)
    proc = shell.run(
        f"CLIENT_ONLY='{client_only}'\n"
        "step() { printf 'STEP %s\\n' \"$1\"; }\n"
        "ensure_shim() { echo SHIM; }\n"
        f"native_helper() {{ [ \"$*\" = 'backup-job ensure' ] || return 9; {answer}; }}\n"
        + _block("install-native.sh", "daily backup") + "echo NEXT\n")
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout.splitlines() == [*shown, "NEXT"]


@BASH
@pytest.mark.parametrize("answer,named", [
    ("echo 'Daily backup: already on; nothing changed'", None),
    ("echo 'Daily backup: switched off here; nothing changed.'", None),
    ("echo 'Daily backup: NOT set up: no timer. Then run: X'; return 1", "Daily backup: NOT set up: no timer. Then run: X"),
    ("return 101", "Daily backup: NOT set up: the client gave no reason. To see it, run: pseudolife-mcp backup --schedule"),
], ids=["on", "switched-off", "refused", "no-answer"])
def test_the_end_names_a_daily_backup_that_could_not_be_set_up(bash, tmp_path, answer, named):
    # Issue #2931: the run ended with "Done." while nothing backed the bank up.
    shell = _Shell(bash, tmp_path)
    proc = shell.run(
        "set -e; CLIENT_ONLY=''; CLIENTS=generic; SHIM_PATH=/opt/client/pseudolife-mcp\nstep() { :; }; ensure_shim() { :; }\n"
        f"native_helper() {{ {answer}; }}\n"
        + _block("install-native.sh", "client registration state") + _block("install-native.sh", "daily backup")
        + _block("install-native.sh", "update line") + _block("install-native.sh", "client setup result"))
    if named is None:
        assert proc.returncode == 0 and "Done." in proc.stdout, proc.stdout + proc.stderr
        return
    assert proc.returncode == 5, proc.stdout + proc.stderr
    assert "Done." not in proc.stdout
    points = proc.stdout.split("This needs you:\n")[1].splitlines()
    [line] = [line for line in points if line.startswith("  - ")]
    # The client is on no PATH after a first install, so its commands need the folder.
    assert line == f"  - {named} (add /opt/client to PATH to run it as plain pseudolife-mcp)"


@BASH
def test_a_backup_command_names_the_client_that_only_this_run_finds(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    _stub(shell.bin / "pseudolife-mcp", "exit 0\n")
    proc = shell.run(
        "set -e; CLIENT_ONLY=''; CLIENTS=generic; SHIM_PATH=\"$(command -v pseudolife-mcp)\"; NATIVE_PATH_NOTE=' (by its path)'\n"
        "step() { :; }; ensure_shim() { :; }\nnative_helper() { echo 'Daily backup: NOT set up: X'; return 1; }\n"
        + _block("install-native.sh", "client registration state") + _block("install-native.sh", "daily backup")
        + _block("install-native.sh", "update line") + _block("install-native.sh", "client setup result"))
    assert proc.returncode == 5, proc.stdout + proc.stderr
    assert "  - Daily backup: NOT set up: X (by its path)\n" in proc.stdout, proc.stdout
