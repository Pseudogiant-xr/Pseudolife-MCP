"""``ops/update.ps1`` and ``ops/update.sh`` are flag mappers over the
installed native client's ``pseudolife-mcp update --checkout``: every flag
reaches it, with the checkout set, and the exit code comes back. The native
update itself is tested under rust/; the wrappers' runtime selection in
rust/cli_harness/test_update_wrappers_native.py."""
from __future__ import annotations

import json
import os
import shutil
import shlex
import subprocess
import sys
from pathlib import Path

import pytest

from tests.ops_harness import BASH, PWSH

ROOT = Path(__file__).resolve().parents[1]

_FAKE_NATIVE = '''
import json, os, sys
if sys.argv[1:] == ["update", "--native-capability"]:
    print("pseudolife-mcp native-update-v1")
    sys.exit(0)
with open(os.environ["FIXTURE_ARGS"], "w", encoding="utf-8") as handle:
    json.dump(sys.argv[2:], handle)
sys.exit(int(os.environ.get("FIXTURE_EXIT", "0")))
'''


def _sandbox(tmp_path: Path) -> Path:
    root = tmp_path / "checkout"
    (root / "ops").mkdir(parents=True)
    shutil.copyfile(ROOT / "ops" / "update.ps1", root / "ops" / "update.ps1")
    shutil.copyfile(ROOT / "ops" / "update.sh", root / "ops" / "update.sh")
    (root / "ops" / "update.sh").chmod(0o755)
    driver = tmp_path / "native.py"
    driver.write_text(_FAKE_NATIVE, encoding="utf-8")
    if os.name == "nt":
        (tmp_path / "native.cmd").write_text(f'@echo off\r\n"{sys.executable}" "{driver}" %*\r\nexit /b %errorlevel%\r\n',
                                             encoding="utf-8", newline="")
    native = tmp_path / "native"
    native.write_text("#!/bin/sh\nexec " + shlex.quote(sys.executable.replace("\\", "/")) + " "
                      + shlex.quote(str(driver).replace("\\", "/")) + ' "$@"\n', encoding="utf-8", newline="\n")
    native.chmod(0o755)
    return root


def _env(tmp_path: Path, exit_code: int = 0, shell: str = "bash") -> dict:
    env = os.environ.copy()
    env["FIXTURE_ARGS"] = str(tmp_path / "args.json")
    env["FIXTURE_EXIT"] = str(exit_code)
    native = tmp_path / ("native.cmd" if shell == "pwsh" and os.name == "nt" else "native")
    env["PSEUDOLIFE_NATIVE_CLI"] = str(native).replace("\\", "/") if shell == "bash" else str(native)
    return env


def _args(tmp_path: Path) -> list[str]:
    return json.loads((tmp_path / "args.json").read_text(encoding="utf-8"))


@pytest.mark.skipif(PWSH is None, reason="pwsh not available")
@pytest.mark.parametrize("exit_code", [0, 1])
def test_update_ps1_maps_every_flag_and_returns_the_exit_code(tmp_path, exit_code):
    root = _sandbox(tmp_path)
    proc = subprocess.run([PWSH, "-NoProfile", "-File", str(root / "ops" / "update.ps1"), "-Tag", "pre-x", "-NoBackup",
                           "-ForceRollbackTag", "-KeepRollbacks", "5", "-KeepCacheHours", "24", "-NoCachePrune",
                           "-HealthRetries", "2", "-HealthDelayMs", "50", "-All", "-AllowDirty", "-NoTestLogin"],
                          capture_output=True, text=True, timeout=120, env=_env(tmp_path, exit_code, "pwsh"))
    assert proc.returncode == exit_code, proc.stderr
    args = _args(tmp_path)
    assert args[:2] == ["--checkout", str(root)]
    for flag in ("--rollback-tag pre-x", "--no-backup", "--force-rollback-tag", "--keep-rollbacks 5",
                 "--keep-cache-hours 24", "--no-cache-prune", "--health-retries 2", "--health-delay-ms 50",
                 "--all", "--allow-dirty", "--no-test-login"):
        assert flag in " ".join(args), args


