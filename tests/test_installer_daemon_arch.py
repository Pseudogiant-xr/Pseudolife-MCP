"""An arm64 Linux host cannot run the daemon, so the installers refuse it (#1872).

The daemon and PostgreSQL images are published for linux/amd64 only. Every
installer (the native ones, and the Python-client path of ops/install.sh and
ops/install.ps1, which brings up the same daemon) checks the host in its
"daemon architecture" block, after
every client-only inference and before anything on the host changes; a
client-only install on that host (the native client runs on arm64) and every
other platform pass the same block untouched. Each case runs the block alone
with ``uname`` (bash) or ``Get-DaemonHostPlatform`` (PowerShell) stubbed, so no
real host is asked anything.
"""
from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import sys

import pytest

ROOT = Path(__file__).resolve().parents[1]
START = "# >>> daemon architecture >>>"
END = "# <<< daemon architecture <<<"


def _block(script: str) -> str:
    text = (ROOT / "ops" / script).read_text(encoding="utf-8").replace("\r\n", "\n")
    assert text.count(START) == 1 and text.count(END) == 1, script
    return text[text.index(START):text.index(END) + len(END)] + "\n"


def _bash() -> str | None:
    for candidate in (r"C:\Program Files\Git\bin\bash.exe" if os.name == "nt" else None, shutil.which("bash")):
        if candidate and Path(candidate).is_file():
            try:
                if subprocess.run([candidate, "-c", "exit 0"], capture_output=True, timeout=10).returncode == 0:
                    return candidate
            except (OSError, subprocess.TimeoutExpired):
                continue
    return None


BASH = _bash()
PWSH = shutil.which("pwsh")
SH_SCRIPTS = ["install-native.sh", "install.sh"]
PS_SCRIPTS = ["install-native.ps1", "install.ps1"]


@pytest.fixture(params=SH_SCRIPTS)
def sh_script(request):
    return request.param


@pytest.fixture(params=PS_SCRIPTS)
def ps_script(request):
    return request.param


def _run_sh(tmp_path: Path, script_name: str, kernel: str, machine: str, *, client_only: str = "",
            staged: str = "") -> subprocess.CompletedProcess:
    body = "\n".join([
        "set -euo pipefail",
        f'uname() {{ case "$1" in -s) echo {kernel} ;; -m) echo {machine} ;; esac; }}',
        f"CLIENT_ONLY='{client_only}'",
        f"NATIVE_STAGED='{staged}'",
        "native_dir=/home/user/.pseudolife-mcp/downloads/9.8.7",
        _block(script_name),
        'echo "PASSED THE BLOCK"',
    ])
    script = tmp_path / "arch.sh"
    script.write_text(body, encoding="utf-8", newline="\n")
    return subprocess.run([BASH, script.as_posix()], capture_output=True, text=True, timeout=60)


def _run_ps(tmp_path: Path, script_name: str, platform: str | None, *, client_only: bool = False,
            staged: bool = False) -> subprocess.CompletedProcess:
    value = "$null" if platform is None else f"'{platform}'"
    stage = r"'C:\stage\pseudolife-mcp.exe'" if staged else "$null"
    body = "\n".join([
        "$ErrorActionPreference = 'Stop'",
        f"function Get-DaemonHostPlatform {{ return {value} }}",
        "function Remove-NativeStage { Write-Output 'STAGE REMOVED' }",
        f"$ClientOnly = ${str(client_only).lower()}",
        f"$script:nativeStaged = {stage}",
        "$script:nativeDownloads = 'C:\\Users\\<user>\\.pseudolife-mcp\\downloads\\9.8.7'",
        _block(script_name),
        "Write-Output 'PASSED THE BLOCK'",
    ])
    script = tmp_path / "arch.ps1"
    script.write_text(body, encoding="utf-8")
    return subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-File", str(script)],
                          capture_output=True, text=True, timeout=120)


REFUSAL = ("This installer cannot run the daemon on this host: the published daemon and PostgreSQL images are "
           "built for Linux x86_64 (amd64) only")


@pytest.mark.skipif(BASH is None, reason="needs a working bash")
@pytest.mark.parametrize("machine", ["aarch64", "arm64"])
def test_sh_an_arm64_linux_daemon_host_is_refused_before_anything_changes(tmp_path, sh_script, machine):
    result = _run_sh(tmp_path, sh_script, "Linux", machine)
    assert result.returncode == 1, result.stdout + result.stderr
    assert "PASSED THE BLOCK" not in result.stdout
    [line] = [text for text in result.stderr.splitlines() if text.startswith(REFUSAL)]
    assert f"and this host is Linux {machine}." in line
    # The one way that works: a daemon on amd64, this machine client-only.
    assert ("Install the daemon on an x86_64 Linux host, then connect this machine to it with ops/install.sh "
            "--client-only --daemon-url http://<daemon-host>:8765 --pairing-code <code>") in line
    assert line.endswith("Nothing was changed.")
    assert "Python" not in line and "Docker Desktop" not in line


@pytest.mark.skipif(BASH is None, reason="needs a working bash")
@pytest.mark.parametrize("kernel, machine, client_only", [
    ("Linux", "aarch64", "1"),    # client-only on arm64: the client runs there
    ("Linux", "x86_64", ""),      # the published images' platform
    ("Darwin", "arm64", ""),      # Apple silicon is not this ruling's case
    ("MINGW64_NT-10.0", "x86_64", ""),
])
def test_sh_every_other_host_passes_the_block(tmp_path, sh_script, kernel, machine, client_only):
    result = _run_sh(tmp_path, sh_script, kernel, machine, client_only=client_only)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "PASSED THE BLOCK" in result.stdout
    assert result.stderr == ""


