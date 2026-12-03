"""The extractor shim autostart scripts' interpreter for their Python runner.

The shims (``evals/claude_shim.py``, ``evals/codex_shim.py``) and
``ops/shim_autostart.py`` import only the standard library, so the four
autostart scripts take ``--python`` / ``-PythonExe``, else the Python on
PATH, make it absolute and check it is Python 3.10 or newer before writing
anything. An interpreter that fails the check, or none at all, refuses with
the flag that fixes it. These tests run each script's own ``shim python``
marker block.
"""
from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

import pytest

ROOT = Path(__file__).resolve().parents[1]
SH_SCRIPTS = ["ops/install-shim-autostart.sh", "ops/install-codex-shim-autostart.sh"]
PS1_SCRIPTS = ["ops/install-shim-autostart.ps1", "ops/install-codex-shim-autostart.ps1"]
PWSH = shutil.which("pwsh")


def _block(rel: str) -> str:
    text = (ROOT / rel).read_text(encoding="utf-8")
    assert "# >>> shim python >>>" in text, f"{rel} has no 'shim python' marker block"
    return text.split("# >>> shim python >>>", 1)[1].split("# <<< shim python <<<", 1)[0]


def _bash() -> str | None:
    if os.name != "nt":
        return shutil.which("bash")
    git = shutil.which("git")
    for candidate in ([Path(git).parents[1] / "bin/bash.exe", Path(git).parents[2] / "bin/bash.exe"] if git else []):
        if candidate.is_file():
            return str(candidate)
    return None


BASH = _bash()


def _old_python(where: Path) -> Path:
    """An executable named like an interpreter that reports Python 3.9."""
    where.mkdir(parents=True, exist_ok=True)
    fake = where / "python3"
    fake.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8", newline="\n")
    fake.chmod(0o755)
    return fake


