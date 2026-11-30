"""The GPU lease around the eval model server (``evals/qwen_server.ps1``).

The launcher refuses to start onto a held ``gpu`` lease and holds one around
the server it starts, through ``pseudolife-mcp lease``. The lease command
itself is the native client's (``rust/shim/src/cli/lease``), tested there;
these pin the launcher's side as text, since it needs a GPU and a 27B model.
"""
from __future__ import annotations

import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent

# Bounds a hang on a loaded Windows host; not a performance expectation.
START_TIMEOUT = 60.0


def test_start_qwen_gates_on_and_holds_the_gpu_lease():
    """evals/qwen_server.ps1 refuses to launch onto a held gpu lease and holds
    one around the server it starts, through this CLI. Pinned as text: the
    launcher itself needs a GPU and a 27B model."""
    script = (ROOT / "evals" / "qwen_server.ps1").read_text(encoding="utf-8")
    assert "lease check gpu" in script
    assert "lease hold gpu" in script and "--while-pid" in script
    assert "Stop-GpuLease" in script and "Start-GpuLease" in script


def test_qwen_server_script_still_parses():
    pwsh = shutil.which("pwsh")
    if pwsh is None:
        pytest.skip("pwsh is not installed")
    script = ROOT / "evals" / "qwen_server.ps1"
    probe = ("$errors = $null; [void][System.Management.Automation.Language.Parser]::ParseFile("
             f"'{script}', [ref]$null, [ref]$errors); $errors | ForEach-Object "
             "{ $_.Message }; exit $errors.Count")
    result = subprocess.run([pwsh, "-NoProfile", "-NonInteractive", "-Command", probe],
                            capture_output=True, text=True, timeout=START_TIMEOUT)
    assert result.returncode == 0, result.stdout + result.stderr