@pytest.mark.skipif(BASH is None, reason="needs a working bash")
def test_sh_a_rerun_names_the_download_it_staged(tmp_path, sh_script):
    result = _run_sh(tmp_path, sh_script, "Linux", "aarch64", staged="/tmp/pseudolife-native.x/pseudolife-mcp")
    assert result.returncode == 1
    assert result.stderr.rstrip().endswith(
        "Nothing else was changed: the download in /home/user/.pseudolife-mcp/downloads/9.8.7 is kept for a rerun "
        "(delete it to free the space).")


@pytest.mark.skipif(PWSH is None, reason="needs PowerShell 7")
@pytest.mark.parametrize("platform", ["Linux Arm64"])
def test_ps_an_arm64_linux_daemon_host_is_refused_before_anything_changes(tmp_path, ps_script, platform):
    result = _run_ps(tmp_path, ps_script, platform)
    assert result.returncode == 1, result.stdout + result.stderr
    assert "PASSED THE BLOCK" not in result.stdout
    assert "STAGE REMOVED" in result.stdout, "the staged copy is cleaned up"
    [line] = [text for text in result.stderr.splitlines() if text.startswith(REFUSAL)]
    assert f"and this host is {platform}." in line
    assert ("Install the daemon on an x86_64 Linux host, then connect this machine to it with ops/install.ps1 "
            "-ClientOnly -DaemonUrl http://<daemon-host>:8765 -PairingCode <code>") in line
    assert line.endswith("Nothing was changed.")
    assert "Python" not in line


@pytest.mark.skipif(PWSH is None, reason="needs PowerShell 7")
@pytest.mark.parametrize("platform, client_only", [
    ("Linux Arm64", True),       # client-only on arm64: the client runs there
    ("Linux X64", False),
    (None, False),               # Windows and macOS: not Linux
    ("Linux arm64", False),      # .NET never prints this; the match is exact
])
def test_ps_every_other_host_passes_the_block(tmp_path, ps_script, platform, client_only):
    result = _run_ps(tmp_path, ps_script, platform, client_only=client_only)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "PASSED THE BLOCK" in result.stdout
    assert "STAGE REMOVED" not in result.stdout


@pytest.mark.skipif(PWSH is None, reason="needs PowerShell 7")
def test_ps_a_rerun_names_the_download_it_staged(tmp_path, ps_script):
    result = _run_ps(tmp_path, ps_script, "Linux Arm64", staged=True)
    assert result.returncode == 1
    assert result.stderr.rstrip().endswith(
        "Nothing else was changed: the download in C:\\Users\\<user>\\.pseudolife-mcp\\downloads\\9.8.7 is kept for a "
        "rerun (delete it to free the space).")


@pytest.mark.parametrize("script, inferences, first_change", [
    (script, ("CLIENT_ONLY=1",), "# ── 1. provider selection") for script in SH_SCRIPTS
] + [
    (script, ("$script:ClientOnly = [switch]$true", "$ClientOnly = [switch]$true"), "# -- 1. provider selection")
    for script in PS_SCRIPTS
])
def test_the_check_follows_every_client_only_inference_and_precedes_the_install(script, inferences, first_change):
    source = (ROOT / "ops" / script).read_text(encoding="utf-8")
    block = source.index(START)
    for inferred in inferences:
        assert source.rindex(inferred) < block, (script, inferred)
    assert source.index("# <<< engine flag <<<") < block < source.index(first_change), script
    for later in ("# >>> volumes >>>", "# >>> managed configuration >>>", "# >>> daemon engine >>>"):
        assert block < source.index(later), (script, later)


@pytest.mark.parametrize("pair", [SH_SCRIPTS, PS_SCRIPTS], ids=["sh", "ps1"])
def test_each_shell_carries_one_block(pair):
    # The native installer and the Python-client path bring up the same daemon.
    assert _block(pair[0]) == _block(pair[1])


@pytest.mark.skipif(PWSH is None, reason="needs PowerShell 7")
def test_ps_the_platform_is_read_without_running_a_program(tmp_path):
    # A PATH with no uname (an installer test's sandbox, a minimal image)
    # never fails the check: .NET names the architecture.
    text = (ROOT / "ops" / "install-native.ps1").read_text(encoding="utf-8").replace("\r\n", "\n")
    start = text.index("function Get-DaemonHostPlatform")
    function = text[start:text.index("\n}", start) + 2]
    assert "uname" not in function and "&" not in function
    script = tmp_path / "platform.ps1"
    script.write_text(function + '\n$value = Get-DaemonHostPlatform\nWrite-Output "VALUE=$value"\n', encoding="utf-8")
    result = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-File", str(script)], capture_output=True,
                            text=True, timeout=120, env={**os.environ, "PATH": str(tmp_path)})
    assert result.returncode == 0, result.stdout + result.stderr
    [line] = [text for text in result.stdout.splitlines() if text.startswith("VALUE=")]
    if os.name == "nt" or sys.platform == "darwin":
        assert line == "VALUE="
    else:
        assert line in ("VALUE=Linux X64", "VALUE=Linux Arm64"), line