def _run_sh(rel: str, python_exe: str, host_python: str, tmp: Path,
            cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    script = ("set -euo pipefail\n"
              f"PYTHON_EXE={_q(python_exe)}\nhost_python={_q(host_python)}\n"
              "native_launcher=/nonexistent/pseudolife-mcp\n"
              + _block(rel) + '\necho "PICKED=$PYTHON_EXE"\n')
    path = tmp / "pick.sh"
    path.write_text(script, encoding="utf-8", newline="\n")
    return subprocess.run([BASH, path.as_posix()], capture_output=True, text=True, timeout=120, check=False,
                          cwd=cwd)


def _q(value: str) -> str:
    return "'" + value.replace("'", "'\\''") + "'"


def _posix(path: str) -> str:
    """A path bash can run: Git Bash takes forward slashes on Windows."""
    return Path(path).as_posix()


@pytest.mark.skipif(BASH is None, reason="bash not installed")
@pytest.mark.parametrize("rel", SH_SCRIPTS)
def test_the_sh_block_takes_the_named_interpreter_and_makes_it_absolute(rel: str, tmp_path: Path) -> None:
    proc = _run_sh(rel, _posix(sys.executable), "", tmp_path)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    picked = proc.stdout.split("PICKED=", 1)[1].strip()
    assert picked.startswith("/") or picked[1:3] == ":/", picked
    assert f"The unit runs {picked}." in proc.stdout
    assert "shim_python" not in _block(rel) and "pseudolife_memory" not in _block(rel)


@pytest.mark.skipif(BASH is None, reason="bash not installed")
@pytest.mark.parametrize("form", ["bare", "dot", "dotdot"])
@pytest.mark.parametrize("rel", SH_SCRIPTS)
def test_the_sh_block_makes_a_relative_interpreter_absolute(rel: str, form: str, tmp_path: Path) -> None:
    # A unit's ExecStart must be absolute and plain: systemd rejects a
    # relative path. Each form stays inside the interpreter's own directory
    # tree (bin/python, or Scripts/python.exe), so no ".." climbs out of a
    # mount: Git Bash maps the temporary directory to /tmp, and ".." from
    # there stops at /.
    exe = Path(sys.executable)
    folder, name = exe.parent.name, exe.name
    cwd, relative = {"bare": (exe.parent.parent, f"{folder}/{name}"),
                     "dot": (exe.parent.parent, f"./{folder}/{name}"),
                     "dotdot": (exe.parent, f"../{folder}/{name}")}[form]
    proc = _run_sh(rel, relative, "", tmp_path, cwd=cwd)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    picked = proc.stdout.split("PICKED=", 1)[1].strip()
    assert picked.startswith("/") or picked[1:3] == ":/", picked
    assert "/../" not in picked and "/./" not in picked, picked
    assert picked.endswith(f"/{folder}/{name}"), picked


@pytest.mark.skipif(BASH is None or os.name == "nt", reason="needs a POSIX bash and symlinks")
@pytest.mark.parametrize("rel", SH_SCRIPTS)
def test_the_sh_block_keeps_a_venv_symlink_unresolved(rel: str, tmp_path: Path) -> None:
    # A venv's python is a symlink to the base interpreter; resolving it
    # would run outside the venv.
    link = tmp_path / "venv" / "bin" / "python"
    link.parent.mkdir(parents=True)
    link.symlink_to(sys.executable)
    proc = _run_sh(rel, "venv/bin/python", "", tmp_path, cwd=tmp_path)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    picked = proc.stdout.split("PICKED=", 1)[1].strip()
    assert picked == f"{Path(os.path.realpath(tmp_path))}/venv/bin/python" or picked == f"{tmp_path}/venv/bin/python", picked


@pytest.mark.skipif(BASH is None, reason="bash not installed")
@pytest.mark.parametrize("rel", SH_SCRIPTS)
def test_the_sh_block_falls_back_to_the_python_on_path(rel: str, tmp_path: Path) -> None:
    proc = _run_sh(rel, "", _posix(sys.executable), tmp_path)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "PICKED=" in proc.stdout


@pytest.mark.skipif(BASH is None or os.name == "nt", reason="needs a POSIX bash that runs a shebang script")
@pytest.mark.parametrize("rel", SH_SCRIPTS)
def test_the_sh_block_refuses_an_interpreter_older_than_3_10(rel: str, tmp_path: Path) -> None:
    proc = _run_sh(rel, str(_old_python(tmp_path / "bin")), "", tmp_path)
    assert proc.returncode == 1
    assert "PICKED=" not in proc.stdout
    assert "shim autostart not registered" in proc.stderr
    assert "--python <interpreter>" in proc.stderr and "--native" in proc.stderr


@pytest.mark.skipif(BASH is None, reason="bash not installed")
@pytest.mark.parametrize("rel", SH_SCRIPTS)
def test_the_sh_block_refuses_with_no_python_and_names_the_native_client(rel: str, tmp_path: Path) -> None:
    proc = _run_sh(rel, "", "", tmp_path)
    assert proc.returncode == 1
    assert "PICKED=" not in proc.stdout
    assert "no python3 on PATH" in proc.stderr and "--native" in proc.stderr


def _run_ps1(rel: str, python_exe: str) -> subprocess.CompletedProcess[str]:
    q = lambda s: str(s).replace("'", "''")
    script = ("$ErrorActionPreference = 'Stop'\n"
              f"$PythonExe = '{q(python_exe)}'\n"
              + _block(rel) + "\nWrite-Output \"PICKED=$PythonExe\"\n")
    # A script FILE, as the installer runs it: under `-Command -` pwsh reads
    # stdin like a console and exits 0 after a throw.
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "pick.ps1"
        path.write_text(script, encoding="utf-8")
        return subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-File", str(path)],
                              capture_output=True, text=True, timeout=120, check=False)


@pytest.mark.skipif(PWSH is None, reason="pwsh not installed")
@pytest.mark.parametrize("rel", PS1_SCRIPTS)
def test_the_ps1_block_takes_the_named_interpreter_by_its_own_path(rel: str) -> None:
    proc = _run_ps1(rel, sys.executable)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    picked = proc.stdout.split("PICKED=", 1)[1].strip()
    assert Path(picked).is_absolute() and Path(picked).samefile(sys.executable)
    assert f"The task runs {picked}." in proc.stdout
    assert "shim_python" not in _block(rel) and "pseudolife_memory" not in _block(rel)


@pytest.mark.skipif(PWSH is None, reason="pwsh not installed")
@pytest.mark.parametrize("rel", PS1_SCRIPTS)
def test_the_ps1_block_refuses_what_is_not_a_runnable_python(rel: str, tmp_path: Path) -> None:
    proc = _run_ps1(rel, str(tmp_path / "no-such-python"))
    assert proc.returncode != 0
    assert "PICKED=" not in proc.stdout
    assert "shim autostart not registered" in proc.stdout + proc.stderr
    assert "-PythonExe <interpreter>" in proc.stdout + proc.stderr