@pytest.mark.skipif(PWSH is None, reason="pwsh not available")
def test_update_ps1_defaults(tmp_path):
    root = _sandbox(tmp_path)
    proc = subprocess.run([PWSH, "-NoProfile", "-File", str(root / "ops" / "update.ps1")],
                          capture_output=True, text=True, timeout=120, env=_env(tmp_path, shell="pwsh"))
    assert proc.returncode == 0, proc.stderr
    args = " ".join(_args(tmp_path))
    assert "--keep-rollbacks 2" in args and "--health-retries 30" in args and "--health-delay-ms 1500" in args
    for absent in ("--no-backup", "--all", "--allow-dirty", "--rollback-tag", "--force-rollback-tag", "--no-cache-prune",
                   "--no-test-login"):
        assert absent not in args


@pytest.mark.skipif(BASH is None, reason="bash not available")
@pytest.mark.parametrize("exit_code", [0, 1])
def test_update_sh_maps_every_flag_and_returns_the_exit_code(tmp_path, exit_code):
    root = _sandbox(tmp_path)
    env = _env(tmp_path, exit_code)
    env["HEALTH_RETRIES"], env["HEALTH_DELAY_MS"] = "2", "50"
    proc = subprocess.run([BASH, str(root / "ops" / "update.sh"), "--tag", "pre-x", "--no-backup", "--force-rollback-tag",
                           "--keep-rollbacks", "5", "--keep-cache-hours", "24", "--no-cache-prune", "--all", "--allow-dirty",
                           "--no-test-login"],
                          capture_output=True, text=True, timeout=120, env=env)
    assert proc.returncode == exit_code, proc.stderr
    args = _args(tmp_path)
    assert args[0] == "--checkout" and Path(args[1]).name == "checkout"
    for flag in ("--rollback-tag pre-x", "--no-backup", "--force-rollback-tag", "--keep-rollbacks 5",
                 "--keep-cache-hours 24", "--no-cache-prune", "--health-retries 2", "--health-delay-ms 50",
                 "--all", "--allow-dirty", "--no-test-login"):
        assert flag in " ".join(args), args


@pytest.mark.skipif(BASH is None, reason="bash not available")
def test_update_sh_rejects_an_unknown_flag_before_running_anything(tmp_path):
    root = _sandbox(tmp_path)
    proc = subprocess.run([BASH, str(root / "ops" / "update.sh"), "--bogus"], capture_output=True, text=True,
                          timeout=60, env=_env(tmp_path))
    assert proc.returncode == 2 and "unknown argument" in proc.stderr
    assert not (tmp_path / "args.json").exists()


# `--clients-only` is a release-mode option of `pseudolife-mcp update`; the
# wrappers deploy a checkout, so they name the command that updates the
# clients alone instead of failing on an unknown argument (2026-09-29). The
# Python ops/update_clients.py route is not named: it installs the retired
# Python client.
_CLIENTS_REDIRECT = ("moves this checkout's clients with the daemon; pseudolife-mcp update --clients-only installs "
                     "the newest release's clients alone")


@pytest.mark.skipif(PWSH is None, reason="pwsh not available")
def test_update_ps1_redirects_clients_only_before_running_anything(tmp_path):
    root = _sandbox(tmp_path)
    proc = subprocess.run([PWSH, "-NoProfile", "-File", str(root / "ops" / "update.ps1"), "-ClientsOnly"],
                          capture_output=True, text=True, timeout=120, env=_env(tmp_path, shell="pwsh"))
    assert proc.returncode == 2, proc.stdout + proc.stderr
    assert _CLIENTS_REDIRECT in proc.stdout + proc.stderr
    assert not (tmp_path / "args.json").exists()


@pytest.mark.skipif(BASH is None, reason="bash not available")
def test_update_sh_redirects_clients_only_before_running_anything(tmp_path):
    root = _sandbox(tmp_path)
    proc = subprocess.run([BASH, str(root / "ops" / "update.sh"), "--clients-only"], capture_output=True, text=True,
                          timeout=60, env=_env(tmp_path))
    assert proc.returncode == 2 and _CLIENTS_REDIRECT in proc.stderr, proc.stderr
    assert not (tmp_path / "args.json").exists()
